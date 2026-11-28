//! Live GUI bridge: lets MCP / CLI automation inspect and drive a running PdfCraft window
//! over its opt-in, authenticated loopback TCP control channel (`crates/ui-egui/src/control.rs`).
//!
//! Pure stdlib (`std::net::TcpStream`), `#![forbid(unsafe_code)]`, loopback-only (`127.0.0.1`),
//! zero in-app LLM.

#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::{Args, Automation, Content, Result, ToolError, encode_png, failed};

/// Environment variable overriding the PdfCraft live GUI control file location.
pub const CONTROL_FILE_ENV: &str = "PDFCRAFT_CONTROL_FILE";

/// Maximum control file size accepted before refusal (matches `pdfcraft-cli ui`).
const CONTROL_FILE_MAX: u64 = 64 * 1024;

/// Maximum bytes accepted in a single JSON-RPC reply line (32 MiB accommodates 4K PNGs).
const MAX_REPLY_BYTES: usize = 32 * 1024 * 1024;

/// Connect timeout for loopback TCP (a dead/stale control file fails quickly).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Read/write timeout for an authenticated control session.
const IO_TIMEOUT: Duration = Duration::from_secs(20);

/// Default and hard cap for `gui_screenshot`'s `max_side`.
const DEFAULT_MAX_SCREENSHOT_SIDE: u32 = 1600;
const MIN_SCREENSHOT_SIDE: u32 = 64;
const MAX_SCREENSHOT_SIDE: u32 = 4096;

/// Valid right-panel names accepted by `PdfCraftApp::set_option("panel", ...)`.
const VALID_PANELS: &[&str] =
    &["search", "pages", "bookmarks", "comments", "fields", "layers", "attachments", "signatures", "accessibility", "tags", "compare", "none"];

/// Valid UI modes accepted by `PdfCraftApp::set_option("mode", ...)`.
const VALID_MODES: &[&str] = &["all", "read", "edit", "convert", "sign"];

/// Valid page layouts accepted by `PdfCraftApp::set_option("layout", ...)`.
const VALID_LAYOUTS: &[&str] = &["single", "continuous", "two-up", "two-page"];

/// Valid keyboard/click modifiers accepted by `control.rs`.
const VALID_MODIFIERS: &[&str] = &["command", "cmd", "shift", "alt", "option", "ctrl", "control", "mac_cmd"];

/// Parsed control file endpoint written by `pdfcraft --control <file>` / `pdfcraft --ai-bridge`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlEndpoint {
    pub port: u16,
    pub token: String,
    pub pid: Option<u64>,
}

/// Platform default location of the opt-in FerricPDF AI bridge control file.
///
/// - Windows: `%LOCALAPPDATA%\FerricPDF\control.json`
/// - Unix: `$XDG_RUNTIME_DIR/ferricpdf-control.json` (fallback: `$HOME/.local/state/ferricpdf/control.json`)
pub fn default_control_file_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(local).join("FerricPDF").join("control.json"));
        }
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join("AppData").join("Local").join("FerricPDF").join("control.json"))
    }
    #[cfg(not(windows))]
    {
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(runtime).join("ferricpdf-control.json"));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".local").join("state").join("ferricpdf").join("control.json"))
    }
}

/// Legacy PdfCraft control file location (checked as fallback during upgrades).
fn legacy_control_file_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(local).join("PdfCraft").join("control.json"));
        }
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join("AppData").join("Local").join("PdfCraft").join("control.json"))
    }
    #[cfg(not(windows))]
    {
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(runtime).join("pdfcraft-control.json"));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".local").join("state").join("pdfcraft").join("control.json"))
    }
}

/// Discover the control file path in priority order:
/// 1. Explicit `control_file` path
/// 2. `$PDFCRAFT_CONTROL_FILE` environment variable
/// 3. Platform default (`default_control_file_path()`), falling back to legacy PdfCraft path if present
pub fn discover_control_file(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        return Some(path.to_path_buf());
    }
    if let Some(env_path) = std::env::var_os(CONTROL_FILE_ENV).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(env_path));
    }
    if let Some(primary) = default_control_file_path() {
        if primary.exists() {
            return Some(primary);
        }
        if let Some(legacy) = legacy_control_file_path()
            && legacy.exists()
        {
            return Some(legacy);
        }
        return Some(primary);
    }
    legacy_control_file_path()
}

/// Read and validate a PdfCraft control file written by `--control` / `--ai-bridge`.
///
/// Refuses symbolic links, non-regular files, oversized files (> 64 KiB), group/world-accessible
/// Unix permissions (anything other than owner-only `0o600`), ports outside `1..=65535`, and
/// missing/empty auth tokens.
pub fn read_control_endpoint(path: &Path) -> std::result::Result<ControlEndpoint, String> {
    let display = path.display();
    let at_path = std::fs::symlink_metadata(path).map_err(|e| format!("{display}: {e}"))?;
    if at_path.file_type().is_symlink() {
        return Err(format!("{display}: refused symbolic link control file"));
    }
    if !at_path.is_file() {
        return Err(format!("{display}: control file is not a regular file"));
    }
    let file = std::fs::File::open(path).map_err(|e| format!("{display}: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata().map_err(|e| format!("{display}: {e}"))?;
        if (opened.dev(), opened.ino()) != (at_path.dev(), at_path.ino()) {
            return Err(format!("{display}: control file was replaced while being opened"));
        }
        let perms = opened.mode() & 0o7777;
        if perms & 0o077 != 0 {
            return Err(format!("{display}: control file is accessible to other users (mode {perms:o}; expected 600)"));
        }
    }
    let mut text = String::new();
    file.take(CONTROL_FILE_MAX.saturating_add(1)).read_to_string(&mut text).map_err(|e| format!("{display}: {e}"))?;
    if u64::try_from(text.len()).unwrap_or(u64::MAX) > CONTROL_FILE_MAX {
        return Err(format!("{display}: control file exceeds {} KiB limit", CONTROL_FILE_MAX / 1024));
    }
    let info: Value = serde_json::from_str(&text).map_err(|e| format!("{display}: invalid JSON: {e}"))?;
    let port_u64 = info.get("port").and_then(Value::as_u64).ok_or_else(|| format!("{display}: missing port"))?;
    let port = u16::try_from(port_u64).ok().filter(|&p| p > 0).ok_or_else(|| format!("{display}: {port_u64} is not a valid TCP port"))?;
    let token = info
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| format!("{display}: missing auth token"))?
        .to_owned();
    let pid = info.get("pid").and_then(Value::as_u64);
    Ok(ControlEndpoint { port, token, pid })
}

/// Authenticated loopback JSON-RPC 2.0 client for a running PdfCraft GUI.
#[derive(Debug)]
pub struct GuiClient {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    next_id: u64,
    endpoint: ControlEndpoint,
}

impl GuiClient {
    /// Read `control_file`, connect to `127.0.0.1:<port>`, and authenticate with its token.
    pub fn connect(control_file: &Path) -> std::result::Result<Self, String> {
        let endpoint = read_control_endpoint(control_file)?;
        Self::connect_endpoint(endpoint)
    }

    /// Connect to `127.0.0.1:<endpoint.port>` and complete the required `auth` handshake.
    pub fn connect_endpoint(endpoint: ControlEndpoint) -> std::result::Result<Self, String> {
        let addr = SocketAddr::from(([127, 0, 0, 1], endpoint.port));
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
            .map_err(|e| format!("cannot reach PdfCraft GUI on 127.0.0.1:{}: {e}", endpoint.port))?;
        stream.set_read_timeout(Some(IO_TIMEOUT)).map_err(|e| format!("set read timeout: {e}"))?;
        stream.set_write_timeout(Some(IO_TIMEOUT)).map_err(|e| format!("set write timeout: {e}"))?;
        let _ = stream.set_nodelay(true);
        let writer = stream.try_clone().map_err(|e| format!("clone loopback socket: {e}"))?;
        let mut client = Self { reader: BufReader::new(stream), writer, next_id: 1, endpoint };
        let token = client.endpoint.token.clone();
        let auth = client.call("auth", json!({ "token": token }))?;
        if auth.get("ok").and_then(Value::as_bool) == Some(false) {
            return Err("PdfCraft GUI rejected authentication token".into());
        }
        Ok(client)
    }

    /// Metadata from the control file this client connected through.
    pub fn endpoint(&self) -> &ControlEndpoint {
        &self.endpoint
    }

    /// Send one newline-delimited JSON-RPC 2.0 request and return its `result` value.
    pub fn call(&mut self, method: &str, params: Value) -> std::result::Result<Value, String> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        writeln!(self.writer, "{request}").map_err(|e| format!("send {method} to PdfCraft GUI: {e}"))?;
        self.writer.flush().map_err(|e| format!("flush {method} to PdfCraft GUI: {e}"))?;
        let line = read_bounded_line(&mut self.reader, MAX_REPLY_BYTES)?;
        if line.is_empty() {
            return Err(format!("PdfCraft GUI closed the connection while handling {method}"));
        }
        let reply: Value = serde_json::from_str(&line).map_err(|e| format!("invalid JSON reply for {method}: {e}"))?;
        if let Some(err) = reply.get("error") {
            let msg = err.get("message").and_then(Value::as_str).unwrap_or("unknown GUI control error");
            return Err(msg.to_owned());
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }
}

/// Read a single newline-terminated UTF-8 line capped at `max_bytes`.
fn read_bounded_line(reader: &mut impl BufRead, max_bytes: usize) -> std::result::Result<String, String> {
    let mut buf = Vec::new();
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX).saturating_add(1);
    let n = reader.take(limit).read_until(b'\n', &mut buf).map_err(|e| format!("read from PdfCraft GUI: {e}"))?;
    if n == 0 {
        return Ok(String::new());
    }
    if buf.len() > max_bytes {
        return Err(format!("PdfCraft GUI reply exceeded {} MiB limit", max_bytes / (1024 * 1024)));
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    String::from_utf8(buf).map_err(|e| format!("non-UTF-8 reply from PdfCraft GUI: {e}"))
}

/// Strip Windows verbatim prefix (`\\?\C:\...`) for display/GUI open paths while keeping UNC intact.
fn clean_display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(stripped) = s.strip_prefix(r"\\?\")
            && !stripped.starts_with("UNC\\")
            && stripped.as_bytes().get(1) == Some(&b':')
        {
            return stripped.to_owned();
        }
    }
    s.into_owned()
}

/// Normalize a `fit` mode argument to its canonical name.
fn parse_fit(raw: &str) -> std::result::Result<&'static str, ToolError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "width" | "fit_width" | "fit-width" => Ok("width"),
        "page" | "fit_page" | "fit-page" => Ok("page"),
        "visible" | "fit_visible" | "fit-visible" => Ok("visible"),
        "actual" | "actual_size" | "actual-size" | "100" | "100%" => Ok("actual"),
        other => Err(ToolError::InvalidArgs(format!("unknown fit {other:?} (width, page, visible, actual)"))),
    }
}

/// Apply `fit` using the matching `ui.command` / `ui.set` call.
fn apply_fit(client: &mut GuiClient, fit: &str) -> Result<()> {
    match fit {
        "width" => {
            client.call("ui.command", json!({ "id": "view.fit_width_scrolling" })).map_err(failed)?;
        }
        "page" => {
            client.call("ui.command", json!({ "id": "view.fit_one_page" })).map_err(failed)?;
        }
        "visible" => {
            client.call("ui.command", json!({ "id": "view.fit_visible" })).map_err(failed)?;
        }
        "actual" => {
            client.call("ui.set", json!({ "key": "zoom", "value": "100" })).map_err(failed)?;
        }
        _ => {}
    }
    Ok(())
}

/// Validate a panel name against `PdfCraftApp::set_option("panel", ...)`.
fn validate_panel(raw: &str) -> Result<&str> {
    if VALID_PANELS.contains(&raw) {
        Ok(raw)
    } else {
        Err(ToolError::InvalidArgs(format!("unknown panel {raw:?} (expected one of: {})", VALID_PANELS.join(", "))))
    }
}

/// Validate a UI mode name against `PdfCraftApp::set_option("mode", ...)`.
fn validate_mode(raw: &str) -> Result<&str> {
    if VALID_MODES.contains(&raw) {
        Ok(raw)
    } else {
        Err(ToolError::InvalidArgs(format!("unknown mode {raw:?} (expected one of: {})", VALID_MODES.join(", "))))
    }
}

/// Validate a page layout name against `PdfCraftApp::set_option("layout", ...)`.
fn validate_layout(raw: &str) -> Result<&str> {
    if VALID_LAYOUTS.contains(&raw) {
        Ok(raw)
    } else {
        Err(ToolError::InvalidArgs(format!("unknown layout {raw:?} (expected one of: {})", VALID_LAYOUTS.join(", "))))
    }
}

/// Validate an optional `modifiers` string array.
fn parse_modifiers(a: &Args) -> Result<Option<Vec<String>>> {
    let Some(val) = a.get("modifiers") else { return Ok(None) };
    let arr = val.as_array().ok_or_else(|| ToolError::InvalidArgs("modifiers must be an array of strings".into()))?;
    if arr.len() > 8 {
        return Err(ToolError::InvalidArgs("modifiers must contain at most 8 entries".into()));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| ToolError::InvalidArgs("each modifier must be a string".into()))?;
        if !VALID_MODIFIERS.contains(&s) {
            return Err(ToolError::InvalidArgs(format!("unknown modifier {s:?} (command, shift, alt, ctrl)")));
        }
        out.push(s.to_owned());
    }
    Ok(Some(out))
}

/// Validate an optional zoom percentage (`8..=6400`).
fn parse_zoom(a: &Args) -> Result<Option<f64>> {
    match a.opt_num("zoom")? {
        None => Ok(None),
        Some(z) if (8.0..=6400.0).contains(&z) => Ok(Some(z)),
        Some(z) => Err(ToolError::InvalidArgs(format!("zoom must be between 8 and 6400 percent (got {z})"))),
    }
}

/// Validate an optional 1-based page number.
fn parse_page_1(a: &Args) -> Result<Option<u64>> {
    match a.opt_int("page")? {
        None => Ok(None),
        Some(p) if p >= 1 => Ok(Some(p as u64)),
        Some(p) => Err(ToolError::InvalidArgs(format!("page must be 1 or greater (got {p})"))),
    }
}

/// Target tab specifier for `gui_navigate`: either a 0-based tab index or a filename/name match.
enum TabSelector {
    Index(usize),
    Name(String),
}

fn parse_tab_selector(a: &Args) -> Result<Option<TabSelector>> {
    let Some(v) = a.get("tab") else { return Ok(None) };
    if let Some(idx) = v.as_i64() {
        let idx = usize::try_from(idx).map_err(|_| ToolError::InvalidArgs(format!("tab index must be 0 or greater (got {idx})")))?;
        return Ok(Some(TabSelector::Index(idx)));
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(ToolError::InvalidArgs("tab name must not be empty".into()));
        }
        return Ok(Some(TabSelector::Name(trimmed.to_owned())));
    }
    Err(ToolError::InvalidArgs("tab must be a 0-based integer index or a filename/name string".into()))
}

/// Pure-Rust standard base64 decoder (RFC 4648) so `gui_bridge` works with or without the `mcp` feature.
fn decode_base64(input: &str) -> std::result::Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut pads = 0usize;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            pads += 1;
            if pads > 2 || qlen < 2 {
                return Err("invalid base64 padding".into());
            }
            quad[qlen] = 0;
            qlen += 1;
        } else {
            if pads > 0 {
                return Err("unexpected base64 data after padding".into());
            }
            let val = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return Err(format!("invalid base64 byte 0x{byte:02x}")),
            };
            quad[qlen] = val;
            qlen += 1;
        }
        if qlen == 4 {
            out.push((quad[0] << 2) | (quad[1] >> 4));
            if pads < 2 {
                out.push((quad[1] << 4) | (quad[2] >> 2));
            }
            if pads == 0 {
                out.push((quad[2] << 6) | quad[3]);
            }
            qlen = 0;
            pads = 0;
        }
    }
    if qlen != 0 {
        return Err("truncated base64 input".into());
    }
    Ok(out)
}

/// Ensure a PNG fits within `max_side × max_side` pixels; downscales cleanly if larger.
fn bound_png(png_bytes: Vec<u8>, max_side: u32) -> Result<(Vec<u8>, u32, u32)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(&png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| failed(format!("invalid PNG from GUI screenshot: {e}")))?;
    let info = reader.info();
    let (w, h) = (info.width, info.height);
    if w == 0 || h == 0 {
        return Err(failed("GUI screenshot returned an empty image"));
    }
    if w <= max_side && h <= max_side {
        return Ok((png_bytes, w, h));
    }
    let Some(buf_size) = reader.output_buffer_size() else {
        return Err(failed("GUI screenshot PNG size overflow"));
    };
    if buf_size > 128 * 1024 * 1024 {
        return Err(failed("GUI screenshot exceeds 128 MiB decoded pixel budget"));
    }
    let mut raw = vec![0u8; buf_size];
    let frame = reader.next_frame(&mut raw).map_err(|e| failed(format!("decode GUI screenshot PNG: {e}")))?;
    let src = &raw[..frame.buffer_size()];
    let rgba = to_rgba(src, frame.color_type, w, h)?;
    let scale = f64::from(max_side) / f64::from(w.max(h));
    let nw = ((f64::from(w) * scale).round() as u32).max(1);
    let nh = ((f64::from(h) * scale).round() as u32).max(1);
    let resized = resize_rgba_bilinear(&rgba, w, h, nw, nh);
    // `encode_png` expects premultiplied RGBA; convert straight RGBA to premultiplied so round-trip stays exact.
    let mut premul = resized;
    for px in premul.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        if a < 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
    let encoded = encode_png(nw, nh, &premul)?;
    Ok((encoded, nw, nh))
}

fn to_rgba(src: &[u8], color_type: png::ColorType, w: u32, h: u32) -> Result<Vec<u8>> {
    let pixels = (w as usize).checked_mul(h as usize).ok_or_else(|| failed("screenshot pixel count overflow"))?;
    match color_type {
        png::ColorType::Rgba => {
            let need = pixels.checked_mul(4).ok_or_else(|| failed("screenshot byte count overflow"))?;
            src.get(..need).map(|s| s.to_vec()).ok_or_else(|| failed("truncated RGBA screenshot"))
        }
        png::ColorType::Rgb => {
            let need = pixels.checked_mul(3).ok_or_else(|| failed("screenshot byte count overflow"))?;
            let rgb = src.get(..need).ok_or_else(|| failed("truncated RGB screenshot"))?;
            let mut out = Vec::with_capacity(pixels * 4);
            for c in rgb.chunks_exact(3) {
                out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
            Ok(out)
        }
        png::ColorType::GrayscaleAlpha => {
            let need = pixels.checked_mul(2).ok_or_else(|| failed("screenshot byte count overflow"))?;
            let ga = src.get(..need).ok_or_else(|| failed("truncated grayscale-alpha screenshot"))?;
            let mut out = Vec::with_capacity(pixels * 4);
            for c in ga.chunks_exact(2) {
                out.extend_from_slice(&[c[0], c[0], c[0], c[1]]);
            }
            Ok(out)
        }
        png::ColorType::Grayscale => {
            let g = src.get(..pixels).ok_or_else(|| failed("truncated grayscale screenshot"))?;
            let mut out = Vec::with_capacity(pixels * 4);
            for &v in g {
                out.extend_from_slice(&[v, v, v, 255]);
            }
            Ok(out)
        }
        other => Err(failed(format!("unsupported PNG color type {other:?}"))),
    }
}

fn resize_rgba_bilinear(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dw as usize) * (dh as usize) * 4];
    let sw_f = f64::from(sw);
    let sh_f = f64::from(sh);
    let dw_f = f64::from(dw);
    let dh_f = f64::from(dh);
    let max_x = sw.saturating_sub(1);
    let max_y = sh.saturating_sub(1);
    for dy in 0..dh {
        let sy = ((f64::from(dy) + 0.5) * sh_f / dh_f - 0.5).clamp(0.0, f64::from(max_y));
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(max_y);
        let fy = sy - f64::from(y0);
        for dx in 0..dw {
            let sx = ((f64::from(dx) + 0.5) * sw_f / dw_f - 0.5).clamp(0.0, f64::from(max_x));
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(max_x);
            let fx = sx - f64::from(x0);
            let idx = |x: u32, y: u32| ((y as usize) * (sw as usize) + (x as usize)) * 4;
            let (i00, i10, i01, i11) = (idx(x0, y0), idx(x1, y0), idx(x0, y1), idx(x1, y1));
            let out_i = ((dy as usize) * (dw as usize) + (dx as usize)) * 4;
            for c in 0..4 {
                let p00 = f64::from(src[i00 + c]);
                let p10 = f64::from(src[i10 + c]);
                let p01 = f64::from(src[i01 + c]);
                let p11 = f64::from(src[i11 + c]);
                let top = p00 + (p10 - p00) * fx;
                let bot = p01 + (p11 - p01) * fx;
                let val = (top + (bot - top) * fy).round().clamp(0.0, 255.0) as u8;
                dst[out_i + c] = val;
            }
        }
    }
    dst
}

impl Automation {
    /// Resolve `control_file` if explicitly passed (confining to `--root` when set),
    /// otherwise discover from `$PDFCRAFT_CONTROL_FILE` or the platform default.
    fn resolve_control_file(&self, a: &Args) -> Result<PathBuf> {
        if let Some(raw) = a.opt_str("control_file")? {
            if raw.trim().is_empty() || raw.contains('\0') {
                return Err(ToolError::InvalidArgs("control_file must be a non-empty file path".into()));
            }
            return self.resolve(raw, false);
        }
        discover_control_file(None)
            .ok_or_else(|| failed("could not determine default PdfCraft control file path; pass control_file or set PDFCRAFT_CONTROL_FILE"))
    }

    fn connect_gui(&self, a: &Args) -> Result<(PathBuf, GuiClient)> {
        let path = self.resolve_control_file(a)?;
        let client = GuiClient::connect(&path).map_err(|e| {
            failed(format!(
                "{e}. Start PdfCraft with `pdfcraft --ai-bridge` (or enable the local AI bridge in Settings) to allow live GUI navigation."
            ))
        })?;
        Ok((path, client))
    }

    pub(crate) fn gui_status(&self, a: &Args) -> Result<Value> {
        let control_path = self.resolve_control_file(a)?;
        let control_str = clean_display_path(&control_path);
        match GuiClient::connect(&control_path) {
            Err(reason) => Ok(json!({
                "running": false,
                "control_file": control_str,
                "reason": reason,
                "hint": "Start PdfCraft with `pdfcraft --ai-bridge` (or enable the local AI agent bridge in Settings) to connect.",
            })),
            Ok(mut client) => {
                let pid = client.endpoint().pid;
                let port = client.endpoint().port;
                let state = client.call("ui.state", json!({})).map_err(failed)?;
                Ok(json!({
                    "running": true,
                    "control_file": control_str,
                    "port": port,
                    "pid": pid,
                    "documents": state["documents"],
                    "active": state["active"],
                    "mode": state["mode"],
                    "left_panel": state["left_panel"],
                    "right_panel": state["right_panel"],
                    "dialog": state["dialog"],
                    "window": state["window"],
                    "state": state,
                }))
            }
        }
    }

    pub(crate) fn gui_open(&self, a: &Args) -> Result<Value> {
        let raw_path = a.str("path")?;
        if raw_path.trim().is_empty() || raw_path.contains('\0') {
            return Err(ToolError::InvalidArgs("path must be a non-empty file path".into()));
        }
        // Validate optional navigation args before touching filesystem/network.
        let page = parse_page_1(a)?;
        let zoom = parse_zoom(a)?;
        let fit = a.opt_str("fit")?.map(parse_fit).transpose()?;
        let panel = a.opt_str("panel")?.map(validate_panel).transpose()?;
        let mode = a.opt_str("mode")?.map(validate_mode).transpose()?;

        // Confine to `--root` when set, and ensure the file exists.
        let resolved = self.resolve(raw_path, false)?;
        let open_path = match resolved.canonicalize() {
            Ok(abs) => abs,
            Err(e) => return Err(failed(format!("{}: {e}", resolved.display()))),
        };
        if !open_path.is_file() {
            return Err(failed(format!("{}: not a regular file", open_path.display())));
        }
        let open_str = clean_display_path(&open_path);

        let (_, mut client) = self.connect_gui(a)?;
        let open_result = client.call("ui.open", json!({ "path": open_str })).map_err(failed)?;
        let mut applied = vec!["open".to_string()];
        if let Some(p) = page {
            client.call("ui.set", json!({ "key": "page", "value": p.to_string() })).map_err(failed)?;
            applied.push(format!("page:{p}"));
        }
        if let Some(z) = zoom {
            client.call("ui.set", json!({ "key": "zoom", "value": format!("{z}") })).map_err(failed)?;
            applied.push(format!("zoom:{z}"));
        }
        if let Some(f) = fit {
            apply_fit(&mut client, f)?;
            applied.push(format!("fit:{f}"));
        }
        if let Some(p) = panel {
            client.call("ui.set", json!({ "key": "panel", "value": p })).map_err(failed)?;
            applied.push(format!("panel:{p}"));
        }
        if let Some(m) = mode {
            client.call("ui.set", json!({ "key": "mode", "value": m })).map_err(failed)?;
            applied.push(format!("mode:{m}"));
        }
        let state = client.call("ui.state", json!({})).unwrap_or(Value::Null);
        Ok(json!({
            "opened": open_str,
            "open_result": open_result,
            "applied": applied,
            "state": state,
        }))
    }

    pub(crate) fn gui_navigate(&self, a: &Args) -> Result<Value> {
        let tab = parse_tab_selector(a)?;
        let page = parse_page_1(a)?;
        let zoom = parse_zoom(a)?;
        let fit = a.opt_str("fit")?.map(parse_fit).transpose()?;
        let panel = a.opt_str("panel")?.map(validate_panel).transpose()?;
        let mode = a.opt_str("mode")?.map(validate_mode).transpose()?;
        let layout = a.opt_str("layout")?.map(validate_layout).transpose()?;
        let find = match a.opt_str("find")? {
            None => None,
            Some(q) if !q.trim().is_empty() && q.len() <= 2000 => Some(q),
            Some(_) => return Err(ToolError::InvalidArgs("find query must be 1–2000 non-whitespace characters".into())),
        };
        if tab.is_none()
            && page.is_none()
            && zoom.is_none()
            && fit.is_none()
            && panel.is_none()
            && mode.is_none()
            && layout.is_none()
            && find.is_none()
        {
            return Err(ToolError::InvalidArgs("gui_navigate requires at least one of: tab, page, zoom, fit, panel, mode, layout, find".into()));
        }

        let (_, mut client) = self.connect_gui(a)?;
        let mut actions = Vec::new();

        if let Some(selector) = tab {
            let switched = switch_gui_tab(&mut client, selector)?;
            actions.push(switched);
        }
        if let Some(p) = page {
            client.call("ui.set", json!({ "key": "page", "value": p.to_string() })).map_err(failed)?;
            actions.push(format!("page:{p}"));
        }
        if let Some(z) = zoom {
            client.call("ui.set", json!({ "key": "zoom", "value": format!("{z}") })).map_err(failed)?;
            actions.push(format!("zoom:{z}"));
        }
        if let Some(f) = fit {
            apply_fit(&mut client, f)?;
            actions.push(format!("fit:{f}"));
        }
        if let Some(l) = layout {
            client.call("ui.set", json!({ "key": "layout", "value": l })).map_err(failed)?;
            actions.push(format!("layout:{l}"));
        }
        if let Some(p) = panel {
            client.call("ui.set", json!({ "key": "panel", "value": p })).map_err(failed)?;
            actions.push(format!("panel:{p}"));
        }
        if let Some(m) = mode {
            client.call("ui.set", json!({ "key": "mode", "value": m })).map_err(failed)?;
            actions.push(format!("mode:{m}"));
        }
        if let Some(q) = find {
            client.call("ui.set", json!({ "key": "find", "value": q })).map_err(failed)?;
            actions.push(format!("find:{q}"));
        }
        let state = client.call("ui.state", json!({})).unwrap_or(Value::Null);
        Ok(json!({ "actions": actions, "state": state }))
    }

    pub(crate) fn gui_command(&self, a: &Args) -> Result<Value> {
        let id = a.str("id")?.trim();
        if id.is_empty() || id.len() > 256 {
            return Err(ToolError::InvalidArgs("id must be a non-empty command id (up to 256 chars)".into()));
        }
        let params = match a.get("params") {
            None => None,
            Some(v) if v.is_object() => Some(v.clone()),
            Some(_) => return Err(ToolError::InvalidArgs("params must be a JSON object".into())),
        };
        let (_, mut client) = self.connect_gui(a)?;
        let mut req = json!({ "id": id });
        if let Some(p) = params {
            req["params"] = p;
        }
        client.call("ui.command", req).map_err(failed)
    }

    pub(crate) fn gui_screenshot(&self, a: &Args) -> Result<Vec<Content>> {
        let region = match a.get("region") {
            None => None,
            Some(v) => {
                let arr = v.as_array().filter(|r| r.len() == 4).ok_or_else(|| ToolError::InvalidArgs("region must be [x0, y0, x1, y1]".into()))?;
                let mut coords = [0.0f64; 4];
                for (i, item) in arr.iter().enumerate() {
                    let n = item
                        .as_f64()
                        .filter(|f| f.is_finite())
                        .ok_or_else(|| ToolError::InvalidArgs("region coordinates must be finite numbers".into()))?;
                    coords[i] = n;
                }
                if coords[2] <= coords[0] || coords[3] <= coords[1] {
                    return Err(ToolError::InvalidArgs("region must satisfy x1 > x0 and y1 > y0".into()));
                }
                Some(coords)
            }
        };
        let max_side = match a.opt_int("max_side")? {
            None => DEFAULT_MAX_SCREENSHOT_SIDE,
            Some(m) if (i64::from(MIN_SCREENSHOT_SIDE)..=i64::from(MAX_SCREENSHOT_SIDE)).contains(&m) => m as u32,
            Some(m) => {
                return Err(ToolError::InvalidArgs(format!("max_side must be between {MIN_SCREENSHOT_SIDE} and {MAX_SCREENSHOT_SIDE} (got {m})")));
            }
        };
        let (_, mut client) = self.connect_gui(a)?;
        let params = match region {
            Some(r) => json!({ "region": r }),
            None => json!({}),
        };
        let result = client.call("ui.screenshot", params).map_err(failed)?;
        let b64 =
            result.get("png_base64").and_then(Value::as_str).ok_or_else(|| failed("PdfCraft GUI screenshot reply did not include png_base64"))?;
        let raw_png = decode_base64(b64).map_err(|e| failed(format!("invalid screenshot base64: {e}")))?;
        let (data, width, height) = bound_png(raw_png, max_side)?;
        Ok(vec![Content::Png { data, width, height }])
    }

    pub(crate) fn gui_inspect(&self, a: &Args) -> Result<Value> {
        let query = a.opt_str("query")?;
        let role = a.opt_str("role")?;
        let focused = a.opt_bool("focused")?;
        let limit = match a.opt_int("limit")? {
            None => None,
            Some(l) if (1..=500).contains(&l) => Some(l as u64),
            Some(l) => return Err(ToolError::InvalidArgs(format!("limit must be between 1 and 500 (got {l})"))),
        };
        let (_, mut client) = self.connect_gui(a)?;
        let mut params = serde_json::Map::new();
        if let Some(q) = query {
            params.insert("query".into(), json!(q));
        }
        if let Some(r) = role {
            params.insert("role".into(), json!(r));
        }
        if let Some(f) = focused {
            params.insert("focused".into(), json!(f));
        }
        if let Some(l) = limit {
            params.insert("limit".into(), json!(l));
        }
        client.call("ui.inspect", Value::Object(params)).map_err(failed)
    }

    pub(crate) fn gui_click(&self, a: &Args) -> Result<Value> {
        let id = a.opt_str("id")?;
        let label = a.opt_str("label")?;
        let x = a.opt_num("x")?;
        let y = a.opt_num("y")?;
        if x.is_some() != y.is_some() {
            return Err(ToolError::InvalidArgs("x and y must be provided together".into()));
        }
        if id.is_none() && label.is_none() && x.is_none() {
            return Err(ToolError::InvalidArgs("gui_click requires id, label, or x and y".into()));
        }
        if let Some(id_s) = id
            && id_s.trim().is_empty()
        {
            return Err(ToolError::InvalidArgs("id must not be empty".into()));
        }
        if let Some(label_s) = label
            && label_s.trim().is_empty()
        {
            return Err(ToolError::InvalidArgs("label must not be empty".into()));
        }
        let button = match a.opt_str("button")? {
            None => None,
            Some(b @ ("primary" | "secondary" | "middle" | "left" | "right")) => Some(b),
            Some(other) => return Err(ToolError::InvalidArgs(format!("unknown button {other:?} (primary, secondary, middle)"))),
        };
        let count = match a.opt_int("count")? {
            None => None,
            Some(c @ 1..=3) => Some(c as u64),
            Some(c) => return Err(ToolError::InvalidArgs(format!("count must be 1, 2 or 3 (got {c})"))),
        };
        let modifiers = parse_modifiers(a)?;

        let (_, mut client) = self.connect_gui(a)?;
        let mut params = serde_json::Map::new();
        if let Some(id_s) = id {
            params.insert("id".into(), json!(id_s));
        } else if let Some(label_s) = label {
            params.insert("label".into(), json!(label_s));
        } else if let (Some(xv), Some(yv)) = (x, y) {
            params.insert("x".into(), json!(xv));
            params.insert("y".into(), json!(yv));
        }
        if let Some(b) = button {
            params.insert("button".into(), json!(b));
        }
        if let Some(c) = count {
            params.insert("count".into(), json!(c));
        }
        if let Some(m) = modifiers {
            params.insert("modifiers".into(), json!(m));
        }
        client.call("ui.click", Value::Object(params)).map_err(failed)
    }

    pub(crate) fn gui_type(&self, a: &Args) -> Result<Value> {
        let text = a.opt_str("text")?;
        let key = a.opt_str("key")?;
        let modifiers = parse_modifiers(a)?;
        if text.is_none() && key.is_none() {
            return Err(ToolError::InvalidArgs("gui_type requires text, key, or both".into()));
        }
        if let Some(t) = text
            && t.len() > 10_000
        {
            return Err(ToolError::InvalidArgs("text must be at most 10,000 bytes".into()));
        }
        if let Some(k) = key
            && (k.trim().is_empty() || k.len() > 64)
        {
            return Err(ToolError::InvalidArgs("key must be a non-empty egui key name (e.g. Enter, Escape, F5)".into()));
        }

        let (_, mut client) = self.connect_gui(a)?;
        let mut out = serde_json::Map::new();
        if let Some(t) = text {
            let res = client.call("ui.type", json!({ "text": t })).map_err(failed)?;
            out.insert("typed".into(), res);
        }
        if let Some(k) = key {
            let mut params = json!({ "key": k });
            if let Some(m) = modifiers {
                params["modifiers"] = json!(m);
            }
            let res = client.call("ui.key", params).map_err(failed)?;
            out.insert("key".into(), res);
        }
        Ok(Value::Object(out))
    }

    pub(crate) fn gui_reload_active(&self, a: &Args) -> Result<Value> {
        let preserve_view = a.opt_bool("preserve_view")?.unwrap_or(true);
        let explicit_path = match a.opt_str("path")? {
            None => None,
            Some(raw) => {
                if raw.trim().is_empty() || raw.contains('\0') {
                    return Err(ToolError::InvalidArgs("path must be a non-empty file path".into()));
                }
                let resolved = self.resolve(raw, false)?;
                let abs = resolved.canonicalize().map_err(|e| failed(format!("{}: {e}", resolved.display())))?;
                if !abs.is_file() {
                    return Err(failed(format!("{}: not a regular file", abs.display())));
                }
                Some(clean_display_path(&abs))
            }
        };

        let (_, mut client) = self.connect_gui(a)?;
        let state = client.call("ui.state", json!({})).map_err(failed)?;
        let active_doc = state
            .get("documents")
            .and_then(Value::as_array)
            .and_then(|docs| docs.iter().find(|d| d.get("active").and_then(Value::as_bool) == Some(true)));

        let saved_page = state.pointer("/active/page").and_then(Value::as_u64);
        let saved_zoom = state.pointer("/active/zoom_percent").and_then(Value::as_f64);
        let active_dirty = active_doc.and_then(|d| d.get("dirty")).and_then(Value::as_bool).unwrap_or(false);
        let active_path = active_doc.and_then(|d| d.get("path")).and_then(Value::as_str).map(str::to_owned);

        let target_path = match (explicit_path, active_path.as_deref()) {
            (Some(p), _) => p,
            (None, Some(p)) if !p.is_empty() => p.to_owned(),
            (None, _) => {
                return Err(failed("the active PdfCraft tab has no file path on disk (or no document is open); pass `path` explicitly"));
            }
        };

        let closing_active = active_doc.is_some();
        if closing_active {
            if active_dirty {
                return Err(failed("the active tab in PdfCraft has unsaved UI edits; save or discard them in the GUI before reloading"));
            }
            client.call("ui.command", json!({ "id": "file.close" })).map_err(failed)?;
        }

        client.call("ui.open", json!({ "path": target_path })).map_err(failed)?;

        let mut restored_page = None;
        let mut restored_zoom = None;
        if preserve_view {
            if let Some(p) = saved_page.filter(|&p| p >= 1)
                && client.call("ui.set", json!({ "key": "page", "value": p.to_string() })).is_ok()
            {
                restored_page = Some(p);
            }
            if let Some(z) = saved_zoom.filter(|z| z.is_finite() && (8.0..=6400.0).contains(z))
                && client.call("ui.set", json!({ "key": "zoom", "value": format!("{z}") })).is_ok()
            {
                restored_zoom = Some(z);
            }
        }
        let fresh_state = client.call("ui.state", json!({})).unwrap_or(Value::Null);
        Ok(json!({
            "reloaded": target_path,
            "closed_previous": closing_active,
            "restored_page": restored_page,
            "restored_zoom": restored_zoom,
            "state": fresh_state,
        }))
    }
}

/// Switch the active tab in PdfCraft by 0-based index or filename/title substring.
fn switch_gui_tab(client: &mut GuiClient, selector: TabSelector) -> Result<String> {
    let state = client.call("ui.state", json!({})).map_err(failed)?;
    let docs = state.get("documents").and_then(Value::as_array).cloned().unwrap_or_default();
    if docs.is_empty() {
        return Err(failed("no documents are open in PdfCraft"));
    }
    let matched = match &selector {
        TabSelector::Index(idx) => docs.iter().find(|d| d.get("tab").and_then(Value::as_u64) == Some(*idx as u64)).or_else(|| docs.get(*idx)),
        TabSelector::Name(query) => {
            let needle = query.to_lowercase();
            docs.iter()
                .find(|d| {
                    d.get("name").and_then(Value::as_str).is_some_and(|n| n.eq_ignore_ascii_case(query))
                        || d.get("path").and_then(Value::as_str).is_some_and(|p| p.eq_ignore_ascii_case(query))
                })
                .or_else(|| {
                    docs.iter().find(|d| {
                        d.get("name").and_then(Value::as_str).is_some_and(|n| n.to_lowercase().contains(&needle))
                            || d.get("path").and_then(Value::as_str).is_some_and(|p| p.to_lowercase().contains(&needle))
                    })
                })
        }
    };
    let Some(doc) = matched else {
        let names: Vec<&str> = docs.iter().filter_map(|d| d.get("name").and_then(Value::as_str)).collect();
        return Err(failed(format!("no open tab matches selector (open tabs: {})", names.join(", "))));
    };
    let tab_idx = doc.get("tab").and_then(Value::as_u64).unwrap_or(0);
    let name = doc.get("name").and_then(Value::as_str).unwrap_or("");
    let dirty = doc.get("dirty").and_then(Value::as_bool).unwrap_or(false);
    if doc.get("active").and_then(Value::as_bool) == Some(true) {
        return Ok(format!("tab:{tab_idx}:already_active"));
    }
    let a11y_label = if dirty { format!("{name} (edited)") } else { name.to_owned() };
    // Prefer inspecting AccessKit Tab widgets to get an exact clickable widget id.
    let mut clicked_id = None;
    if let Ok(inspected) = client.call("ui.inspect", json!({ "role": "Tab", "query": name }))
        && let Some(widgets) = inspected.get("widgets").and_then(Value::as_array)
    {
        let exact =
            widgets.iter().find(|w| w.get("label").and_then(Value::as_str).is_some_and(|l| l == a11y_label || l == name)).or_else(|| widgets.first());
        if let Some(wid) = exact.and_then(|w| w.get("id")).and_then(Value::as_str) {
            clicked_id = Some(wid.to_owned());
        }
    }
    if let Some(wid) = clicked_id {
        client.call("ui.click", json!({ "id": wid })).map_err(failed)?;
    } else {
        client.call("ui.click", json!({ "label": a11y_label })).map_err(failed)?;
    }
    Ok(format!("tab:{tab_idx}:{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef";

    struct MockGuiState {
        calls: Vec<(String, Value)>,
        active_tab: usize,
        page: u64,
        zoom: f64,
        panel: Option<String>,
        mode: String,
        dirty: bool,
        opened_paths: Vec<String>,
        screenshot_b64: String,
    }

    fn tiny_png_base64(width: u32, height: u32) -> String {
        let rgba = vec![200u8; (width * height * 4) as usize];
        let png_bytes = encode_png(width, height, &rgba).unwrap();
        encode_base64_for_test(&png_bytes)
    }

    fn encode_base64_for_test(data: &[u8]) -> String {
        const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
        for chunk in data.chunks(3) {
            let b0 = chunk[0];
            let b1 = chunk.get(1).copied().unwrap_or(0);
            let b2 = chunk.get(2).copied().unwrap_or(0);
            out.push(TABLE[(b0 >> 2) as usize] as char);
            out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            out.push(if chunk.len() > 1 { TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char } else { '=' });
            out.push(if chunk.len() > 2 { TABLE[(b2 & 0x3f) as usize] as char } else { '=' });
        }
        out
    }

    struct MockGuiServer {
        port: u16,
        state: Arc<Mutex<MockGuiState>>,
        _handle: std::thread::JoinHandle<()>,
    }

    fn spawn_mock_gui(initial_path: String, screenshot_size: (u32, u32)) -> MockGuiServer {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(MockGuiState {
            calls: Vec::new(),
            active_tab: 0,
            page: 1,
            zoom: 100.0,
            panel: None,
            mode: "AllTools".into(),
            dirty: false,
            opened_paths: vec![initial_path, "C:\\docs\\second.pdf".into()],
            screenshot_b64: tiny_png_base64(screenshot_size.0, screenshot_size.1),
        }));
        let state_bg = state.clone();
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let st = state_bg.clone();
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let Ok(read_stream) = stream.try_clone() else { return };
                    let mut write_stream = stream;
                    let mut authed = false;
                    for line in BufReader::new(read_stream).lines() {
                        let Ok(line) = line else { break };
                        if line.trim().is_empty() {
                            continue;
                        }
                        let Ok(msg) = serde_json::from_str::<Value>(&line) else { break };
                        let id = msg.get("id").cloned().unwrap_or(Value::Null);
                        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                        let params = msg.get("params").cloned().unwrap_or(Value::Null);
                        if !authed {
                            if method == "auth" && params.get("token").and_then(Value::as_str) == Some(TEST_TOKEN) {
                                authed = true;
                                let _ = writeln!(write_stream, "{}", json!({ "jsonrpc": "2.0", "id": id, "result": { "ok": true } }));
                                continue;
                            }
                            let _ = writeln!(
                                write_stream,
                                "{}",
                                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32001, "message": "bad token" } })
                            );
                            break;
                        }
                        let reply = {
                            let mut g = st.lock().unwrap();
                            g.calls.push((method.to_owned(), params.clone()));
                            match method {
                                "ui.state" => {
                                    let docs: Vec<Value> = g
                                        .opened_paths
                                        .iter()
                                        .enumerate()
                                        .map(|(i, p)| {
                                            let name =
                                                Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.clone());
                                            json!({
                                                "tab": i,
                                                "doc": i + 1,
                                                "name": name,
                                                "path": p,
                                                "pages": 5,
                                                "dirty": g.dirty && i == g.active_tab,
                                                "active": i == g.active_tab,
                                            })
                                        })
                                        .collect();
                                    Ok(json!({
                                        "documents": docs,
                                        "active": { "doc": g.active_tab + 1, "page": g.page, "zoom_percent": g.zoom },
                                        "mode": g.mode,
                                        "left_panel": "Tools",
                                        "right_panel": g.panel,
                                        "dialog": null,
                                        "window": { "width": 1280.0, "height": 800.0, "pixels_per_point": 1.0 },
                                    }))
                                }
                                "ui.open" => {
                                    let p = params["path"].as_str().unwrap_or("").to_owned();
                                    g.opened_paths.push(p.clone());
                                    g.active_tab = g.opened_paths.len() - 1;
                                    Ok(json!({ "opened": p, "password_prompt": false }))
                                }
                                "ui.set" => {
                                    let key = params["key"].as_str().unwrap_or("");
                                    let val = params["value"].as_str().unwrap_or("");
                                    match key {
                                        "page" => g.page = val.parse().unwrap_or(1),
                                        "zoom" => g.zoom = val.parse().unwrap_or(100.0),
                                        "panel" => g.panel = (val != "none").then(|| val.to_owned()),
                                        "mode" => g.mode = val.to_owned(),
                                        _ => {}
                                    }
                                    Ok(json!({ "set": key, "value": val }))
                                }
                                "ui.command" => {
                                    let cmd = params["id"].as_str().unwrap_or("");
                                    if cmd == "file.close" && !g.opened_paths.is_empty() {
                                        let idx = g.active_tab.min(g.opened_paths.len() - 1);
                                        g.opened_paths.remove(idx);
                                        g.active_tab = g.active_tab.min(g.opened_paths.len().saturating_sub(1));
                                    }
                                    Ok(json!({ "ran": cmd }))
                                }
                                "ui.inspect" => Ok(json!({
                                    "widgets": [
                                        { "id": "101", "role": "Tab", "label": "second.pdf", "clickable": true, "enabled": true },
                                        { "id": "202", "role": "Button", "label": "Zoom In", "clickable": true, "enabled": true },
                                    ],
                                    "count": 2,
                                    "truncated": false,
                                })),
                                "ui.click" => {
                                    if params.get("id").and_then(Value::as_str) == Some("101")
                                        || params.get("label").and_then(Value::as_str) == Some("second.pdf")
                                    {
                                        g.active_tab = 1;
                                    }
                                    Ok(json!({ "clicked": params }))
                                }
                                "ui.type" => Ok(json!({ "typed": true })),
                                "ui.key" => Ok(json!({ "key": params["key"] })),
                                "ui.screenshot" => Ok(json!({
                                    "png_base64": g.screenshot_b64,
                                    "width": screenshot_size.0,
                                    "height": screenshot_size.1,
                                    "pixels_per_point": 1.0,
                                })),
                                other => Err(format!("unknown method {other}")),
                            }
                        };
                        let response = match reply {
                            Ok(v) => json!({ "jsonrpc": "2.0", "id": id, "result": v }),
                            Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": e } }),
                        };
                        if writeln!(write_stream, "{response}").is_err() {
                            break;
                        }
                    }
                });
            }
        });
        MockGuiServer { port, state, _handle: handle }
    }

    fn write_private_file(path: &Path, body: &str) {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(path).unwrap().write_all(body.as_bytes()).unwrap();
    }

    fn write_control(dir: &Path, port: u16, token: &str) -> PathBuf {
        let path = dir.join("control.json");
        let body = json!({ "port": port, "token": token, "pid": std::process::id() }).to_string();
        write_private_file(&path, &body);
        path
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pdfcraft-gui-bridge-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn control_file_validation_rejects_bad_ports_and_oversized_files() {
        let dir = temp_dir("validate");
        let bad_port = dir.join("bad_port.json");
        write_private_file(&bad_port, &json!({ "port": 70000, "token": TEST_TOKEN }).to_string());
        assert!(read_control_endpoint(&bad_port).unwrap_err().contains("not a valid TCP port"));

        let zero_port = dir.join("zero_port.json");
        write_private_file(&zero_port, &json!({ "port": 0, "token": TEST_TOKEN }).to_string());
        assert!(read_control_endpoint(&zero_port).unwrap_err().contains("not a valid TCP port"));

        let huge = dir.join("huge.json");
        write_private_file(&huge, &" ".repeat((CONTROL_FILE_MAX as usize) + 10));
        assert!(read_control_endpoint(&huge).unwrap_err().contains("exceeds"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gui_bridge_round_trips_all_tools_against_mock_loopback_server() {
        let dir = temp_dir("roundtrip");
        let sample_pdf = dir.join("invoice.pdf");
        std::fs::write(&sample_pdf, b"%PDF-1.7\n%%EOF\n").unwrap();
        let sample_str = clean_display_path(&sample_pdf);

        let server = spawn_mock_gui(sample_str.clone(), (200, 100));
        let control = write_control(&dir, server.port, TEST_TOKEN);
        let cf = clean_display_path(&control);

        let mut auto = Automation::new();
        let call_json = |a: &mut Automation, tool: &str, args: Value| -> Value {
            match a.call(tool, &args).unwrap().remove(0) {
                Content::Json(v) => v,
                other => panic!("{tool}: expected JSON, got {other:?}"),
            }
        };

        // 1. gui_status live
        let status = call_json(&mut auto, "gui_status", json!({ "control_file": cf }));
        assert_eq!(status["running"], true);
        assert_eq!(status["port"], server.port);
        assert_eq!(status["documents"].as_array().unwrap().len(), 2);

        // 2. gui_status when missing control file returns running: false cleanly
        let missing = clean_display_path(&dir.join("missing.json"));
        let down = call_json(&mut auto, "gui_status", json!({ "control_file": missing }));
        assert_eq!(down["running"], false);

        // 3. gui_open with page, zoom, panel
        let opened =
            call_json(&mut auto, "gui_open", json!({ "path": sample_str, "page": 3, "zoom": 125, "panel": "bookmarks", "control_file": cf }));
        assert!(opened["applied"].as_array().unwrap().iter().any(|v| v == "page:3"));
        assert!(opened["applied"].as_array().unwrap().iter().any(|v| v == "zoom:125"));
        assert!(opened["applied"].as_array().unwrap().iter().any(|v| v == "panel:bookmarks"));

        // 4. gui_navigate (switch tab by name + page + fit + mode + find)
        let nav = call_json(
            &mut auto,
            "gui_navigate",
            json!({ "tab": "second.pdf", "page": 2, "fit": "width", "mode": "read", "find": "Total", "control_file": cf }),
        );
        let actions = nav["actions"].as_array().unwrap();
        assert!(actions.iter().any(|v| v.as_str().is_some_and(|s| s.contains("second.pdf"))));
        assert!(actions.iter().any(|v| v == "page:2"));
        assert!(actions.iter().any(|v| v == "fit:width"));
        assert!(actions.iter().any(|v| v == "mode:read"));
        assert!(actions.iter().any(|v| v == "find:Total"));

        // 5. gui_command
        let cmd = call_json(&mut auto, "gui_command", json!({ "id": "view.theme.dark", "control_file": cf }));
        assert_eq!(cmd["ran"], "view.theme.dark");

        // 6. gui_screenshot returns bounded PNG (200x100 downscaled to max_side 100 -> 100x50)
        let shot = auto.call("gui_screenshot", &json!({ "max_side": 100, "control_file": cf })).unwrap();
        match &shot[0] {
            Content::Png { data, width, height } => {
                assert!(data.starts_with(b"\x89PNG\r\n\x1a\n"));
                assert_eq!((*width, *height), (100, 50));
            }
            other => panic!("expected PNG, got {other:?}"),
        }

        // 7. gui_inspect / gui_click / gui_type
        let inspected = call_json(&mut auto, "gui_inspect", json!({ "query": "Zoom", "control_file": cf }));
        assert_eq!(inspected["count"], 2);
        let clicked = call_json(&mut auto, "gui_click", json!({ "id": "202", "control_file": cf }));
        assert_eq!(clicked["clicked"]["id"], "202");
        let typed = call_json(&mut auto, "gui_type", json!({ "text": "hello", "key": "Enter", "control_file": cf }));
        assert_eq!(typed["typed"]["typed"], true);
        assert_eq!(typed["key"]["key"], "Enter");

        // 8. gui_reload_active closes clean tab, reopens path, restores page/zoom
        {
            let mut g = server.state.lock().unwrap();
            g.active_tab = 0;
            g.page = 4;
            g.zoom = 150.0;
            g.dirty = false;
        }
        let reloaded = call_json(&mut auto, "gui_reload_active", json!({ "control_file": cf }));
        assert_eq!(reloaded["closed_previous"], true);
        assert_eq!(reloaded["restored_page"], 4);
        assert_eq!(reloaded["restored_zoom"], 150.0);

        // 9. gui_reload_active refuses when active tab is dirty
        {
            let mut g = server.state.lock().unwrap();
            g.dirty = true;
        }
        let dirty_err = auto.call("gui_reload_active", &json!({ "control_file": cf })).unwrap_err();
        assert!(dirty_err.to_string().contains("unsaved"), "{dirty_err}");

        // 10. Bad token is rejected during auth handshake
        let bad_control = write_control(&dir, server.port, "wrong-token");
        let bad_err = GuiClient::connect(&bad_control).unwrap_err();
        assert!(bad_err.contains("bad token"), "{bad_err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base64_decoder_handles_valid_and_invalid_inputs() {
        assert_eq!(decode_base64("SGVsbG8gV29ybGQh").unwrap(), b"Hello World!");
        assert_eq!(decode_base64("YQ==").unwrap(), b"a");
        assert_eq!(decode_base64("YWI=").unwrap(), b"ab");
        assert!(decode_base64("not!base64").is_err());
        assert!(decode_base64("abc").is_err());
    }
}
