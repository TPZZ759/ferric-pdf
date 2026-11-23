//! `cargo xtask edit-fidelity <dir>`: how faithfully Edit text keeps the original look, measured
//! on real PDFs.
//!
//! Every PDF under `<dir>` (its first pages) is driven through `pdfcraft-cli mcp`, one child process
//! per file, so a crash or a hang costs one file and is reported. Per page it measures:
//! - **identity**: each paragraph (from `text_paragraphs`) and each line (`text_lines`) replaced
//!   with its own text, the page rendered before and after; the share of changed pixels inside the
//!   item's box (padded 2 pt) and on the whole page. Ideal: 0.
//! - **retype**: one word of a paragraph replaced by another made only of its own characters (a
//!   word from the middle of the paragraph on reversed, or two words swapped). The paragraph must
//!   read the new text, keep its fonts (no fallback font appears in its box), and leave the page outside its box unchanged. The box is
//!   the glyphs' advances, so ink of the paragraph's own changed glyphs that sticks out of it
//!   (italic tails, swashes; connected to changes inside the box and at most 0.3 em past it) is
//!   reported apart (`overhang_px`) and not counted as a change outside.
//!   The page outside the *edited lines* is measured too (`outside_lines_changed_px`): the lines
//!   whose text changed (the edited one, and the rows after it when the paragraph legitimately
//!   reflows), before and after, padded like the box. A whole-paragraph box hides a rewrite that
//!   moves or redraws its other lines; this doesn't. And `unedited_lines_reemitted` counts the
//!   lines whose text didn't change but whose text-showing operators did (font, size, `Tz`, `Tc`,
//!   `Tw`, rise, render mode, colour, matrix, position or codes), read with lopdf from the file
//!   before and the edit saved to a temporary file.
//!   Retypes are also summarised for rotated lines, for styled paragraphs (whose lines are
//!   in more than one font) and for recognised text over scans (whose look is the scan's: there
//!   "keeps its fonts" means no visible text in another font appeared over it).
//! - **coverage**: words a reader extracts (`text_extract`) against words Edit text can reach
//!   (`text_lines`); words inside Form XObjects (`page_images` kind form) are their own category.
//! - **errors**: tool errors, timeouts and crashes.
//!
//! Writes a JSON report and a Markdown summary beside it, with the worst paragraphs and a guessed
//! cause for each (from the page's content stream, read with lopdf).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::gates;

/// Padding around a paragraph's box, in points.
const PAD_PT: f64 = 2.0;
/// How far (in ems of the paragraph's size) the ink of its own glyphs may reach past its box: the
/// box is the glyphs' advances, and italic tails, swashes and accents stick out of it.
const OVERHANG_EM: f64 = 0.3;
/// A pixel counts as changed when a channel moved by more than this (out of 255).
const DIFF_THRESHOLD: u8 = 16;
/// Identity diffs below this share of the box count as faithful (0.1 %).
const GOOD: f64 = 0.001;
/// What a tool says when the document's permissions forbid changing it.
const RESTRICTED: &str = "security settings don't allow changes";

/// What the editor says when it refuses to edit text something drawn later paints over (a filled
/// shape, or a picture that isn't the page's scan): the change would show nowhere. Such text is
/// not editable as visible text, and the refusal is the expected answer, not a failed edit.
const HIDDEN: &str = "so changing it would change nothing that shows";
/// Most Form XObjects per page whose text is extracted for the coverage split.
const MAX_FORMS: usize = 24;

const USAGE: &str = "usage: cargo xtask edit-fidelity <dir>... [--report out.json] [--limit N] [--max-bytes 2000000] \
[--cli path/to/pdfcraft-cli] [--pages 5] [--timeout 60] [--budget-minutes M] [--paragraphs 20] [--lines 20] \
[--retype 6] [--dpi 100] [--jobs 3] [--label name]";

struct Options {
    /// Where file names are shown from: the folder, or the first folder's parent.
    dir: PathBuf,
    dirs: Vec<PathBuf>,
    report: PathBuf,
    limit: usize,
    max_bytes: u64,
    cli: Option<PathBuf>,
    pages: u64,
    timeout: Duration,
    budget: Option<Duration>,
    paragraphs: usize,
    lines: usize,
    retypes: usize,
    dpi: f64,
    jobs: usize,
    label: String,
}

fn options(args: &[String]) -> anyhow::Result<Options> {
    let mut o = Options {
        dir: PathBuf::new(),
        dirs: Vec::new(),
        report: gates::target_dir().join("edit-fidelity.json"),
        limit: usize::MAX,
        max_bytes: 2_000_000,
        cli: None,
        pages: 5,
        timeout: Duration::from_secs(60),
        budget: None,
        paragraphs: 20,
        lines: 20,
        retypes: 6,
        dpi: 100.0,
        jobs: 3,
        label: String::new(),
    };
    let mut dirs = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if !a.starts_with("--") {
            dirs.push(PathBuf::from(a));
            continue;
        }
        let v = it.next().with_context(|| format!("{a} needs a value\n{USAGE}"))?;
        let num = || v.parse::<f64>().ok().filter(|x| x.is_finite() && *x >= 0.0).with_context(|| format!("{a}: expected a number, got {v:?}"));
        match a.as_str() {
            "--report" => o.report = PathBuf::from(v),
            "--limit" => o.limit = num()? as usize,
            "--max-bytes" => o.max_bytes = num()? as u64,
            "--cli" => o.cli = Some(PathBuf::from(v)),
            "--pages" => o.pages = (num()? as u64).max(1),
            "--timeout" => o.timeout = Duration::from_secs_f64(num()?.max(1.0)),
            "--budget-minutes" => o.budget = Some(Duration::from_secs_f64(num()? * 60.0)),
            "--paragraphs" => o.paragraphs = num()? as usize,
            "--lines" => o.lines = num()? as usize,
            "--retype" => o.retypes = num()? as usize,
            "--dpi" => o.dpi = num()?.clamp(36.0, 300.0),
            "--jobs" => o.jobs = (num()? as usize).clamp(1, 16),
            "--label" => o.label = v.clone(),
            _ => bail!("unknown option {a}\n{USAGE}"),
        }
    }
    if dirs.is_empty() {
        bail!("missing folder\n{USAGE}");
    }
    if let Some(d) = dirs.iter().find(|d| !d.is_dir()) {
        bail!("{} is not a folder", d.display());
    }
    o.dir = match dirs.as_slice() {
        [one] => one.clone(),
        [first, ..] => first.parent().map_or_else(|| first.clone(), Path::to_path_buf),
        [] => PathBuf::new(),
    };
    o.dirs = dirs;
    if o.label.is_empty() {
        o.label = o.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    }
    Ok(o)
}

pub fn run(args: &[String]) -> anyhow::Result<()> {
    let o = options(args)?;
    let cli = match &o.cli {
        Some(c) => c.clone(),
        None => {
            gates::run_args(&["build", "--release", "-p", "pdfcraft-cli"])?;
            gates::release_cli()
        }
    };
    if !cli.is_file() {
        bail!("{} not found", cli.display());
    }
    let all: Vec<PathBuf> = o.dirs.iter().flat_map(|d| pdfs(d)).collect();
    let found = all.len();
    let mut files: Vec<(PathBuf, u64)> = all.into_iter().filter_map(|p| std::fs::metadata(&p).ok().map(|m| (p, m.len()))).collect();
    let too_big = files.iter().filter(|(_, n)| *n > o.max_bytes).count();
    files.retain(|(_, n)| *n <= o.max_bytes);
    files.truncate(o.limit);
    eprintln!("edit-fidelity: {found} PDFs under {}, {too_big} over {} bytes, measuring {}", o.dir.display(), o.max_bytes, files.len());
    let started = Instant::now();
    let total = files.len();
    let queue = Mutex::new(files.into_iter().enumerate().collect::<VecDeque<_>>());
    let results: Mutex<Vec<(usize, FileReport)>> = Mutex::new(Vec::new());
    let out_of_time = Mutex::new(0usize);
    std::thread::scope(|s| {
        for _ in 0..o.jobs {
            s.spawn(|| {
                loop {
                    let next = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                    let Some((i, (path, bytes))) = next else { break };
                    if o.budget.is_some_and(|b| started.elapsed() > b) {
                        *out_of_time.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                        continue;
                    }
                    let r = measure_file(&cli, &path, bytes, &o);
                    eprintln!(
                        "[{:>4}/{total}] {:<9} {:>6} ms  {}",
                        i + 1,
                        r.status,
                        r.elapsed_ms,
                        path.strip_prefix(&o.dir).unwrap_or(&path).display()
                    );
                    results.lock().unwrap_or_else(|e| e.into_inner()).push((i, r));
                }
            });
        }
    });
    let mut results = results.into_inner().unwrap_or_else(|e| e.into_inner());
    results.sort_by_key(|(i, _)| *i);
    let files: Vec<FileReport> = results.into_iter().map(|(_, r)| r).collect();
    let skipped_budget = out_of_time.into_inner().unwrap_or_else(|e| e.into_inner());
    let summary = summarize(&files, found, too_big, skipped_budget, started.elapsed());
    let report = json!({
        "tool": "cargo xtask edit-fidelity",
        "label": o.label,
        "dir": o.dir.to_string_lossy(),
        "dirs": o.dirs.iter().map(|d| d.to_string_lossy().into_owned()).collect::<Vec<_>>(),
        "cli": cli.to_string_lossy(),
        "settings": {
            "dpi": o.dpi, "pad_pt": PAD_PT, "diff_threshold": DIFF_THRESHOLD, "pages_per_file": o.pages,
            "timeout_s": o.timeout.as_secs(), "paragraphs_per_page": o.paragraphs, "lines_per_page": o.lines,
            "retypes_per_page": o.retypes, "max_bytes": o.max_bytes, "limit": if o.limit == usize::MAX { Value::Null } else { json!(o.limit) },
        },
        "summary": summary,
        "files": files,
    });
    if let Some(parent) = o.report.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(&o.report, serde_json::to_string_pretty(&report)? + "\n").with_context(|| format!("writing {}", o.report.display()))?;
    let md = o.report.with_extension("md");
    let text = markdown(&o, &cli, &summary, &files);
    std::fs::write(&md, &text).with_context(|| format!("writing {}", md.display()))?;
    println!("{}", text.lines().take(40).collect::<Vec<_>>().join("\n"));
    println!("\nreport: {}\nsummary: {}", o.report.display(), md.display());
    Ok(())
}

/// The PDFs under `dir`, recursively (sorted, symlinked folders not followed).
fn pdfs(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let p = e.path();
            if t.is_dir() && depth < 32 {
                stack.push((p, depth + 1));
            } else if t.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pdf")) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

// ---- report records ------------------------------------------------------------------------------

#[derive(Serialize, Default)]
struct FileReport {
    file: String,
    bytes: u64,
    /// ok, open-error, read-only, restricted (permissions forbid changes), timeout, crash, error.
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    elapsed_ms: u128,
    pages: Vec<PageReport>,
}

#[derive(Serialize, Default)]
struct PageReport {
    page: u64,
    paragraphs_total: usize,
    lines_total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    identity: Vec<Identity>,
    line_identity: Vec<Identity>,
    retype: Vec<Retype>,
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage: Option<Coverage>,
    /// Times the page drew differently after a retype was saved (to measure its operators) and
    /// undone: saving changed how the session draws it (an annotation appearance it made up went
    /// away). Later retypes are compared with the page as it is then drawn.
    #[serde(skip_serializing_if = "is_zero")]
    save_changed_look: usize,
    /// Edits (identity or retype) the editor refused because the text is painted over by
    /// something drawn later: not measured.
    #[serde(skip_serializing_if = "is_zero")]
    hidden_refused: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Serialize, Default, Clone)]
struct Identity {
    index: u64,
    text: String,
    font: String,
    rect: [f64; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    box_diff: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    page_diff: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fonts_kept: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reads_back: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<String>,
}

#[derive(Serialize, Default)]
struct Retype {
    paragraph: u64,
    /// The paragraph's baseline direction on the displayed page (degrees).
    angle: f64,
    /// Whether the paragraph mixes styles (its lines are in more than one font).
    styled: bool,
    /// Whether the paragraph is recognised text over a scan: its look is the scan's, repainted
    /// by the edit, and its invisible words are written again in the editor's own invisible font.
    scanned: bool,
    from: String,
    to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reads_new: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fonts_kept: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outside_changed_px: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outside_diff: Option<f64>,
    /// Changed pixels outside the box that are the paragraph's own glyph ink sticking out of it
    /// (not counted in `outside_changed_px`).
    #[serde(skip_serializing_if = "Option::is_none")]
    overhang_px: Option<u64>,
    /// Lines whose text changed: before the edit, and after it.
    #[serde(skip_serializing_if = "Option::is_none")]
    edited_lines: Option<(usize, usize)>,
    /// Changed pixels outside the edited lines' boxes (padded like the paragraph's box), less
    /// their own overhanging ink.
    #[serde(skip_serializing_if = "Option::is_none")]
    outside_lines_changed_px: Option<u64>,
    /// Lines whose text the edit didn't change, and how many of them it wrote again anyway
    /// (their text-showing operators differ).
    #[serde(skip_serializing_if = "Option::is_none")]
    unedited_lines: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unedited_lines_reemitted: Option<usize>,
    /// Changed pixels anywhere on the page.
    #[serde(skip_serializing_if = "Option::is_none")]
    page_changed_px: Option<u64>,
    /// The edit changed nothing: no pixel on the page and no line's text (it was dropped). A
    /// failure.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    no_change: bool,
    /// The text changed but no pixel did: the edited text is off the page, clipped away or
    /// invisible (render mode 3). Not a failure.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    invisible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// (`no_change`, `invisible`) of a retype from the pixels it changed on the page and whether the
/// page's text changed.
fn change_kind(page_changed_px: u64, text_changed: bool) -> (bool, bool) {
    (page_changed_px == 0 && !text_changed, page_changed_px == 0 && text_changed)
}

/// Whether the page's lines read differently, in their order (two words swapped between lines
/// change no line's text but the page's).
fn text_changed(before: &[Item], after: &[Item]) -> bool {
    !before.iter().map(|l| normalized(&l.text)).eq(after.iter().map(|l| normalized(&l.text)))
}

#[derive(Serialize, Default, Clone, Copy)]
struct Coverage {
    /// Words the page's extracted text has.
    extracted: usize,
    /// Of those, words also in its editable lines.
    editable: usize,
    /// The rest; `form_xobject` of them are inside Form XObjects.
    missing: usize,
    form_xobject: usize,
}

// ---- the child process ---------------------------------------------------------------------------

/// Why measuring a file stopped early.
enum Fatal {
    Timeout,
    Crash(String),
}

/// A tool's result, or the error message it returned.
type ToolResult = Result<Value, String>;

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<String>,
    id: u64,
    deadline: Instant,
}

impl Mcp {
    fn start(cli: &Path, deadline: Instant) -> anyhow::Result<Mcp> {
        let mut child = Command::new(cli)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("spawning {}", cli.display()))?;
        let stdin = child.stdin.take().context("no stdin")?;
        let stdout = child.stdout.take().context("no stdout")?;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Mcp { child, stdin, rx, id: 0, deadline })
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, Fatal> {
        self.id += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": self.id, "method": method, "params": params });
        if writeln!(self.stdin, "{msg}").and_then(|()| self.stdin.flush()).is_err() {
            return Err(self.crashed());
        }
        loop {
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Fatal::Timeout);
            }
            match self.rx.recv_timeout(left) {
                Ok(line) => {
                    let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                    if v["id"].as_u64() == Some(self.id) {
                        return Ok(v);
                    }
                }
                Err(RecvTimeoutError::Timeout) => return Err(Fatal::Timeout),
                Err(RecvTimeoutError::Disconnected) => return Err(self.crashed()),
            }
        }
    }

    fn crashed(&mut self) -> Fatal {
        std::thread::sleep(Duration::from_millis(50));
        match self.child.try_wait() {
            Ok(Some(status)) => Fatal::Crash(format!("pdfcraft-cli exited: {status}")),
            _ => Fatal::Crash("pdfcraft-cli closed its output".into()),
        }
    }

    fn tool(&mut self, name: &str, args: Value) -> Result<ToolResult, Fatal> {
        let v = self.request("tools/call", json!({ "name": name, "arguments": args }))?;
        if let Some(e) = v.get("error") {
            return Ok(Err(e["message"].as_str().unwrap_or("protocol error").to_string()));
        }
        let r = &v["result"];
        if r["isError"].as_bool() == Some(true) {
            return Ok(Err(r["content"][0]["text"].as_str().unwrap_or("tool error").to_string()));
        }
        Ok(Ok(r.get("structuredContent").cloned().unwrap_or_else(|| r.clone())))
    }

    fn render(&mut self, doc: u64, page: u64, dpi: f64) -> Result<Result<Image, String>, Fatal> {
        let r = match self.tool("page_render", json!({ "doc": doc, "page": page, "dpi": dpi }))? {
            Ok(r) => r,
            Err(e) => return Ok(Err(e)),
        };
        let data = r["content"].as_array().and_then(|c| c.iter().find(|x| x["type"] == "image")).and_then(|x| x["data"].as_str());
        Ok(data
            .ok_or_else(|| "no image in the result".to_string())
            .and_then(|d| base64(d).ok_or_else(|| "bad base64".into()))
            .and_then(|png| decode_png(&png)))
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'=').collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut acc = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            acc |= val(*c)? << (18 - 6 * i);
        }
        let n = chunk.len().saturating_sub(1);
        out.extend_from_slice(&acc.to_be_bytes()[1..1 + n]);
    }
    Some(out)
}

struct Image {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

fn decode_png(bytes: &[u8]) -> Result<Image, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("png too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let (w, h) = (info.width as usize, info.height as usize);
    let channels = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        png::ColorType::Indexed => return Err("indexed png".into()),
    };
    let mut rgba = Vec::with_capacity(w * h * 4);
    for px in buf.chunks(channels).take(w * h) {
        match px {
            [r, g, b, a] => rgba.extend_from_slice(&[*r, *g, *b, *a]),
            [r, g, b] => rgba.extend_from_slice(&[*r, *g, *b, 255]),
            [l, a] => rgba.extend_from_slice(&[*l, *l, *l, *a]),
            [l] => rgba.extend_from_slice(&[*l, *l, *l, 255]),
            _ => {}
        }
    }
    if rgba.len() != w * h * 4 {
        return Err("short png".into());
    }
    Ok(Image { w, h, rgba })
}

/// A box in top-left-origin points → pixel bounds `[x0, y0, x1, y1)`, padded and clamped.
fn pixel_box(r: [f64; 4], pad: f64, dpi: f64, img: &Image) -> [usize; 4] {
    let k = dpi / 72.0;
    let clamp = |v: f64, max: usize| if v.is_finite() { v.clamp(0.0, max as f64) as usize } else { 0 };
    [
        clamp(((r[0] - pad) * k).floor(), img.w),
        clamp(((r[1] - pad) * k).floor(), img.h),
        clamp(((r[2] + pad) * k).ceil(), img.w),
        clamp(((r[3] + pad) * k).ceil(), img.h),
    ]
}

/// Changed pixels and pixels looked at: inside `b` (or, with `outside`, everywhere else).
fn changed(a: &Image, b: &Image, area: Option<[usize; 4]>, outside: bool) -> (u64, u64) {
    if a.w != b.w || a.h != b.h {
        return (1, 1);
    }
    let (mut n, mut total) = (0u64, 0u64);
    for y in 0..a.h {
        for x in 0..a.w {
            let inside = area.is_none_or(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3]);
            if inside == outside && area.is_some() {
                continue;
            }
            total += 1;
            let i = (y * a.w + x) * 4;
            let (p, q) = (&a.rgba[i..i + 4], &b.rgba[i..i + 4]);
            if p.iter().zip(q).any(|(u, v)| u.abs_diff(*v) > DIFF_THRESHOLD) {
                n += 1;
            }
        }
    }
    (n, total)
}

/// Changed pixels outside `area` that belong to glyphs changed inside it: reached from a changed
/// pixel inside through changed neighbours (8-connected), at most `reach` pixels outside `area`.
fn overhang(a: &Image, b: &Image, area: [usize; 4], reach: f64) -> u64 {
    if a.w != b.w || a.h != b.h || !reach.is_finite() || reach <= 0.0 {
        return 0;
    }
    let reach = reach.ceil() as usize;
    let [x0, y0, x1, y1] = area;
    let differs = |x: usize, y: usize| {
        let i = (y * a.w + x) * 4;
        a.rgba[i..i + 4].iter().zip(&b.rgba[i..i + 4]).any(|(u, v)| u.abs_diff(*v) > DIFF_THRESHOLD)
    };
    // The window the overhang may lie in.
    let (wx0, wy0) = (x0.saturating_sub(reach), y0.saturating_sub(reach));
    let (wx1, wy1) = ((x1 + reach).min(a.w), (y1 + reach).min(a.h));
    let (ww, wh) = (wx1.saturating_sub(wx0), wy1.saturating_sub(wy0));
    let inside = |x: usize, y: usize| x >= x0 && x < x1 && y >= y0 && y < y1;
    let mut seen = vec![false; ww * wh];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for y in y0..y1.min(a.h) {
        for x in x0..x1.min(a.w) {
            if differs(x, y) {
                seen[(y - wy0) * ww + (x - wx0)] = true;
                stack.push((x, y));
            }
        }
    }
    let mut n = 0u64;
    while let Some((x, y)) = stack.pop() {
        for (dx, dy) in [(-1i64, -1i64), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
            let (nx, ny) = (x as i64 + dx, y as i64 + dy);
            if nx < wx0 as i64 || ny < wy0 as i64 || nx >= wx1 as i64 || ny >= wy1 as i64 {
                continue;
            }
            let (nx, ny) = (nx as usize, ny as usize);
            let k = (ny - wy0) * ww + (nx - wx0);
            if seen[k] || !differs(nx, ny) {
                continue;
            }
            seen[k] = true;
            if !inside(nx, ny) {
                n += 1;
            }
            stack.push((nx, ny));
        }
    }
    n
}

fn share((n, total): (u64, u64)) -> f64 {
    if total == 0 { 0.0 } else { n as f64 / total as f64 }
}

// ---- measuring -----------------------------------------------------------------------------------

fn measure_file(cli: &Path, path: &Path, bytes: u64, o: &Options) -> FileReport {
    let start = Instant::now();
    let mut rep = FileReport { file: path.to_string_lossy().into_owned(), bytes, ..Default::default() };
    match Mcp::start(cli, start + o.timeout) {
        Err(e) => {
            rep.status = "error".into();
            rep.error = Some(format!("{e:#}"));
        }
        Ok(mut mcp) => match measure(&mut mcp, path, o, &mut rep) {
            Ok(()) => {
                if rep.status.is_empty() {
                    rep.status = "ok".into();
                }
            }
            Err(Fatal::Timeout) => {
                rep.status = "timeout".into();
                rep.error = Some(format!("stopped after {} s", o.timeout.as_secs()));
            }
            Err(Fatal::Crash(m)) => {
                rep.status = "crash".into();
                rep.error = Some(m);
            }
        },
    }
    tag_causes(path, &mut rep);
    rep.elapsed_ms = start.elapsed().as_millis();
    rep
}

fn measure(m: &mut Mcp, path: &Path, o: &Options, rep: &mut FileReport) -> Result<(), Fatal> {
    m.request(
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "xtask-edit-fidelity", "version": "1" } }),
    )?;
    let opened = match m.tool("doc_open", json!({ "path": path.to_string_lossy() }))? {
        Ok(v) => v,
        Err(e) => {
            rep.status = "open-error".into();
            rep.error = Some(e);
            return Ok(());
        }
    };
    let Some(doc) = opened["doc"].as_u64() else {
        rep.status = "open-error".into();
        rep.error = Some("no document id".into());
        return Ok(());
    };
    if opened["editable"].as_bool() == Some(false) {
        rep.status = "read-only".into();
        rep.error = opened["read_only_reason"].as_str().map(str::to_owned);
        return Ok(());
    }
    let pages = opened["pages"].as_u64().unwrap_or(0).min(o.pages);
    for p in 1..=pages {
        let mut pr = PageReport { page: p, ..Default::default() };
        let r = measure_page(m, doc, p, path, o, &mut pr);
        let restricted = pr.error.as_deref().is_some_and(|e| e.contains(RESTRICTED));
        if restricted {
            rep.status = "restricted".into();
            rep.error = pr.error.take();
            return r;
        }
        rep.pages.push(pr);
        r?;
    }
    Ok(())
}

/// A paragraph or line from the tool's listing.
struct Item {
    index: u64,
    text: String,
    font: String,
    rect: [f64; 4],
    /// The baseline's direction on the displayed page, degrees (0 for ordinary text).
    angle: f64,
    /// A paragraph's lines (`text_lines` numbers).
    lines: Vec<u64>,
    /// Recognised text over a scan (invisible words over the page image).
    scanned: bool,
    /// The font size (points).
    size: f64,
}

fn items(v: &Value, key: &str, index: &str) -> Vec<Item> {
    v[key]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| Item {
                    index: x[index].as_u64().unwrap_or(0),
                    text: x["text"].as_str().unwrap_or("").to_string(),
                    font: x["font"].as_str().unwrap_or("").to_string(),
                    rect: rect(&x["rect"]),
                    angle: x["angle"].as_f64().unwrap_or(0.0),
                    lines: x["lines"].as_array().map(|l| l.iter().filter_map(Value::as_u64).collect()).unwrap_or_default(),
                    scanned: x["scanned"].as_bool().unwrap_or(false),
                    size: x["size"].as_f64().unwrap_or(0.0),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn rect(v: &Value) -> [f64; 4] {
    let n = |i: usize| v[i].as_f64().unwrap_or(0.0);
    [n(0), n(1), n(2), n(3)]
}

/// Evenly spread indexes: at most `k` of `0..n`.
fn sample(n: usize, k: usize) -> Vec<usize> {
    if n <= k { (0..n).collect() } else { (0..k).map(|i| i * n / k).collect() }
}

fn normalized(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn overlaps(a: [f64; 4], b: [f64; 4], pad: f64) -> bool {
    a[0] < b[2] + pad && b[0] < a[2] + pad && a[1] < b[3] + pad && b[1] < a[3] + pad
}

/// Whether every line drawn over `r` after an edit is in a font that was there before (no
/// fallback font appeared), and something is still drawn there.
fn fonts_kept(before: &[Item], after: &[Item], r: [f64; 4]) -> bool {
    let old: Vec<&str> = before.iter().filter(|l| overlaps(l.rect, r, 0.5)).map(|l| l.font.as_str()).collect();
    let mut new = after.iter().filter(|l| overlaps(l.rect, r, 0.5)).peekable();
    new.peek().is_some() && new.all(|l| old.contains(&l.font.as_str()))
}

/// [`fonts_kept`] for recognised text over a scan: the new letters are drawn into the scan (or as
/// outlines over it) in its measured look, and the words are written again as recognised text in
/// the editor's invisible font, so what matters is that every line drawn over `r` afterwards is
/// still recognised text (no visible text in a substitute font appeared), or in a font from before.
fn scan_fonts_kept(before: &[Item], after: &[Item], r: [f64; 4]) -> bool {
    let old: Vec<&str> = before.iter().filter(|l| overlaps(l.rect, r, 0.5)).map(|l| l.font.as_str()).collect();
    let mut new = after.iter().filter(|l| overlaps(l.rect, r, 0.5)).peekable();
    new.peek().is_some() && new.all(|l| l.scanned || old.contains(&l.font.as_str()))
}

/// The page back as it was; `false` when undo failed (the rest of the page is then skipped).
fn undo(m: &mut Mcp, doc: u64, pr: &mut PageReport) -> Result<bool, Fatal> {
    match m.tool("edit_undo", json!({ "doc": doc }))? {
        Ok(_) => Ok(true),
        Err(e) => {
            pr.error = Some(format!("undo failed: {e}"));
            Ok(false)
        }
    }
}

fn measure_page(m: &mut Mcp, doc: u64, page: u64, path: &Path, o: &Options, pr: &mut PageReport) -> Result<(), Fatal> {
    let at = json!({ "doc": doc, "page": page });
    let paras = match m.tool("text_paragraphs", at.clone())? {
        Ok(v) => items(&v, "paragraphs", "paragraph"),
        Err(e) => {
            pr.error = Some(format!("text_paragraphs: {e}"));
            return Ok(());
        }
    };
    let lines = match m.tool("text_lines", at.clone())? {
        Ok(v) => items(&v, "lines", "line"),
        Err(e) => {
            pr.error = Some(format!("text_lines: {e}"));
            return Ok(());
        }
    };
    pr.paragraphs_total = paras.len();
    pr.lines_total = lines.len();
    pr.coverage = coverage(m, doc, page, &lines)?;
    if paras.is_empty() {
        return Ok(());
    }
    let mut base = match m.render(doc, page, o.dpi)? {
        Ok(i) => i,
        Err(e) => {
            pr.error = Some(format!("page_render: {e}"));
            return Ok(());
        }
    };
    // Identity, paragraphs then lines.
    for (kind, list, n) in [("paragraph", &paras, o.paragraphs), ("line", &lines, o.lines)] {
        for i in sample(list.len(), n) {
            let it = &list[i];
            let mut rec = Identity { index: it.index, text: clip(&it.text, 120), font: it.font.clone(), rect: it.rect, ..Default::default() };
            match m.tool("text_edit", json!({ "doc": doc, "page": page, kind: it.index, "text": it.text }))? {
                // The document's permissions forbid changes: nothing on it can be measured.
                Err(e) if e.contains(RESTRICTED) => {
                    pr.error = Some(e);
                    return Ok(());
                }
                Err(e) if e.contains(HIDDEN) => {
                    pr.hidden_refused += 1;
                    continue;
                }
                Err(e) => rec.error = Some(e),
                Ok(_) => {
                    let after_lines = m.tool("text_lines", at.clone())?.ok().map(|v| items(&v, "lines", "line"));
                    rec.fonts_kept = after_lines.as_ref().map(|a| fonts_kept(&lines, a, it.rect));
                    rec.reads_back = if kind == "line" {
                        after_lines.as_ref().map(|a| a.iter().any(|l| normalized(&l.text) == normalized(&it.text)))
                    } else {
                        m.tool("text_paragraphs", at.clone())?
                            .ok()
                            .map(|v| items(&v, "paragraphs", "paragraph").iter().any(|p| normalized(&p.text) == normalized(&it.text)))
                    };
                    match m.render(doc, page, o.dpi)? {
                        Ok(img) => {
                            rec.box_diff = Some(share(changed(&base, &img, Some(pixel_box(it.rect, PAD_PT, o.dpi, &base)), false)));
                            rec.page_diff = Some(share(changed(&base, &img, None, false)));
                        }
                        Err(e) => rec.error = Some(format!("page_render: {e}")),
                    }
                    if !undo(m, doc, pr)? {
                        push(pr, kind, rec);
                        return Ok(());
                    }
                }
            }
            push(pr, kind, rec);
        }
    }
    // Retype one word per paragraph.
    let candidates: Vec<(usize, (String, String, String))> =
        paras.iter().enumerate().filter_map(|(i, p)| retype_word(&p.text).map(|r| (i, r))).collect();
    // The page's text-showing operators as the file draws them (for `unedited_lines_reemitted`).
    // A file lopdf can't read as it is (a damaged cross-reference table, say) is read as the
    // CLI saves it unedited: a rewrite keeps every content stream as it was.
    let source_ops = match candidates.is_empty() {
        true => None,
        false => match show_ops(path, page) {
            Some(ops) => Some(ops),
            None => match save_copy(m, doc)? {
                Some(copy) => {
                    let ops = show_ops(&copy, page);
                    let _ = std::fs::remove_file(&copy);
                    ops
                }
                None => None,
            },
        },
    };
    for j in sample(candidates.len(), o.retypes) {
        let (i, (from, to, text)) = &candidates[j];
        let p = &paras[*i];
        let fonts: std::collections::BTreeSet<&str> = lines.iter().filter(|l| p.lines.contains(&l.index)).map(|l| l.font.as_str()).collect();
        let styled = fonts.len() > 1;
        let mut rec =
            Retype { paragraph: p.index, angle: p.angle, styled, scanned: p.scanned, from: from.clone(), to: to.clone(), ..Default::default() };
        if std::env::var_os("FIDELITY_DEBUG").is_some() {
            eprintln!("retype {} page {page} paragraph {}: {from:?} -> {to:?}", path.display(), p.index);
        }
        match m.tool("text_edit", json!({ "doc": doc, "page": page, "paragraph": p.index, "text": text }))? {
            Err(e) if e.contains(HIDDEN) => {
                pr.hidden_refused += 1;
                continue;
            }
            Err(e) => rec.error = Some(e),
            Ok(_) => {
                rec.reads_new = m
                    .tool("text_paragraphs", at.clone())?
                    .ok()
                    .map(|v| items(&v, "paragraphs", "paragraph").iter().any(|q| normalized(&q.text) == normalized(text)));
                let kept = if p.scanned { scan_fonts_kept } else { fonts_kept };
                let after = m.tool("text_lines", at.clone())?.ok().map(|v| items(&v, "lines", "line"));
                rec.fonts_kept = after.as_ref().map(|a| kept(&lines, a, p.rect));
                let split = after.as_ref().map(|a| edited_lines(&lines, a, p.rect));
                rec.edited_lines = split.as_ref().map(|s| (s.before.len(), s.after.len()));
                match m.render(doc, page, o.dpi)? {
                    Ok(img) => {
                        let area = pixel_box(p.rect, PAD_PT, o.dpi, &base);
                        let c = changed(&base, &img, Some(area), true);
                        let overhang = overhang(&base, &img, area, p.size * OVERHANG_EM * o.dpi / 72.0);
                        rec.outside_changed_px = Some(c.0.saturating_sub(overhang));
                        rec.outside_diff = Some(share((c.0.saturating_sub(overhang), c.1)));
                        rec.overhang_px = Some(overhang);
                        let page_px = changed(&base, &img, None, false).0;
                        rec.page_changed_px = Some(page_px);
                        (rec.no_change, rec.invisible) = change_kind(page_px, after.as_deref().is_some_and(|a| text_changed(&lines, a)));
                        if let Some(s) = &split {
                            // The edited lines' boxes, before and after; the paragraph's box when no
                            // line's text changed (the edit didn't take).
                            let mut boxes: Vec<[usize; 4]> = s.before.iter().chain(&s.after).map(|r| pixel_box(*r, PAD_PT, o.dpi, &base)).collect();
                            if boxes.is_empty() {
                                boxes.push(area);
                            }
                            rec.outside_lines_changed_px = Some(changed_outside(&base, &img, &boxes, p.size * OVERHANG_EM * o.dpi / 72.0));
                        }
                    }
                    Err(e) => rec.error = Some(format!("page_render: {e}")),
                }
                let mut saved_once = false;
                if let (Some(s), Some(source)) = (&split, &source_ops) {
                    saved_once = true;
                    if let Some(saved) = save_copy(m, doc)? {
                        if let Some(edited) = show_ops(&saved, page) {
                            let (n, re) =
                                reemitted(&s.unedited, (&lines, after.as_deref().unwrap_or_default()), (source, &edited), (&s.before, &s.after));
                            rec.unedited_lines = Some(n);
                            rec.unedited_lines_reemitted = Some(re);
                        }
                        let _ = std::fs::remove_file(&saved);
                    }
                }
                if !undo(m, doc, pr)? {
                    pr.retype.push(rec);
                    return Ok(());
                }
                if saved_once && let Ok(again) = m.render(doc, page, o.dpi)? {
                    if changed(&base, &again, None, false).0 > 0 {
                        pr.save_changed_look += 1;
                    }
                    base = again;
                }
            }
        }
        pr.retype.push(rec);
    }
    Ok(())
}

/// The document as it now is, saved by the CLI to a temporary file of its own (rewritten, else
/// saved incrementally: rewriting a signed document would break its signatures, and the tool
/// refuses to). `None` when it can't be saved.
fn save_copy(m: &mut Mcp, doc: u64) -> Result<Option<PathBuf>, Fatal> {
    // Unique across the worker threads (each has its own request ids).
    static SAVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let saved = std::env::temp_dir().join(format!("pdfcraft-fidelity-{}-{n}.pdf", std::process::id()));
    for full in [true, false] {
        if m.tool("doc_save", json!({ "doc": doc, "path": saved.to_string_lossy(), "full": full }))?.is_ok() {
            return Ok(Some(saved));
        }
    }
    Ok(None)
}

fn push(pr: &mut PageReport, kind: &str, rec: Identity) {
    if kind == "line" { pr.line_identity.push(rec) } else { pr.identity.push(rec) }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "…" }
}

/// A word of `text` replaced by one made of its own characters: an alphabetic word of three or
/// more letters reversed (the first from the middle of the paragraph on, so that a paragraph's
/// later lines are edited too, not only its first), else two neighbouring words swapped.
/// `(from, to, new text)`.
fn retype_word(text: &str) -> Option<(String, String, String)> {
    let words: Vec<&str> = text.split(' ').collect();
    let middle = words.len() / 2;
    let pick = words
        .iter()
        .enumerate()
        .skip(middle)
        .chain(words.iter().enumerate().take(middle))
        .find(|(_, w)| w.chars().count() >= 3 && w.chars().all(char::is_alphabetic) && w.chars().rev().collect::<String>() != **w);
    if let Some((i, w)) = pick {
        let rev: String = w.chars().rev().collect();
        let mut v: Vec<String> = words.iter().map(|s| s.to_string()).collect();
        v[i] = rev.clone();
        return Some((w.to_string(), rev, v.join(" ")));
    }
    let i = (0..words.len().saturating_sub(1)).find(|&i| !words[i].is_empty() && !words[i + 1].is_empty() && words[i] != words[i + 1])?;
    let mut v: Vec<&str> = words.clone();
    v.swap(i, i + 1);
    Some((format!("{} {}", words[i], words[i + 1]), format!("{} {}", words[i + 1], words[i]), v.join(" ")))
}

fn word_counts(s: &str) -> BTreeMap<String, usize> {
    let mut m = BTreeMap::new();
    for w in s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        *m.entry(w.to_lowercase()).or_insert(0) += 1;
    }
    m
}

fn coverage(m: &mut Mcp, doc: u64, page: u64, lines: &[Item]) -> Result<Option<Coverage>, Fatal> {
    let Ok(v) = m.tool("text_extract", json!({ "doc": doc, "pages": [page] }))? else { return Ok(None) };
    let extracted = word_counts(v["pages"][0]["text"].as_str().unwrap_or(""));
    let editable = word_counts(&lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n"));
    let mut c = Coverage { extracted: extracted.values().sum(), ..Default::default() };
    let missing: BTreeMap<&String, usize> =
        extracted.iter().filter_map(|(w, n)| n.checked_sub(*editable.get(w).unwrap_or(&0)).filter(|k| *k > 0).map(|k| (w, k))).collect();
    c.missing = missing.values().sum();
    c.editable = c.extracted - c.missing;
    if c.missing > 0
        && let Ok(imgs) = m.tool("page_images", json!({ "doc": doc, "page": page }))?
    {
        let mut in_forms: BTreeMap<String, usize> = BTreeMap::new();
        for f in imgs["images"].as_array().into_iter().flatten().filter(|x| x["kind"] == "form").take(MAX_FORMS) {
            if let Ok(t) = m.tool("text_extract", json!({ "doc": doc, "pages": [page], "rect": f["rect"] }))? {
                for (w, n) in word_counts(t["pages"][0]["text"].as_str().unwrap_or("")) {
                    let e = in_forms.entry(w).or_insert(0);
                    *e = (*e).max(n);
                }
            }
        }
        c.form_xobject = missing.iter().map(|(w, n)| (*n).min(*in_forms.get(*w).unwrap_or(&0))).sum();
    }
    Ok(Some(c))
}

// ---- guessing causes from the content stream -----------------------------------------------------

/// What the text objects drawing in one font do (any of them).
#[derive(Default, Clone, Copy)]
struct FontUse {
    kerning: bool,
    char_spacing: bool,
    word_spacing: bool,
    scale: bool,
    rise: bool,
    render: bool,
    clip: bool,
    colour: bool,
    multi_font: bool,
    rotated: bool,
    type3: bool,
    no_unicode: bool,
}

impl FontUse {
    fn merge(&mut self, o: FontUse) {
        self.kerning |= o.kerning;
        self.char_spacing |= o.char_spacing;
        self.word_spacing |= o.word_spacing;
        self.scale |= o.scale;
        self.rise |= o.rise;
        self.render |= o.render;
        self.clip |= o.clip;
        self.colour |= o.colour;
        self.multi_font |= o.multi_font;
        self.rotated |= o.rotated;
    }
}

#[derive(Default)]
struct PageUse {
    fonts: HashMap<String, FontUse>,
    streams: usize,
    rotated: bool,
}

fn tag_causes(path: &Path, rep: &mut FileReport) {
    let wanted: Vec<u64> = rep
        .pages
        .iter()
        .filter(|p| p.identity.iter().chain(&p.line_identity).any(|r| r.error.is_some() || r.box_diff.is_some_and(|d| d > 0.0)))
        .map(|p| p.page)
        .collect();
    if wanted.is_empty() {
        return;
    }
    // lopdf runs in a thread of its own: a panic or a hang on a hostile file costs only the tags.
    let (tx, rx) = channel();
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(|| page_uses(&path, &wanted));
        let _ = tx.send(r.unwrap_or_default());
    });
    let uses = rx.recv_timeout(Duration::from_secs(20)).unwrap_or_default();
    for p in &mut rep.pages {
        let u = uses.get(&p.page);
        for r in p.identity.iter_mut().chain(p.line_identity.iter_mut()) {
            if r.error.is_some() || r.box_diff.is_some_and(|d| d > 0.0) {
                r.cause = Some(cause(r, u).to_string());
            }
        }
    }
}

fn cause(r: &Identity, page: Option<&PageUse>) -> &'static str {
    if r.fonts_kept == Some(false) {
        return "font-substituted";
    }
    let Some(page) = page else { return "other" };
    let f = page.fonts.get(&r.font).copied().unwrap_or_default();
    let checks: [(bool, &'static str); 13] = [
        (f.type3, "type3"),
        (f.render, "render-mode"),
        (f.clip, "clipping"),
        (f.rotated || page.rotated, "rotated"),
        (f.scale, "scale-Tz"),
        (f.rise, "rise-Ts"),
        (f.multi_font, "multi-font-line"),
        (f.colour, "colour"),
        (f.char_spacing || f.word_spacing, "spacing-Tc/Tw"),
        (f.kerning, "kerning-TJ"),
        (f.no_unicode, "encoding/no-ToUnicode"),
        (page.streams > 1, "multi-stream"),
        (true, "other"),
    ];
    checks.iter().find(|(hit, _)| *hit).map_or("other", |(_, tag)| tag)
}

fn page_uses(path: &Path, pages: &[u64]) -> HashMap<u64, PageUse> {
    let mut out = HashMap::new();
    let Ok(bytes) = std::fs::read(path) else { return out };
    let Ok(doc) = lopdf::Document::load_mem(&bytes) else { return out };
    let ids = doc.get_pages();
    for &p in pages {
        let Some(id) = u32::try_from(p).ok().and_then(|p| ids.get(&p)).copied() else { continue };
        let mut pu = PageUse::default();
        if let Ok(page) = doc.get_dictionary(id) {
            pu.streams = match page.get(b"Contents").map(|c| doc.dereference(c)) {
                Ok(Ok((_, lopdf::Object::Array(a)))) => a.len(),
                Ok(Ok(_)) => 1,
                _ => 0,
            };
            pu.rotated = page.get(b"Rotate").ok().and_then(|r| r.as_i64().ok()).is_some_and(|r| r % 360 != 0);
        }
        // Resource name → base font, and what the font itself lacks.
        let mut names: HashMap<Vec<u8>, String> = HashMap::new();
        if let Ok(fonts) = doc.get_page_fonts(id) {
            for (name, font) in fonts {
                let base = font
                    .get(b"BaseFont")
                    .ok()
                    .and_then(|b| b.as_name().ok())
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .or_else(|| {
                        let d = font.get(b"FontDescriptor").ok().and_then(|d| doc.dereference(d).ok()).and_then(|(_, d)| d.as_dict().ok())?;
                        d.get(b"FontName").ok().and_then(|n| n.as_name().ok()).map(|n| String::from_utf8_lossy(n).into_owned())
                    })
                    .unwrap_or_default();
                let subtype = font.get(b"Subtype").ok().and_then(|s| s.as_name().ok()).unwrap_or(b"");
                let e = pu.fonts.entry(base.clone()).or_default();
                e.type3 |= subtype == b"Type3";
                // Without ToUnicode, text is read through the encoding: only Differences (glyph names)
                // make that a guess.
                let differences = font
                    .get(b"Encoding")
                    .ok()
                    .and_then(|e| doc.dereference(e).ok())
                    .and_then(|(_, e)| e.as_dict().ok())
                    .is_some_and(|e| e.has(b"Differences"));
                e.no_unicode |= !font.has(b"ToUnicode") && !is_standard14(&base) && (differences || subtype == b"Type3");
                names.insert(name, base);
            }
        }
        if let Ok(content) = lopdf::content::Content::decode(&doc.get_page_content(id)) {
            scan_ops(&content.operations, &names, &mut pu.fonts);
        }
        out.insert(p, pu);
    }
    out
}

fn is_standard14(base: &str) -> bool {
    let b = base.split('+').next_back().unwrap_or(base);
    ["Helvetica", "Times", "Courier", "Symbol", "ZapfDingbats", "Arial"].iter().any(|s| b.starts_with(s))
}

#[derive(Clone, Default)]
struct TextState {
    font: Vec<u8>,
    char_spacing: f64,
    word_spacing: f64,
    scale: f64,
    rise: f64,
    render: i64,
    rotated: bool,
}

fn scan_ops(ops: &[lopdf::content::Operation], names: &HashMap<Vec<u8>, String>, fonts: &mut HashMap<String, FontUse>) {
    let num =
        |o: Option<&lopdf::Object>| o.and_then(|o| o.as_float().ok().map(f64::from).or_else(|| o.as_i64().ok().map(|i| i as f64))).unwrap_or(0.0);
    let mut st = TextState { scale: 100.0, ..Default::default() };
    let mut stack: Vec<TextState> = Vec::new();
    let mut flags = FontUse::default();
    let mut shown: Vec<Vec<u8>> = Vec::new();
    for op in ops {
        let a = &op.operands;
        match op.operator.as_str() {
            "q" if stack.len() < 256 => stack.push(st.clone()),
            "Q" => {
                if let Some(s) = stack.pop() {
                    st = s;
                }
            }
            "cm" => st.rotated |= num(a.get(1)).abs() > 1e-3 || num(a.get(2)).abs() > 1e-3,
            "BT" => {
                flags = FontUse::default();
                shown.clear();
            }
            "ET" => {
                for f in &shown {
                    if let Some(base) = names.get(f) {
                        fonts.entry(base.clone()).or_default().merge(flags);
                    }
                }
                shown.clear();
            }
            "Tf" => {
                if let Some(n) = a.first().and_then(|n| n.as_name().ok()) {
                    st.font = n.to_vec();
                }
            }
            "Tc" => st.char_spacing = num(a.first()),
            "Tw" => st.word_spacing = num(a.first()),
            "Tz" => st.scale = num(a.first()),
            "Ts" => st.rise = num(a.first()),
            "Tr" => st.render = num(a.first()) as i64,
            "Tm" => flags.rotated |= num(a.get(1)).abs() > 1e-3 || num(a.get(2)).abs() > 1e-3,
            "g" | "rg" | "k" | "sc" | "scn" | "cs" if !shown.is_empty() => flags.colour = true,
            "Tj" | "TJ" | "'" | "\"" => {
                if op.operator == "\"" {
                    st.word_spacing = num(a.first());
                    st.char_spacing = num(a.get(1));
                }
                flags.char_spacing |= st.char_spacing.abs() > 1e-6;
                flags.word_spacing |= st.word_spacing.abs() > 1e-6;
                flags.scale |= (st.scale - 100.0).abs() > 0.01;
                flags.rise |= st.rise.abs() > 1e-6;
                flags.render |= (1..=3).contains(&st.render);
                flags.clip |= st.render >= 4;
                flags.rotated |= st.rotated;
                if op.operator == "TJ" {
                    flags.kerning |= a.first().and_then(|x| x.as_array().ok()).is_some_and(|arr| arr.iter().any(|x| num(Some(x)).abs() >= 0.5));
                }
                if shown.last().is_some_and(|f| *f != st.font) {
                    flags.multi_font = true;
                }
                if !shown.contains(&st.font) {
                    shown.push(st.font.clone());
                }
            }
            _ => {}
        }
    }
}

// ---- per edited line -----------------------------------------------------------------------------

/// The lines an edit changed, by text: the boxes of the lines whose text is gone (before) and of
/// those whose text is new (after), and the lines whose text stayed, as `(before, after)` indexes
/// into the two listings (paired by text, nearest box first). The paragraph's (box `para`) lines
/// that moved are its reflow and count as edited too.
struct EditedLines {
    before: Vec<[f64; 4]>,
    after: Vec<[f64; 4]>,
    unedited: Vec<(usize, usize)>,
}

fn edited_lines(before: &[Item], after: &[Item], para: [f64; 4]) -> EditedLines {
    let mut taken = vec![false; after.len()];
    let mut out = EditedLines { before: Vec::new(), after: Vec::new(), unedited: Vec::new() };
    let centre = |r: [f64; 4]| ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
    // Lines that stayed where they were pair first (a page may repeat a line's text: the edited
    // copy must not take another copy's partner), then the others by the nearest box.
    let mut paired: Vec<Option<usize>> = vec![None; before.len()];
    for (i, b) in before.iter().enumerate() {
        let text = normalized(&b.text);
        let same = after
            .iter()
            .enumerate()
            .find(|(j, a)| !taken[*j] && normalized(&a.text) == text && a.rect.iter().zip(&b.rect).all(|(x, y)| (x - y).abs() < 1.0));
        if let Some((j, _)) = same {
            taken[j] = true;
            paired[i] = Some(j);
        }
    }
    for (i, b) in before.iter().enumerate() {
        if let Some(j) = paired.get(i).copied().flatten() {
            out.unedited.push((i, j));
            continue;
        }
        let text = normalized(&b.text);
        let (bx, by) = centre(b.rect);
        let best = after
            .iter()
            .enumerate()
            .filter(|(j, a)| !taken[*j] && normalized(&a.text) == text)
            .min_by(|(_, x), (_, y)| {
                let d = |r: [f64; 4]| {
                    let (cx, cy) = centre(r);
                    (cx - bx).hypot(cy - by)
                };
                d(x.rect).total_cmp(&d(y.rect))
            })
            .map(|(j, _)| j);
        match best {
            Some(j) => {
                taken[j] = true;
                out.unedited.push((i, j));
            }
            None => out.before.push(b.rect),
        }
    }
    out.after = after.iter().zip(&taken).filter(|(_, t)| !**t).map(|(a, _)| a.rect).collect();
    // The paragraph's reflow: its rows that moved (within the box, or the rows it grew by below),
    // also when no row's text is new (two words swapped between rows exchange their texts).
    {
        let height = before.iter().filter(|b| overlaps(b.rect, para, 0.5)).map(|b| b.rect[3] - b.rect[1]).fold(0.0, f64::max);
        let grown = [para[0], para[1], para[2], para[3] + height * 2.0];
        let moved = |(i, j): &(usize, usize)| match (before.get(*i), after.get(*j)) {
            (Some(b), Some(a)) => {
                let d = b.rect.iter().zip(&a.rect).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max);
                d > 1.0 && overlaps(b.rect, para, 0.5) && overlaps(a.rect, grown, 0.5)
            }
            _ => false,
        };
        let (reflowed, kept): (Vec<_>, Vec<_>) = out.unedited.iter().partition(|p| moved(p));
        for (i, j) in reflowed {
            if let (Some(b), Some(a)) = (before.get(i), after.get(j)) {
                out.before.push(b.rect);
                out.after.push(a.rect);
            }
        }
        out.unedited = kept;
    }
    out
}

/// Changed pixels outside every box of `boxes`, less the ink of the boxes' own changed glyphs
/// that sticks out of them (connected to a change inside one, at most `reach` pixels past it).
fn changed_outside(a: &Image, b: &Image, boxes: &[[usize; 4]], reach: f64) -> u64 {
    if a.w != b.w || a.h != b.h {
        return 1;
    }
    let reach = if reach.is_finite() && reach > 0.0 { reach.ceil() as usize } else { 0 };
    let differs = |x: usize, y: usize| {
        let i = (y * a.w + x) * 4;
        a.rgba[i..i + 4].iter().zip(&b.rgba[i..i + 4]).any(|(u, v)| u.abs_diff(*v) > DIFF_THRESHOLD)
    };
    let inside = |x: usize, y: usize| boxes.iter().any(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3]);
    let near = |x: usize, y: usize| boxes.iter().any(|r| x + reach >= r[0] && x < r[2] + reach && y + reach >= r[1] && y < r[3] + reach);
    let mut seen = vec![false; a.w * a.h];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for r in boxes {
        for y in r[1]..r[3].min(a.h) {
            for x in r[0]..r[2].min(a.w) {
                if !seen[y * a.w + x] && differs(x, y) {
                    seen[y * a.w + x] = true;
                    stack.push((x, y));
                }
            }
        }
    }
    // Overhanging ink: changed pixels outside the boxes, near one, reached from a change inside.
    let mut overhang = vec![false; a.w * a.h];
    while let Some((x, y)) = stack.pop() {
        for (dx, dy) in [(-1i64, -1i64), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
            let (nx, ny) = (x as i64 + dx, y as i64 + dy);
            if nx < 0 || ny < 0 || nx >= a.w as i64 || ny >= a.h as i64 {
                continue;
            }
            let (nx, ny) = (nx as usize, ny as usize);
            let k = ny * a.w + nx;
            if seen[k] || !near(nx, ny) || !differs(nx, ny) {
                continue;
            }
            seen[k] = true;
            overhang[k] = !inside(nx, ny);
            stack.push((nx, ny));
        }
    }
    let mut n = 0u64;
    for y in 0..a.h {
        for x in 0..a.w {
            if !inside(x, y) && !overhang[y * a.w + x] && differs(x, y) {
                n += 1;
            }
        }
    }
    n
}

/// A text-showing operator as a page draws it: where it starts (top-left-origin points, like the
/// tools' boxes) and everything that decides its look (font resource and size, `Tc`, `Tw`, `Tz`,
/// rise, render mode, fill colour, text and current matrices, position, operands).
#[derive(Clone, Debug)]
struct ShowOp {
    x: f64,
    y: f64,
    /// The baseline's direction (degrees, counterclockwise, as `text_lines` gives a line's).
    angle: f64,
    key: String,
}

/// The text-showing operators of `page` (1-based) of the PDF at `path`, read with lopdf in a
/// thread of its own (a panic or a hang on a hostile file costs only this metric), placed as the
/// page is shown (turned by its /Rotate). `None` for a page lopdf can't read.
fn show_ops(path: &Path, page: u64) -> Option<Vec<ShowOp>> {
    let (tx, rx) = channel();
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(|| page_show_ops(&path, page)).ok().flatten();
        let _ = tx.send(r);
    });
    rx.recv_timeout(Duration::from_secs(30)).ok().flatten()
}

/// A page attribute, inherited through the page tree.
fn inherited<'a>(doc: &'a lopdf::Document, page: &'a lopdf::Dictionary, key: &[u8]) -> Option<&'a lopdf::Object> {
    let mut d = page;
    for _ in 0..32 {
        if let Ok(v) = d.get(key) {
            return Some(v);
        }
        let parent = d.get(b"Parent").ok()?.as_reference().ok()?;
        d = doc.get_dictionary(parent).ok()?;
    }
    None
}

fn lo_num(o: Option<&lopdf::Object>) -> f64 {
    o.and_then(|o| o.as_float().ok().map(f64::from).or_else(|| o.as_i64().ok().map(|i| i as f64))).unwrap_or(0.0)
}

/// Glyph widths (thousandths of an em) by code, and whether codes are two bytes (Type 0).
struct LoFont {
    two_byte: bool,
    widths: HashMap<u32, f64>,
    default: f64,
}

fn lo_font(doc: &lopdf::Document, font: &lopdf::Dictionary) -> LoFont {
    let deref = |o: &lopdf::Object| doc.dereference(o).ok().map(|(_, o)| o.clone());
    let mut f = LoFont { two_byte: false, widths: HashMap::new(), default: 500.0 };
    if font.get(b"Subtype").ok().and_then(|s| s.as_name().ok()) == Some(b"Type0".as_slice()) {
        f.two_byte = true;
        f.default = 1000.0;
        let Some(desc) = font
            .get(b"DescendantFonts")
            .ok()
            .and_then(deref)
            .and_then(|a| a.as_array().ok().and_then(|a| a.first().cloned()))
            .and_then(|d| deref(&d))
        else {
            return f;
        };
        let Ok(desc) = desc.as_dict() else { return f };
        if let Ok(dw) = desc.get(b"DW") {
            f.default = lo_num(Some(dw));
        }
        let w = desc.get(b"W").ok().and_then(deref).and_then(|w| w.as_array().ok().cloned()).unwrap_or_default();
        let mut i = 0;
        while i < w.len() && f.widths.len() < 65_536 {
            let first = lo_num(w.get(i)) as u32;
            match w.get(i + 1).and_then(deref) {
                Some(lopdf::Object::Array(list)) => {
                    for (k, v) in list.iter().enumerate().take(65_536) {
                        f.widths.insert(first.saturating_add(k as u32), lo_num(Some(v)));
                    }
                    i += 2;
                }
                _ => {
                    let last = lo_num(w.get(i + 1)) as u32;
                    let v = lo_num(w.get(i + 2));
                    for c in first..=last.min(first.saturating_add(65_535)) {
                        f.widths.insert(c, v);
                    }
                    i += 3;
                }
            }
        }
    } else {
        let first = lo_num(font.get(b"FirstChar").ok()) as u32;
        let widths = font.get(b"Widths").ok().and_then(deref).and_then(|w| w.as_array().ok().cloned()).unwrap_or_default();
        for (k, v) in widths.iter().enumerate().take(256) {
            f.widths.insert(first.saturating_add(k as u32), lo_num(Some(v)));
        }
    }
    f
}

fn page_show_ops(path: &Path, page: u64) -> Option<Vec<ShowOp>> {
    let bytes = std::fs::read(path).ok()?;
    let doc = lopdf::Document::load_mem(&bytes).ok()?;
    let id = *doc.get_pages().get(&u32::try_from(page).ok()?)?;
    let dict = doc.get_dictionary(id).ok()?;
    // The tools give boxes on the page as it is shown, turned by its /Rotate (clockwise).
    let rotate = inherited(&doc, dict, b"Rotate").map_or(0, |r| (lo_num(Some(r)) as i64).rem_euclid(360));
    if rotate % 90 != 0 {
        return None;
    }
    let boxed = |key: &[u8]| -> Option<[f64; 4]> {
        let a = doc.dereference(inherited(&doc, dict, key)?).ok()?.1.as_array().ok()?.clone();
        let v: Vec<f64> = a.iter().map(|x| lo_num(Some(x))).collect();
        (v.len() == 4).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
    };
    let crop = boxed(b"CropBox").or_else(|| boxed(b"MediaBox"))?;
    let fonts: HashMap<Vec<u8>, LoFont> = doc.get_page_fonts(id).ok()?.into_iter().map(|(n, f)| (n, lo_font(&doc, f))).collect();
    let content = lopdf::content::Content::decode(&without_inline_images(&doc.get_page_content(id))).ok()?;
    type M = [f64; 6];
    let mul = |a: M, b: M| -> M {
        [
            a[0] * b[0] + a[1] * b[2],
            a[0] * b[1] + a[1] * b[3],
            a[2] * b[0] + a[3] * b[2],
            a[2] * b[1] + a[3] * b[3],
            a[4] * b[0] + a[5] * b[2] + b[4],
            a[4] * b[1] + a[5] * b[3] + b[5],
        ]
    };
    const ID: M = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    #[derive(Clone)]
    struct St {
        ctm: [f64; 6],
        fill: String,
        font: Vec<u8>,
        size: f64,
        tc: f64,
        tw: f64,
        tz: f64,
        tl: f64,
        ts: f64,
        tr: i64,
    }
    let mut st = St { ctm: ID, fill: String::new(), font: Vec::new(), size: 0.0, tc: 0.0, tw: 0.0, tz: 100.0, tl: 0.0, ts: 0.0, tr: 0 };
    let mut stack: Vec<St> = Vec::new();
    let (mut tm, mut tlm) = (ID, ID);
    let mut out = Vec::new();
    let r3 = |v: f64| format!("{:.3}", v);
    for op in &content.operations {
        let a = &op.operands;
        match op.operator.as_str() {
            "q" if stack.len() < 256 => stack.push(st.clone()),
            "Q" => {
                if let Some(s) = stack.pop() {
                    st = s;
                }
            }
            "cm" => {
                let m = [lo_num(a.first()), lo_num(a.get(1)), lo_num(a.get(2)), lo_num(a.get(3)), lo_num(a.get(4)), lo_num(a.get(5))];
                st.ctm = mul(m, st.ctm);
            }
            "g" | "rg" | "k" | "cs" | "sc" | "scn" => {
                let v: Vec<String> =
                    a.iter().map(|o| o.as_name().map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_else(|_| r3(lo_num(Some(o))))).collect();
                let this = format!("{} {}", v.join(" "), op.operator);
                st.fill = if matches!(op.operator.as_str(), "sc" | "scn") { format!("{} {this}", st.fill) } else { this };
            }
            "BT" => {
                tm = ID;
                tlm = ID;
            }
            "Tf" => {
                if let Some(n) = a.first().and_then(|n| n.as_name().ok()) {
                    st.font = n.to_vec();
                }
                st.size = lo_num(a.get(1));
            }
            "Tc" => st.tc = lo_num(a.first()),
            "Tw" => st.tw = lo_num(a.first()),
            "Tz" => st.tz = lo_num(a.first()),
            "TL" => st.tl = lo_num(a.first()),
            "Ts" => st.ts = lo_num(a.first()),
            "Tr" => st.tr = lo_num(a.first()) as i64,
            "Td" | "TD" => {
                let (x, y) = (lo_num(a.first()), lo_num(a.get(1)));
                if op.operator == "TD" {
                    st.tl = -y;
                }
                tlm = mul([1.0, 0.0, 0.0, 1.0, x, y], tlm);
                tm = tlm;
            }
            "Tm" => {
                tlm = [lo_num(a.first()), lo_num(a.get(1)), lo_num(a.get(2)), lo_num(a.get(3)), lo_num(a.get(4)), lo_num(a.get(5))];
                tm = tlm;
            }
            "T*" => {
                tlm = mul([1.0, 0.0, 0.0, 1.0, 0.0, -st.tl], tlm);
                tm = tlm;
            }
            "Tj" | "TJ" | "'" | "\"" => {
                if matches!(op.operator.as_str(), "'" | "\"") {
                    if op.operator == "\"" {
                        st.tw = lo_num(a.first());
                        st.tc = lo_num(a.get(1));
                    }
                    tlm = mul([1.0, 0.0, 0.0, 1.0, 0.0, -st.tl], tlm);
                    tm = tlm;
                }
                let pieces: Vec<lopdf::Object> = match op.operator.as_str() {
                    "TJ" => a.first().and_then(|x| x.as_array().ok()).cloned().unwrap_or_default(),
                    _ => a.last().cloned().into_iter().collect(),
                };
                // The operator is placed where its first glyph is drawn: after the adjustments
                // it starts with (a `TJ` may open with a long move to the next column).
                let lead: f64 = pieces
                    .iter()
                    .take_while(|p| !matches!(p, lopdf::Object::String(bytes, _) if !bytes.is_empty()))
                    .filter(|p| !matches!(p, lopdf::Object::String(..)))
                    .map(|n| -lo_num(Some(n)) / 1000.0 * st.size * st.tz / 100.0)
                    .sum();
                let trm = mul(mul([1.0, 0.0, 0.0, 1.0, lead, st.ts], tm), st.ctm);
                let (x, y) = shown_at(rotate, crop, trm[4] - crop[0], crop[3] - trm[5]);
                let font = fonts.get(&st.font);
                let mut shown = String::new();
                let mut advance = 0.0;
                for p in &pieces {
                    match p {
                        lopdf::Object::String(bytes, _) => {
                            for b in bytes {
                                shown.push_str(&format!("{b:02x}"));
                            }
                            let two = font.is_some_and(|f| f.two_byte);
                            let codes: Vec<(u32, bool)> = if two {
                                bytes.chunks(2).map(|c| (c.iter().fold(0u32, |v, b| v << 8 | u32::from(*b)), false)).collect()
                            } else {
                                bytes.iter().map(|b| (u32::from(*b), *b == 32)).collect()
                            };
                            for (code, space) in codes {
                                let w = font.and_then(|f| f.widths.get(&code).copied().or(Some(f.default))).unwrap_or(500.0);
                                advance += (w / 1000.0 * st.size + st.tc + if space { st.tw } else { 0.0 }) * st.tz / 100.0;
                            }
                        }
                        other => {
                            let n = lo_num(Some(other));
                            shown.push_str(&format!(" {n:.1} "));
                            advance -= n / 1000.0 * st.size * st.tz / 100.0;
                        }
                    }
                }
                let key = format!(
                    "{}|{}|{}|{}|{}|{}|{}|{}|tm {} {} {} {}|ctm {} {} {} {}|at {:.1} {:.1}|{}",
                    String::from_utf8_lossy(&st.font),
                    r3(st.size),
                    r3(st.tc),
                    r3(st.tw),
                    r3(st.tz),
                    r3(st.ts),
                    st.tr,
                    st.fill,
                    r3(tm[0]),
                    r3(tm[1]),
                    r3(tm[2]),
                    r3(tm[3]),
                    r3(st.ctm[0]),
                    r3(st.ctm[1]),
                    r3(st.ctm[2]),
                    r3(st.ctm[3]),
                    x,
                    y,
                    shown
                );
                let m = mul(tm, st.ctm);
                let angle = m[1].atan2(m[0]).to_degrees() - rotate as f64;
                // An operator that shows no glyph (a `TJ` of adjustments only) draws nothing: it
                // only moves the text position, which the operators after it are placed by.
                let glyphs = pieces.iter().any(|p| matches!(p, lopdf::Object::String(bytes, _) if !bytes.is_empty()));
                if glyphs {
                    out.push(ShowOp { x, y, angle: if angle.is_finite() { angle } else { 0.0 }, key });
                }
                tm = mul([1.0, 0.0, 0.0, 1.0, advance, 0.0], tm);
            }
            _ => {}
        }
    }
    Some(out)
}

/// Content `data` with its inline images (`BI` … `ID` data `EI`) left out: they show no text, and
/// lopdf can't read every one of them.
fn without_inline_images(data: &[u8]) -> Vec<u8> {
    let delim = |b: Option<&u8>| b.is_none_or(|b| b.is_ascii_whitespace() || b"()<>[]{}/%".contains(b));
    let token_at =
        |i: usize, t: &[u8]| data.get(i..i + t.len()) == Some(t) && delim(i.checked_sub(1).and_then(|j| data.get(j))) && delim(data.get(i + t.len()));
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if token_at(i, b"BI")
            && let Some(id) = (i + 2..data.len()).find(|&j| token_at(j, b"ID"))
            && let Some(ei) = (id + 3..data.len()).find(|&j| token_at(j, b"EI"))
        {
            i = ei + 2;
            continue;
        }
        if let Some(b) = data.get(i) {
            out.push(*b);
        }
        i += 1;
    }
    out
}

/// Where point `(x, y)` of a page's crop box (top-left origin, unturned) is shown when the page is
/// turned clockwise by `rotate` degrees (a multiple of 90), as the tools' boxes give it.
fn shown_at(rotate: i64, crop: [f64; 4], x: f64, y: f64) -> (f64, f64) {
    let (w, h) = (crop[2] - crop[0], crop[3] - crop[1]);
    match rotate {
        90 => (h - y, x),
        180 => (w - x, h - y),
        270 => (y, w - x),
        _ => (x, y),
    }
}

/// The operators drawn at line `rect` (top-left-origin points): those starting inside it (its
/// baseline lies between its descent and ascent), sorted.
fn ops_at(ops: &[ShowOp], rect: [f64; 4], size: f64, angle: f64) -> Vec<String> {
    let pad = (size * 0.25).max(1.0);
    // An operator that starts where a level line ends draws the line after it (a link, the next
    // cell), and one along another direction draws a line crossing this one's box.
    let right = if angle.abs() < 1.0 { rect[2] - 0.5 } else { rect[2] + pad };
    let along = |a: f64| {
        let d = (a - angle).rem_euclid(360.0);
        d.min(360.0 - d) <= 10.0
    };
    let mut v: Vec<String> = ops
        .iter()
        .filter(|o| o.x >= rect[0] - pad && o.x <= right && o.y >= rect[1] - 1.0 && o.y <= rect[3] + 1.0 && along(o.angle))
        .map(|o| o.key.clone())
        .collect();
    v.sort();
    v
}

/// Of the lines whose text the edit didn't change (`unedited`, pairs of indexes into `before` and
/// `after`), how many there are and how many of them are drawn by other operators than before.
/// An operator that starts inside an edited line's box draws that line, even inside another line's
/// box (turned lines' boxes cover their neighbours'): `edited_before` and `edited_after` are the
/// edited lines' boxes in the two listings.
fn reemitted(
    unedited: &[(usize, usize)],
    (before, after): (&[Item], &[Item]),
    (source, edited): (&[ShowOp], &[ShowOp]),
    (edited_before, edited_after): (&[[f64; 4]], &[[f64; 4]]),
) -> (usize, usize) {
    let inside =
        |o: &ShowOp, boxes: &[[f64; 4]]| boxes.iter().any(|r| o.x >= r[0] - 0.5 && o.x <= r[2] + 0.5 && o.y >= r[1] - 0.5 && o.y <= r[3] + 0.5);
    if std::env::var_os("FIDELITY_DEBUG").is_some() {
        eprintln!("edited boxes before {edited_before:?} after {edited_after:?}");
    }
    // Both listings leave out what starts in an edited line's box before or after: lines of a
    // scan's text overlap, and an edited one that moved must not leave a neighbour's words counted
    // on one side only.
    let edited_boxes: Vec<[f64; 4]> = edited_before.iter().chain(edited_after).copied().collect();
    let source: Vec<ShowOp> = source.iter().filter(|o| !inside(o, &edited_boxes)).cloned().collect();
    let edited: Vec<ShowOp> = edited.iter().filter(|o| !inside(o, &edited_boxes)).cloned().collect();
    let mut n = 0;
    let mut changed = 0;
    for (b, a) in unedited {
        let (Some(b), Some(a)) = (before.get(*b), after.get(*a)) else { continue };
        n += 1;
        let (was, now) = (ops_at(&source, b.rect, b.size, b.angle), ops_at(&edited, a.rect, a.size, a.angle));
        if was != now {
            changed += 1;
            // `FIDELITY_DEBUG=1` says which line was written again, and how.
            if std::env::var_os("FIDELITY_DEBUG").is_some() {
                eprintln!("re-emitted {:?} at {:?}:\n  before {was:?}\n  after  {now:?}", b.text, b.rect);
            }
        }
    }
    (n, changed)
}

// ---- summary -------------------------------------------------------------------------------------

fn stats(diffs: &mut [f64]) -> Value {
    if diffs.is_empty() {
        return json!({ "n": 0 });
    }
    diffs.sort_by(f64::total_cmp);
    let n = diffs.len();
    let q = |p: f64| diffs[((n as f64 - 1.0) * p).round() as usize];
    json!({
        "n": n,
        "median": q(0.5),
        "mean": diffs.iter().sum::<f64>() / n as f64,
        "p90": q(0.9),
        "max": diffs[n - 1],
        "share_zero": diffs.iter().filter(|d| **d == 0.0).count() as f64 / n as f64,
        "share_below_0_1pct": diffs.iter().filter(|d| **d < GOOD).count() as f64 / n as f64,
    })
}

const BUCKETS: [(&str, f64); 6] = [("0", 0.0), ("<0.1%", GOOD), ("0.1-1%", 0.01), ("1-5%", 0.05), ("5-20%", 0.2), (">20%", f64::INFINITY)];

fn histogram(diffs: &[f64]) -> Vec<(String, usize)> {
    let mut h: Vec<(String, usize)> = BUCKETS.iter().map(|(n, _)| (n.to_string(), 0)).collect();
    for d in diffs {
        let i = if *d == 0.0 { 0 } else { BUCKETS.iter().skip(1).position(|(_, hi)| d < hi).map_or(BUCKETS.len() - 1, |i| i + 1) };
        if let Some(b) = h.get_mut(i) {
            b.1 += 1;
        }
    }
    h
}

fn identity_summary<'a>(recs: impl Iterator<Item = &'a Identity>) -> Value {
    let recs: Vec<&Identity> = recs.collect();
    let mut diffs: Vec<f64> = recs.iter().filter_map(|r| r.box_diff).collect();
    let mut pages: Vec<f64> = recs.iter().filter_map(|r| r.page_diff).collect();
    let errors = recs.iter().filter(|r| r.error.is_some()).count();
    let mut causes: BTreeMap<&str, usize> = BTreeMap::new();
    for r in recs.iter().filter(|r| r.error.is_some() || r.box_diff.is_some_and(|d| d >= GOOD)) {
        *causes.entry(r.cause.as_deref().unwrap_or("other")).or_insert(0) += 1;
    }
    let mut causes: Vec<(&str, usize)> = causes.into_iter().collect();
    causes.sort_by_key(|a| std::cmp::Reverse(a.1));
    json!({
        "attempted": recs.len(),
        "errors": errors,
        "fonts_substituted": recs.iter().filter(|r| r.fonts_kept == Some(false)).count(),
        "reads_back_wrong": recs.iter().filter(|r| r.reads_back == Some(false)).count(),
        "box": stats(&mut diffs),
        "page": stats(&mut pages),
        "histogram": histogram(&diffs),
        "causes": causes,
    })
}

/// Whether a baseline at `angle` degrees is turned (not ordinary left-to-right text).
fn rotated(angle: f64) -> bool {
    angle.abs() > 0.5
}

fn retype_summary(retypes: &[&Retype]) -> Value {
    let ok = |r: &&&Retype| {
        r.error.is_none() && r.reads_new == Some(true) && r.fonts_kept == Some(true) && r.outside_changed_px == Some(0) && !r.no_change
    };
    let strict = |r: &&&Retype| ok(r) && r.outside_lines_changed_px == Some(0) && r.unedited_lines_reemitted == Some(0);
    let measured: Vec<&&Retype> = retypes.iter().filter(|r| r.unedited_lines_reemitted.is_some()).collect();
    json!({
        "attempted": retypes.len(),
        "errors": retypes.iter().filter(|r| r.error.is_some()).count(),
        "reads_new": retypes.iter().filter(|r| r.reads_new == Some(true)).count(),
        "fonts_kept": retypes.iter().filter(|r| r.fonts_kept == Some(true)).count(),
        "outside_unchanged": retypes.iter().filter(|r| r.outside_changed_px == Some(0)).count(),
        "all_pass": retypes.iter().filter(ok).count(),
        "no_change": retypes.iter().filter(|r| r.no_change).count(),
        "invisible": retypes.iter().filter(|r| r.invisible).count(),
        "outside_lines_measured": retypes.iter().filter(|r| r.outside_lines_changed_px.is_some()).count(),
        "outside_lines_unchanged": retypes.iter().filter(|r| r.outside_lines_changed_px == Some(0)).count(),
        "outside_lines_changed_px_total": retypes.iter().filter_map(|r| r.outside_lines_changed_px).sum::<u64>(),
        "reemit_measured": measured.len(),
        "no_unedited_line_reemitted": measured.iter().filter(|r| r.unedited_lines_reemitted == Some(0)).count(),
        "unedited_lines": measured.iter().filter_map(|r| r.unedited_lines).sum::<usize>(),
        "unedited_lines_reemitted": measured.iter().filter_map(|r| r.unedited_lines_reemitted).sum::<usize>(),
        "edited_lines_before": retypes.iter().filter_map(|r| r.edited_lines.map(|e| e.0)).sum::<usize>(),
        "all_pass_strict": retypes.iter().filter(strict).count(),
    })
}

fn summarize(files: &[FileReport], found: usize, too_big: usize, skipped_budget: usize, elapsed: Duration) -> Value {
    let mut status: BTreeMap<&str, usize> = BTreeMap::new();
    for f in files {
        *status.entry(f.status.as_str()).or_insert(0) += 1;
    }
    let pages: Vec<&PageReport> = files.iter().flat_map(|f| &f.pages).collect();
    let retypes: Vec<&Retype> = pages.iter().flat_map(|p| &p.retype).collect();
    let mut cov = Coverage::default();
    for c in pages.iter().filter_map(|p| p.coverage) {
        cov.extracted += c.extracted;
        cov.editable += c.editable;
        cov.missing += c.missing;
        cov.form_xobject += c.form_xobject;
    }
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let all_errors = pages
        .iter()
        .flat_map(|p| {
            p.identity.iter().chain(&p.line_identity).filter_map(|r| r.error.clone()).chain(p.retype.iter().filter_map(|r| r.error.clone()))
        })
        .chain(pages.iter().filter_map(|p| p.error.clone()))
        .chain(files.iter().filter(|f| f.status != "ok").filter_map(|f| f.error.clone().map(|e| format!("[{}] {e}", f.status))));
    for e in all_errors {
        *errors.entry(clip(&e, 90)).or_insert(0) += 1;
    }
    let mut errors: Vec<(String, usize)> = errors.into_iter().collect();
    errors.sort_by_key(|a| std::cmp::Reverse(a.1));
    errors.truncate(25);
    json!({
        "elapsed_s": elapsed.as_secs(),
        "files": { "found": found, "over_max_bytes": too_big, "skipped_out_of_time": skipped_budget, "measured": files.len(), "status": status },
        "pages": pages.len(),
        "paragraphs_listed": pages.iter().map(|p| p.paragraphs_total).sum::<usize>(),
        "lines_listed": pages.iter().map(|p| p.lines_total).sum::<usize>(),
        "identity_paragraphs": identity_summary(pages.iter().flat_map(|p| &p.identity)),
        "identity_lines": identity_summary(pages.iter().flat_map(|p| &p.line_identity)),
        "retype": retype_summary(&retypes),
        "save_changed_look": pages.iter().map(|p| p.save_changed_look).sum::<usize>(),
        "hidden_refused": pages.iter().map(|p| p.hidden_refused).sum::<usize>(),
        "retype_rotated": retype_summary(&retypes.iter().copied().filter(|r| rotated(r.angle)).collect::<Vec<_>>()),
        "retype_styled": retype_summary(&retypes.iter().copied().filter(|r| r.styled).collect::<Vec<_>>()),
        "retype_scanned": retype_summary(&retypes.iter().copied().filter(|r| r.scanned).collect::<Vec<_>>()),
        "coverage": {
            "words_extracted": cov.extracted,
            "words_editable": cov.editable,
            "words_missing": cov.missing,
            "missing_in_form_xobjects": cov.form_xobject,
            "editable_share": if cov.extracted == 0 { 0.0 } else { cov.editable as f64 / cov.extracted as f64 },
        },
        "top_errors": errors,
    })
}

fn pct(v: &Value) -> String {
    v.as_f64().map_or("-".into(), |x| format!("{:.3}%", x * 100.0))
}

fn markdown(o: &Options, cli: &Path, s: &Value, files: &[FileReport]) -> String {
    let mut m = String::new();
    let mut line = |t: String| {
        m.push_str(&t);
        m.push('\n');
    };
    line(format!("# Edit fidelity: {}\n", o.label));
    line(format!(
        "Folder `{}`, CLI `{}`. {} dpi, boxes padded {PAD_PT} pt, a pixel changes when a channel moves by more than {DIFF_THRESHOLD}/255. \
         First {} pages per file, {} s per file, up to {} paragraphs, {} lines and {} retypes per page.\n",
        o.dir.display(),
        cli.display(),
        o.dpi,
        o.pages,
        o.timeout.as_secs(),
        o.paragraphs,
        o.lines,
        o.retypes
    ));
    let f = &s["files"];
    line("## Totals\n".into());
    line(format!(
        "- Files: {} found, {} over the size cap, {} skipped (time budget), {} measured in {} s: {}",
        f["found"], f["over_max_bytes"], f["skipped_out_of_time"], f["measured"], s["elapsed_s"], f["status"]
    ));
    line(format!("- Pages: {}, paragraphs listed: {}, lines listed: {}", s["pages"], s["paragraphs_listed"], s["lines_listed"]));
    for (name, key) in [("Identity, paragraphs", "identity_paragraphs"), ("Identity, lines", "identity_lines")] {
        let v = &s[key];
        let b = &v["box"];
        line(format!(
            "- {name}: {} edited ({} errors, {} with a substituted font, {} read back wrong); box diff median {}, mean {}, p90 {}; \
             **{} below 0.1 %**, {} exactly 0; page diff median {}",
            b["n"],
            v["errors"],
            v["fonts_substituted"],
            v["reads_back_wrong"],
            pct(&b["median"]),
            pct(&b["mean"]),
            pct(&b["p90"]),
            pct(&b["share_below_0_1pct"]),
            pct(&b["share_zero"]),
            pct(&v["page"]["median"])
        ));
    }
    for (name, key) in [
        ("Retype", "retype"),
        ("Retype, rotated lines", "retype_rotated"),
        ("Retype, styled paragraphs", "retype_styled"),
        ("Retype, scanned paragraphs", "retype_scanned"),
    ] {
        let r = &s[key];
        line(format!(
            "- {name}: {} attempted, {} errors; reads the new text {}, keeps its fonts {}, page outside the box unchanged {}; all three {} (dropped: no pixel and no text changed {}; text changed but nothing visible {})",
            r["attempted"], r["errors"], r["reads_new"], r["fonts_kept"], r["outside_unchanged"], r["all_pass"], r["no_change"], r["invisible"]
        ));
        line(format!(
            "  - per edited line: page outside the edited lines unchanged {} of {} ({} px changed in all); no unedited line \
             written again {} of {} ({} of {} unedited lines re-emitted; {} lines edited); all pass, strict {}",
            r["outside_lines_unchanged"],
            r["outside_lines_measured"],
            r["outside_lines_changed_px_total"],
            r["no_unedited_line_reemitted"],
            r["reemit_measured"],
            r["unedited_lines_reemitted"],
            r["unedited_lines"],
            r["edited_lines_before"],
            r["all_pass_strict"]
        ));
    }
    line(format!("- Pages drawn differently after a retype was saved and undone (compared afresh from then on): {}", s["save_changed_look"]));
    line(format!(
        "- Edits refused because the text is painted over by something drawn later (not measured): {}",
        s["hidden_refused"].as_u64().unwrap_or(0)
    ));
    let c = &s["coverage"];
    line(format!(
        "- Coverage: {} of {} extracted words are editable ({}); {} missing, {} of them inside Form XObjects (form-xobject)\n",
        c["words_editable"],
        c["words_extracted"],
        pct(&c["editable_share"]),
        c["words_missing"],
        c["missing_in_form_xobjects"]
    ));
    line("## Identity diff histogram (share of the box that changed)\n".into());
    line("| bucket | paragraphs | lines |".into());
    line("|---|---:|---:|".into());
    let hp = s["identity_paragraphs"]["histogram"].as_array().cloned().unwrap_or_default();
    let hl = s["identity_lines"]["histogram"].as_array().cloned().unwrap_or_default();
    for (a, b) in hp.iter().zip(&hl) {
        line(format!("| {} | {} | {} |", a[0].as_str().unwrap_or(""), a[1], b[1]));
    }
    line(String::new());
    line("## Guessed causes (identity diff ≥ 0.1 % or error)\n".into());
    line("| cause | paragraphs | lines |".into());
    line("|---|---:|---:|".into());
    let mut causes: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for (k, key) in [(0, "identity_paragraphs"), (1, "identity_lines")] {
        for c in s[key]["causes"].as_array().into_iter().flatten() {
            let e = causes.entry(c[0].as_str().unwrap_or("").to_string()).or_default();
            if k == 0 {
                e.0 += c[1].as_u64().unwrap_or(0);
            } else {
                e.1 += c[1].as_u64().unwrap_or(0);
            }
        }
    }
    let mut causes: Vec<_> = causes.into_iter().collect();
    causes.sort_by_key(|a| std::cmp::Reverse(a.1.0 + a.1.1));
    for (name, (p, l)) in causes {
        line(format!("| {name} | {p} | {l} |"));
    }
    line(String::new());
    line("## Worst 30 paragraphs (identity)\n".into());
    line("| box diff | page diff | file | page | ¶ | font | cause | text |".into());
    line("|---:|---:|---|---:|---:|---|---|---|".into());
    let mut worst: Vec<(&FileReport, u64, &Identity)> = files
        .iter()
        .flat_map(|f| f.pages.iter().flat_map(move |p| p.identity.iter().filter(|r| r.box_diff.is_some()).map(move |r| (f, p.page, r))))
        .collect();
    worst.sort_by(|a, b| b.2.box_diff.unwrap_or(0.0).total_cmp(&a.2.box_diff.unwrap_or(0.0)));
    for (f, page, r) in worst.iter().take(30) {
        let name = Path::new(&f.file).strip_prefix(&o.dir).map_or_else(|_| f.file.clone(), |p| p.to_string_lossy().into_owned());
        line(format!(
            "| {:.2}% | {:.3}% | {} | {} | {} | {} | {} | {} |",
            r.box_diff.unwrap_or(0.0) * 100.0,
            r.page_diff.unwrap_or(0.0) * 100.0,
            name,
            page,
            r.index,
            r.font.replace('|', "/"),
            r.cause.as_deref().unwrap_or("-"),
            clip(&r.text, 50).replace('|', "/").replace('\n', " ")
        ));
    }
    line(String::new());
    line("## Most common errors\n".into());
    for e in s["top_errors"].as_array().into_iter().flatten() {
        line(format!("- {} × {}", e[1], e[0].as_str().unwrap_or("").replace('\n', " ")));
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes_padded_and_unpadded_input() {
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64("aGVsbG8gd29ybGQ").unwrap(), b"hello world");
        assert_eq!(base64("").unwrap(), b"");
        assert!(base64("a$b=").is_none());
    }

    #[test]
    fn retype_reverses_a_word_or_swaps_two() {
        let (from, to, text) = retype_word("The quick brown fox").unwrap();
        assert_eq!((from.as_str(), to.as_str(), text.as_str()), ("brown", "nworb", "The quick nworb fox"));
        let (_, _, text) = retype_word("a 12 bb").unwrap();
        assert_eq!(text, "12 a bb");
        assert!(retype_word("x").is_none());
    }

    #[test]
    fn overhang_is_ink_connected_to_the_box_and_near_it() {
        let blank = Image { w: 40, h: 20, rgba: vec![255; 40 * 20 * 4] };
        let mut ink = Image { w: 40, h: 20, rgba: blank.rgba.clone() };
        let mut dot = |x: usize, y: usize| ink.rgba[(y * 40 + x) * 4..(y * 40 + x) * 4 + 3].fill(0);
        // A stroke from inside the box (x 5..15) to 3 px past its right edge, then on to x 25.
        for x in 10..26 {
            dot(x, 10);
        }
        // Something changed elsewhere, not touching the box.
        dot(35, 2);
        let area = [5, 5, 15, 15];
        assert_eq!(changed(&blank, &ink, Some(area), true).0, 12);
        // Within 3 px of the box: x 15, 16, 17.
        assert_eq!(overhang(&blank, &ink, area, 3.0), 3);
        assert_eq!(overhang(&blank, &ink, area, 0.0), 0);
        // The detached change never counts.
        assert_eq!(overhang(&blank, &ink, area, 30.0), 11);
    }

    fn item(text: &str, rect: [f64; 4]) -> Item {
        Item { index: 0, text: text.into(), font: String::new(), rect, angle: 0.0, lines: Vec::new(), scanned: false, size: 10.0 }
    }

    #[test]
    fn edited_lines_are_those_whose_text_changed_even_when_others_moved() {
        let before =
            [item("One line", [0.0, 0.0, 50.0, 10.0]), item("the edited one", [0.0, 12.0, 60.0, 22.0]), item("last", [0.0, 24.0, 20.0, 34.0])];
        // The edit changed the second line and moved the third (it is still unedited text).
        let after = [item("One line", [0.0, 0.0, 50.0, 10.0]), item("the tide one", [0.0, 12.0, 55.0, 22.0]), item("last", [0.0, 30.0, 20.0, 40.0])];
        // Outside the edited paragraph (its box is the second line's), the moved line is unedited.
        let e = edited_lines(&before, &after, [0.0, 12.0, 60.0, 22.0]);
        assert_eq!(e.before, vec![[0.0, 12.0, 60.0, 22.0]]);
        assert_eq!(e.after, vec![[0.0, 12.0, 55.0, 22.0]]);
        assert_eq!(e.unedited, vec![(0, 0), (2, 2)]);
        // Inside it (the paragraph is all three lines), it is the paragraph's reflow.
        let e = edited_lines(&before, &after, [0.0, 0.0, 60.0, 34.0]);
        assert_eq!(e.before, vec![[0.0, 12.0, 60.0, 22.0], [0.0, 24.0, 20.0, 34.0]]);
        assert_eq!(e.unedited, vec![(0, 0)]);
        // Two words swapped between two rows of the paragraph: no row's text is new, both rows
        // are its reflow, not unedited lines written again.
        let before = [item("text72", [0.0, 0.0, 30.0, 10.0]), item("text73", [0.0, 12.0, 30.0, 22.0])];
        let after = [item("text73", [0.0, 0.0, 30.0, 10.0]), item("text72", [0.0, 12.0, 30.0, 22.0])];
        let e = edited_lines(&before, &after, [0.0, 0.0, 30.0, 22.0]);
        assert!(e.unedited.is_empty());
        assert_eq!(e.before.len(), 2);
    }

    #[test]
    fn a_line_whose_text_repeats_elsewhere_pairs_with_its_own_copy() {
        // The page repeats the edited line's text further down: that copy stays unedited.
        let before = [item("same text", [0.0, 0.0, 50.0, 10.0]), item("same text", [0.0, 40.0, 50.0, 50.0])];
        let after = [item("same txet", [0.0, 0.0, 50.0, 10.0]), item("same text", [0.0, 40.0, 50.0, 50.0])];
        let e = edited_lines(&before, &after, [0.0, 0.0, 50.0, 10.0]);
        assert_eq!(e.unedited, vec![(1, 1)]);
        assert_eq!(e.before, vec![[0.0, 0.0, 50.0, 10.0]]);
    }

    #[test]
    fn changes_outside_the_edited_lines_count_but_their_own_ink_does_not() {
        let blank = Image { w: 40, h: 20, rgba: vec![255; 40 * 20 * 4] };
        let mut ink = Image { w: 40, h: 20, rgba: blank.rgba.clone() };
        let mut dot = |x: usize, y: usize| ink.rgba[(y * 40 + x) * 4..(y * 40 + x) * 4 + 3].fill(0);
        // A stroke from inside the first box 2 px past it, a change in the second box, and a
        // change far from both (a redrawn unedited line).
        for x in 3..12 {
            dot(x, 3);
        }
        dot(25, 15);
        dot(35, 2);
        dot(36, 2);
        let boxes = [[0, 0, 10, 6], [20, 10, 30, 20]];
        assert_eq!(changed_outside(&blank, &ink, &boxes, 3.0), 2);
        assert_eq!(changed_outside(&blank, &ink, &boxes, 0.0), 4);
    }

    #[test]
    fn an_edit_that_changes_no_pixel_and_no_text_was_dropped() {
        assert_eq!(change_kind(0, false), (true, false));
        // Off the page or invisible: the text changed, no pixel did.
        assert_eq!(change_kind(0, true), (false, true));
        assert_eq!(change_kind(120, true), (false, false));
        // Pixels changed though no line's text did (a restyle): neither.
        assert_eq!(change_kind(5, false), (false, false));
        // Two words swapped between lines: no line's text is new, the page's text is.
        let page = [item("Ko.Q", [0.0, 0.0, 10.0, 10.0]), item("Bl-1", [20.0, 0.0, 30.0, 10.0])];
        let swapped = [item("Bl-1", [0.0, 0.0, 10.0, 10.0]), item("Ko.Q", [20.0, 0.0, 30.0, 10.0])];
        assert!(text_changed(&page, &swapped));
        assert!(!text_changed(&page, &page));
    }

    #[test]
    fn an_operator_belongs_to_the_line_it_starts_in_and_runs_along() {
        let op = |x: f64, y: f64, angle: f64, key: &str| ShowOp { x, y, angle, key: key.into() };
        let ops = [op(100.0, 705.0, 0.0, "own"), op(200.0, 705.0, 0.0, "next"), op(150.0, 705.0, -30.0, "crossing")];
        // "a link with query" ends at 200, where the next line (". Mail") starts.
        assert_eq!(ops_at(&ops, [100.0, 696.0, 200.0, 710.0], 16.0, 0.0), ["own"]);
        // A turned line takes only the operators along its own direction.
        assert_eq!(ops_at(&ops, [90.0, 600.0, 260.0, 800.0], 16.0, -30.0), ["crossing"]);
        assert_eq!(ops_at(&ops, [90.0, 600.0, 260.0, 800.0], 16.0, 330.0), ["crossing"]);
        // A turned line's box covers the start of the edited run after it ("placerat m" then
        // "etus nisi nec", bug946506): the edited run's operator is the edited line's.
        let mut a = item("placerat m", [98.0, 197.0, 540.0, 442.0]);
        a.angle = -26.57;
        let lines = [a];
        let edited_box = [[100.0, 300.0, 600.0, 500.0]];
        let source = [op(110.0, 360.0, -26.57, "own"), op(500.0, 400.0, -26.57, "etus nisi nec")];
        let edited = [op(110.0, 360.0, -26.57, "own"), op(500.0, 400.0, -26.57, "etus nisi cen")];
        assert_eq!(reemitted(&[(0, 0)], (&lines, &lines), (&source, &edited), (&[], &[])), (1, 1));
        assert_eq!(reemitted(&[(0, 0)], (&lines, &lines), (&source, &edited), (&edited_box, &edited_box)), (1, 0));
        // An edited line of a scan's text moved down off a neighbour's word: the word, unchanged,
        // is left out on both sides, not counted after only.
        let lines = [item("invidunt ut labore", [28.0, 281.0, 419.0, 321.0])];
        let words = [op(30.0, 290.0, 0.0, "invidunt"), op(122.0, 305.8, 0.0, "labore")];
        let (was, now) = ([[26.0, 305.4, 418.0, 345.0]], [[26.0, 309.2, 419.0, 345.0]]);
        assert_eq!(reemitted(&[(0, 0)], (&lines, &lines), (&words, &words), (&was, &now)), (1, 0));
    }

    #[test]
    fn inline_images_are_left_out_of_the_content_read() {
        let data = b"BT (a) Tj ET 1 0 0 1 0 0 cm BI /W 1 /H 1 /BPC 1 /IM true ID \x00EI\x00 EI\nBT (b) Tj ET";
        assert_eq!(without_inline_images(data), b"BT (a) Tj ET 1 0 0 1 0 0 cm \nBT (b) Tj ET");
    }

    #[test]
    fn a_turned_page_places_operators_as_it_is_shown() {
        let crop = [0.0, 0.0, 600.0, 800.0];
        // The crop box's top-left corner goes to the top right (90), bottom right (180) and
        // bottom left (270) of the page as shown.
        assert_eq!(shown_at(0, crop, 0.0, 0.0), (0.0, 0.0));
        assert_eq!(shown_at(90, crop, 0.0, 0.0), (800.0, 0.0));
        assert_eq!(shown_at(180, crop, 0.0, 0.0), (600.0, 800.0));
        assert_eq!(shown_at(270, crop, 0.0, 0.0), (0.0, 600.0));
        assert_eq!(shown_at(90, crop, 72.0, 100.0), (700.0, 72.0));
    }

    #[test]
    fn histogram_buckets_by_share() {
        let h = histogram(&[0.0, 0.0005, 0.005, 0.03, 0.1, 0.5]);
        assert_eq!(h.iter().map(|b| b.1).collect::<Vec<_>>(), vec![1, 1, 1, 1, 1, 1]);
    }

    #[test]
    fn coverage_words_ignore_case_and_punctuation() {
        let w = word_counts("Hello, hello world!");
        assert_eq!(w.get("hello"), Some(&2));
        assert_eq!(w.get("world"), Some(&1));
    }
}
