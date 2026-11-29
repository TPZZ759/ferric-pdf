//! Opt-in 1-click private GitHub Release self-updater for PdfCraft.
//!
//! - Strictly opt-in: only runs when the user clicks *Help ▸ Check for updates* (never on startup).
//! - Defaults to `TPZZ759/rust-pdf-editor` (overridable via `PDFCRAFT_UPDATE_REPO`).
//! - Prefers `gh release view` / `gh release download` so private GitHub releases work seamlessly
//!   on authenticated machines, falling back to the GitHub Releases REST API (`GITHUB_TOKEN` /
//!   `GH_TOKEN` supported when set, over TLS with OS trusted roots).
//! - Verifies downloaded portable zip archives strictly in pure Rust (FIPS 180-4 SHA-256) against
//!   `SHA256SUMS.txt` before staging an atomic PowerShell update script that waits for `pdfcraft.exe`
//!   to exit, swaps binaries safely, re-registers `pdfcraft-preview.dll` if present, and relaunches.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use pdfcraft_ui_egui::updates::{DEFAULT_REPO, Release};

/// Default Windows portable zip filename published by `.github/workflows/windows-portable-release.yml`.
pub const WINDOWS_PORTABLE_ZIP: &str = "FerricPDF-windows-x64-portable.zip";

/// Checksums manifest published beside the portable zip.
pub const SHA256SUMS_FILE: &str = "SHA256SUMS.txt";

/// Canonical COM CLSID for the Outlook & Explorer Preview Handler (`pdfcraft-preview.dll`).
const PREVIEW_HANDLER_CLSID: &str = "{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}";
const PREVIEW_HANDLER_SHELL_GUID: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";
const PREVHOST64_APPID: &str = "{6d2b5079-2f0b-48dd-ab7f-97cec514d30b}";

/// Canonical COM CLSID for the Explorer PDF Cover Thumbnail Provider (`pdfcraft-preview.dll`).
const THUMBNAIL_PROVIDER_CLSID: &str = "{A8F3D4B1-9E2C-4A7F-8B51-3E6D4C2A9F10}";
const THUMBNAIL_PROVIDER_SHELL_GUID: &str = "{e357fccd-a995-4576-b01f-234630154e96}";

/// Maximum size accepted for a downloaded release zip (512 MiB).
const MAX_ASSET_BYTES: u64 = 512 << 20;

/// Maximum size accepted for `SHA256SUMS.txt` or API JSON responses (1 MiB).
const MAX_META_BYTES: u64 = 1 << 20;

/// Windows `CREATE_NO_WINDOW` flag so helper CLI / PowerShell calls never flash a console window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Parsed asset entry from GitHub release metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub api_url: Option<String>,
}

/// Full release metadata returned by `gh` or the GitHub Releases API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseDetails {
    pub release: Release,
    pub assets: Vec<ReleaseAsset>,
}

/// Resolve the configured `owner/repo` slug (`PDFCRAFT_UPDATE_REPO` or [`DEFAULT_REPO`]).
pub fn configured_repo() -> String {
    if let Ok(raw) = std::env::var("PDFCRAFT_UPDATE_REPO") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if validate_repo(trimmed) {
                return trimmed.to_string();
            }
            log::warn!("ignoring invalid PDFCRAFT_UPDATE_REPO={trimmed:?}; using {DEFAULT_REPO}");
        }
    }
    DEFAULT_REPO.to_string()
}

/// Validate an `owner/repo` GitHub repository slug (rejects traversal and shell characters).
pub fn validate_repo(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    if owner.is_empty() || name.is_empty() || name.contains('/') || owner.contains("..") || name.contains("..") {
        return false;
    }
    let ok = |s: &str| {
        s.len() <= 100 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) && !s.starts_with('.') && !s.ends_with('.')
    };
    ok(owner) && ok(name)
}

/// Canonical GitHub Releases page URL for `repo`.
pub fn releases_page_for(repo: &str) -> String {
    format!("https://github.com/{repo}/releases")
}

/// Read the installed build tag from `PDFCRAFT_BUILD_TAG` or `BUILD-INFO.txt` beside `pdfcraft.exe`.
pub fn current_build_tag() -> Option<String> {
    if let Ok(tag) = std::env::var("PDFCRAFT_BUILD_TAG") {
        let trimmed = tag.trim();
        if !trimmed.is_empty() && trimmed.len() <= 64 {
            return Some(trimmed.to_string());
        }
    }
    let exe = std::env::current_exe().ok()?;
    let info_path = exe.parent()?.join("BUILD-INFO.txt");
    let text = std::fs::read_to_string(info_path).ok()?;
    parse_build_info_tag(&text)
}

/// Extract the `Tag:` line from a `BUILD-INFO.txt` manifest.
pub fn parse_build_info_tag(contents: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Tag:") {
            let tag = rest.trim();
            if !tag.is_empty() && tag.len() <= 64 && !tag.chars().any(char::is_whitespace) {
                return Some(tag.to_string());
            }
        }
    }
    None
}

/// Query the latest GitHub release for the configured repository.
///
/// Tries `gh release view` first (supporting private repositories via the user's `gh` session)
/// and falls back to the GitHub Releases REST API (using `GITHUB_TOKEN` / `GH_TOKEN` if present).
pub fn latest_release() -> Result<Release, String> {
    let repo = configured_repo();
    fetch_release_details(&repo, None).map(|d| d.release)
}

/// Fetch release details for either the latest release (`tag = None`) or a specific tag.
fn fetch_release_details(repo: &str, tag: Option<&str>) -> Result<ReleaseDetails, String> {
    let gh_err = match query_via_gh(repo, tag) {
        Ok(details) => return Ok(details),
        Err(e) => {
            log::debug!("gh release view failed for {repo} (falling back to REST API): {e}");
            e
        }
    };
    query_via_api(repo, tag).map_err(|api_err| format!("{api_err} (gh CLI: {gh_err})"))
}

fn query_via_gh(repo: &str, tag: Option<&str>) -> Result<ReleaseDetails, String> {
    let mut cmd = hidden_command("gh");
    cmd.args(["release", "view"]);
    if let Some(t) = tag {
        cmd.arg(t);
    }
    cmd.args(["--repo", repo, "--json", "tagName,url,assets"]);
    let output = cmd.output().map_err(|e| format!("couldn't run gh: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.lines().next().unwrap_or("non-zero exit").trim();
        return Err(if msg.is_empty() { format!("exit status {}", output.status) } else { msg.to_string() });
    }
    if output.stdout.len() as u64 > MAX_META_BYTES {
        return Err("gh release response too large".into());
    }
    let body = String::from_utf8(output.stdout).map_err(|_| "gh returned non-UTF-8 output".to_string())?;
    parse_gh_release_json(&body, repo)
}

fn query_via_api(repo: &str, tag: Option<&str>) -> Result<ReleaseDetails, String> {
    let endpoint = match tag {
        Some(t) => format!("https://api.github.com/repos/{repo}/releases/tags/{t}"),
        None => format!("https://api.github.com/repos/{repo}/releases/latest"),
    };
    let agent = build_http_agent(Duration::from_secs(15))?;
    let mut req = agent
        .get(&endpoint)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", concat!("PdfCraft/", env!("CARGO_PKG_VERSION")));
    if let Some(token) = github_token() {
        req = req.header("Authorization", &format!("Bearer {token}"));
    }
    let mut response = req.config().http_status_as_error(false).build().call().map_err(|e| format!("couldn't reach GitHub ({e})"))?;
    let status = response.status().as_u16();
    if status == 403 {
        let reset = response.headers().get("x-ratelimit-reset").and_then(|v| v.to_str().ok());
        return Err(rate_limited(reset, now_unix()));
    }
    if status == 404 {
        return Err(format!("release not found for {repo} (if this repository is private, run `gh auth login` or set GITHUB_TOKEN)"));
    }
    if !(200..300).contains(&status) {
        return Err(format!("couldn't reach GitHub (http status: {status})"));
    }
    let body = response.body_mut().with_config().limit(MAX_META_BYTES).read_to_string().map_err(|e| format!("unreadable answer ({e})"))?;
    parse_api_release_json(&body, repo)
}

/// Parse `gh release view --json tagName,url,assets` output.
pub fn parse_gh_release_json(body: &str, repo: &str) -> Result<ReleaseDetails, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| format!("unreadable gh output ({e})"))?;
    let version = validate_tag_str(v["tagName"].as_str())?;
    let url = sanitize_release_url(v["url"].as_str(), repo);
    let assets = v["assets"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let name = a["name"].as_str()?.trim();
                    let dl = a["url"].as_str()?.trim();
                    if name.is_empty() || dl.is_empty() {
                        return None;
                    }
                    let api_url = a["apiUrl"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                    Some(ReleaseAsset { name: name.to_string(), url: dl.to_string(), api_url })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(ReleaseDetails { release: Release::new(version, url), assets })
}

/// Parse GitHub REST API `/repos/{owner}/{repo}/releases/latest` (or `/tags/{tag}`) JSON output.
pub fn parse_api_release_json(body: &str, repo: &str) -> Result<ReleaseDetails, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| format!("unreadable answer ({e})"))?;
    let version = validate_tag_str(v["tag_name"].as_str())?;
    let url = sanitize_release_url(v["html_url"].as_str(), repo);
    let assets = v["assets"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let name = a["name"].as_str()?.trim();
                    let dl = a["browser_download_url"].as_str()?.trim();
                    if name.is_empty() || dl.is_empty() {
                        return None;
                    }
                    let api_url = a["url"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                    Some(ReleaseAsset { name: name.to_string(), url: dl.to_string(), api_url })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(ReleaseDetails { release: Release::new(version, url), assets })
}

fn validate_tag_str(tag: Option<&str>) -> Result<String, String> {
    let tag = tag.map(str::trim).filter(|t| !t.is_empty() && t.len() <= 64).ok_or("no release found")?;
    if !tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+')) || tag.contains("..") {
        return Err(format!("unsafe release tag {tag:?}"));
    }
    Ok(tag.to_string())
}

fn sanitize_release_url(candidate: Option<&str>, repo: &str) -> String {
    let base = releases_page_for(repo);
    candidate
        .map(str::trim)
        .filter(|u| u.strip_prefix(&base).is_some_and(|rest| rest.starts_with('/') && !rest.contains(['?', '#', '\\', ' ', '\t', '\r', '\n'])))
        .map(str::to_string)
        .unwrap_or(base)
}

/// Download `release`, strictly verify its SHA-256 checksum in pure Rust against `SHA256SUMS.txt`,
/// and stage an atomic PowerShell update script on Windows.
pub fn install_release(release: &Release) -> Result<String, String> {
    let tag = validate_tag_str(Some(&release.version))?;
    let repo = configured_repo();

    #[cfg(not(windows))]
    {
        let _ = (tag, repo);
        return Err(format!("automatic 1-click install is currently supported for Windows portable builds; download manually from {}", release.url));
    }

    #[cfg(windows)]
    {
        let current_exe = std::env::current_exe().map_err(|e| format!("couldn't locate current executable: {e}"))?;
        let install_dir = current_exe.parent().ok_or("couldn't determine PdfCraft installation folder")?.to_path_buf();

        let staging_dir = std::env::temp_dir().join(format!("pdfcraft-update-{}-{}", sanitize_path_token(&tag), std::process::id()));
        if staging_dir.exists() {
            let _ = std::fs::remove_dir_all(&staging_dir);
        }
        std::fs::create_dir_all(&staging_dir).map_err(|e| format!("couldn't create staging directory: {e}"))?;

        let (zip_name, zip_path, sums_path) = match download_release_assets(&repo, &tag, &staging_dir) {
            Ok(paths) => paths,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err(e);
            }
        };

        // Strictly verify SHA-256 in pure Rust before trusting or extracting anything.
        let sums_contents = std::fs::read_to_string(&sums_path).map_err(|e| {
            let _ = std::fs::remove_dir_all(&staging_dir);
            format!("couldn't read {SHA256SUMS_FILE}: {e}")
        })?;
        let verified_hash = match verify_file_sha256(&zip_path, &zip_name, &sums_contents) {
            Ok(h) => h,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err(e);
            }
        };

        let script = build_windows_update_script(std::process::id(), &zip_path, &install_dir, &staging_dir, &sums_path).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&staging_dir);
        })?;
        let script_path = staging_dir.join("apply-update.ps1");
        std::fs::write(&script_path, script.as_bytes()).map_err(|e| {
            let _ = std::fs::remove_dir_all(&staging_dir);
            format!("couldn't write update script: {e}")
        })?;

        spawn_windows_updater(&script_path).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&staging_dir);
        })?;

        let short_hash = verified_hash.get(..12).unwrap_or(&verified_hash);
        Ok(format!("Update {tag} downloaded and SHA-256 verified ({short_hash}…). Click Restart Now to apply and relaunch PdfCraft."))
    }
}

#[cfg(windows)]
fn download_release_assets(repo: &str, tag: &str, staging_dir: &Path) -> Result<(String, PathBuf, PathBuf), String> {
    // Primary path: `gh release download` (handles private repos via existing `gh auth` session).
    let gh_attempt = download_via_gh(repo, tag, staging_dir);
    if let Ok(paths) = gh_attempt {
        return Ok(paths);
    }
    let gh_err = gh_attempt.err().unwrap_or_default();
    log::debug!("gh release download failed for {repo}@{tag} (falling back to REST API): {gh_err}");

    // Fallback path: GitHub Releases REST API (works for public repos or when GITHUB_TOKEN is set).
    let details = fetch_release_details(repo, Some(tag)).map_err(|e| format!("{e} (gh download: {gh_err})"))?;
    let zip_asset = select_windows_zip_asset(&details.assets).ok_or_else(|| format!("release {tag} does not include {WINDOWS_PORTABLE_ZIP}"))?;
    let sums_asset = details
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(SHA256SUMS_FILE))
        .ok_or_else(|| format!("release {tag} is missing {SHA256SUMS_FILE}; refusing unverified download"))?;

    let zip_path = staging_dir.join(&zip_asset.name);
    let sums_path = staging_dir.join(SHA256SUMS_FILE);
    download_asset_via_http(sums_asset, &sums_path, MAX_META_BYTES)?;
    download_asset_via_http(zip_asset, &zip_path, MAX_ASSET_BYTES)?;
    Ok((zip_asset.name.clone(), zip_path, sums_path))
}

#[cfg(windows)]
fn download_via_gh(repo: &str, tag: &str, staging_dir: &Path) -> Result<(String, PathBuf, PathBuf), String> {
    let mut cmd = hidden_command("gh");
    cmd.args(["release", "download", tag, "--repo", repo, "--pattern", WINDOWS_PORTABLE_ZIP, "--pattern", SHA256SUMS_FILE, "--dir"])
        .arg(staging_dir)
        .arg("--clobber");
    let output = cmd.output().map_err(|e| format!("couldn't run gh: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.lines().next().unwrap_or("non-zero exit").trim();
        return Err(if msg.is_empty() { format!("exit status {}", output.status) } else { msg.to_string() });
    }
    let zip_path = staging_dir.join(WINDOWS_PORTABLE_ZIP);
    let sums_path = staging_dir.join(SHA256SUMS_FILE);
    if !zip_path.is_file() {
        return Err(format!("{WINDOWS_PORTABLE_ZIP} was not downloaded"));
    }
    if !sums_path.is_file() {
        return Err(format!("{SHA256SUMS_FILE} was not downloaded; refusing unverified update"));
    }
    Ok((WINDOWS_PORTABLE_ZIP.to_string(), zip_path, sums_path))
}

/// Choose the Windows portable zip asset from a release's asset list.
pub fn select_windows_zip_asset(assets: &[ReleaseAsset]) -> Option<&ReleaseAsset> {
    assets.iter().find(|a| a.name.eq_ignore_ascii_case(WINDOWS_PORTABLE_ZIP)).or_else(|| {
        assets.iter().find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(".zip") && lower.contains("windows") && lower.contains("portable")
        })
    })
}

#[cfg(windows)]
fn download_asset_via_http(asset: &ReleaseAsset, dest: &Path, max_bytes: u64) -> Result<(), String> {
    let token = github_token();
    let (url, use_octet_accept) = match (&token, &asset.api_url) {
        (Some(_), Some(api)) => (api.as_str(), true),
        _ => (asset.url.as_str(), false),
    };
    if !is_allowed_download_url(url) {
        return Err(format!("refusing to download release asset from untrusted host: {url}"));
    }
    let agent = build_http_agent(Duration::from_secs(300))?;
    let mut req = agent.get(url).header("User-Agent", concat!("PdfCraft/", env!("CARGO_PKG_VERSION")));
    if use_octet_accept {
        req = req.header("Accept", "application/octet-stream");
    }
    if let Some(tok) = &token {
        req = req.header("Authorization", &format!("Bearer {tok}"));
    }
    let mut response = req.call().map_err(|e| format!("couldn't download {}: {e}", asset.name))?;
    let mut reader = response.body_mut().as_reader().take(max_bytes.saturating_add(1));
    let mut file = File::create(dest).map_err(|e| format!("couldn't create {}: {e}", dest.display()))?;
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("download read failed for {}: {e}", asset.name))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            let _ = std::fs::remove_file(dest);
            return Err(format!("{} exceeded maximum allowed size ({max_bytes} bytes)", asset.name));
        }
        file.write_all(&buf[..n]).map_err(|e| format!("couldn't write {}: {e}", dest.display()))?;
    }
    Ok(())
}

/// Only allow HTTPS downloads from official GitHub hosts.
pub fn is_allowed_download_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    matches!(
        host.to_ascii_lowercase().as_str(),
        "github.com" | "api.github.com" | "objects.githubusercontent.com" | "release-assets.githubusercontent.com"
    )
}

#[cfg(windows)]
fn spawn_windows_updater(script_path: &Path) -> Result<(), String> {
    let mut cmd = hidden_command("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File"]).arg(script_path);
    cmd.spawn().map_err(|e| format!("couldn't launch PowerShell updater: {e}"))?;
    Ok(())
}

fn hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[cfg(windows)]
fn sanitize_path_token(tag: &str) -> String {
    tag.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect()
}

fn github_token() -> Option<String> {
    std::env::var("GITHUB_TOKEN").or_else(|_| std::env::var("GH_TOKEN")).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn build_http_agent(timeout: Duration) -> Result<ureq::Agent, String> {
    Ok(ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(os_roots()?).build())
        .build()
        .new_agent())
}

/// The certificate authorities the operating system trusts.
fn os_roots() -> Result<ureq::tls::RootCerts, String> {
    let found = rustls_native_certs::load_native_certs();
    let certs: Vec<ureq::tls::Certificate<'static>> = found.certs.iter().map(|c| ureq::tls::Certificate::from_der(c.as_ref()).to_owned()).collect();
    if certs.is_empty() {
        return Err("no trusted certificates found on this system".into());
    }
    Ok(ureq::tls::RootCerts::new_with_certs(&certs))
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn rate_limited(reset: Option<&str>, now: u64) -> String {
    const FALLBACK: &str = "GitHub is limiting update checks for now (shared hourly quota); try again later";
    let wait = reset.and_then(|r| r.trim().parse::<u64>().ok()).and_then(|reset| reset.checked_sub(now)).filter(|&wait| wait > 0);
    match wait {
        Some(wait) => {
            let minutes = wait.div_ceil(60).max(1);
            let plural = if minutes == 1 { "" } else { "s" };
            format!("GitHub is limiting update checks for now (shared hourly quota); try again in about {minutes} minute{plural}")
        }
        None => FALLBACK.into(),
    }
}

// ---------------------------------------------------------------------------
// SHA256SUMS.txt parsing & Pure-Rust FIPS 180-4 SHA-256 verification
// ---------------------------------------------------------------------------

/// Parse a standard `SHA256SUMS.txt` file into `(lowercase_hex_digest, filename)` pairs.
///
/// Supports `sha256sum` text (`  name`) and binary (` *name`) formats as well as `./name` prefixes.
/// Rejects malformed digests or missing filenames rather than silently skipping corrupted lines.
pub fn parse_sha256sums(contents: &str) -> Result<Vec<(String, String)>, String> {
    let mut entries = Vec::new();
    for (idx, raw_line) in contents.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((hash_raw, rest)) = line.split_once(char::is_whitespace) else {
            return Err(format!("malformed SHA256SUMS line {}: missing filename", idx + 1));
        };
        let hash = hash_raw.trim();
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("malformed SHA256SUMS line {}: invalid SHA-256 digest", idx + 1));
        }
        let name = rest.trim_start().trim_start_matches('*').trim_start_matches("./").trim();
        if name.is_empty() {
            return Err(format!("malformed SHA256SUMS line {}: empty filename", idx + 1));
        }
        entries.push((hash.to_ascii_lowercase(), name.to_string()));
    }
    if entries.is_empty() {
        return Err("SHA256SUMS.txt contained no checksum entries".into());
    }
    Ok(entries)
}

/// Strictly verify `file_path` in pure Rust against the expected entry for `expected_name` inside
/// `sums_contents`. On mismatch, deletes `file_path` immediately and returns an error.
pub fn verify_file_sha256(file_path: &Path, expected_name: &str, sums_contents: &str) -> Result<String, String> {
    let entries = parse_sha256sums(sums_contents)?;
    let expected = entries
        .iter()
        .find(|(_, name)| {
            let base = Path::new(name).file_name().and_then(|n| n.to_str()).unwrap_or(name);
            name.eq_ignore_ascii_case(expected_name) || base.eq_ignore_ascii_case(expected_name)
        })
        .map(|(h, _)| h.as_str())
        .ok_or_else(|| format!("SHA256SUMS.txt has no entry for {expected_name}"))?;

    let actual = sha256_file(file_path)?;
    if !constant_time_eq_bytes(actual.as_bytes(), expected.as_bytes()) {
        let _ = std::fs::remove_file(file_path);
        return Err(format!("SHA-256 mismatch for {expected_name}: expected {expected}, got {actual}"));
    }
    Ok(actual)
}

fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).fold(0u8, |acc, (&x, &y)| acc | (x ^ y)) == 0
}

/// Compute lowercase hex SHA-256 digest of a file on disk using streaming 64 KiB reads.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("couldn't open {} for SHA-256 check: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("couldn't read {} for SHA-256 check: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

/// Compute lowercase hex SHA-256 digest of an in-memory byte slice.
#[cfg(test)]
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex_lower(&hasher.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Zero-dependency, `#![forbid(unsafe_code)]` FIPS 180-4 SHA-256 implementation.
pub struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    block_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const H0: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

    #[rustfmt::skip]
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    pub fn new() -> Self {
        Self { state: Self::H0, block: [0u8; 64], block_len: 0, total_bits: 0 }
    }

    pub fn update(&mut self, mut input: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((input.len() as u64).wrapping_mul(8));
        if self.block_len > 0 {
            let need = 64 - self.block_len;
            let take = need.min(input.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&input[..take]);
            self.block_len += take;
            input = &input[take..];
            if self.block_len == 64 {
                let blk = self.block;
                self.compress(&blk);
                self.block_len = 0;
            }
        }
        while input.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&input[..64]);
            self.compress(&blk);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.block[..input.len()].copy_from_slice(input);
            self.block_len = input.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let len = self.block_len;
        self.block[len] = 0x80;
        for b in &mut self.block[len + 1..] {
            *b = 0;
        }
        if len >= 56 {
            let blk = self.block;
            self.compress(&blk);
            self.block = [0u8; 64];
        }
        self.block[56..64].copy_from_slice(&self.total_bits.to_be_bytes());
        let blk = self.block;
        self.compress(&blk);
        let mut out = [0u8; 32];
        for (i, &word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (k, wi) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(*k).wrapping_add(*wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let delta = [a, b, c, d, e, f, g, h];
        for (slot, add) in self.state.iter_mut().zip(delta) {
            *slot = slot.wrapping_add(add);
        }
    }
}

// ---------------------------------------------------------------------------
// Atomic Windows PowerShell update script builder
// ---------------------------------------------------------------------------

/// Escape a path or string as a PowerShell single-quoted literal (`'...'` with `'` doubled).
/// Rejects NUL and newline characters to make script injection impossible.
fn ps_single_quote(value: &str) -> Result<String, String> {
    if value.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err("path contains disallowed control characters".into());
    }
    Ok(format!("'{}'", value.replace('\'', "''")))
}

/// Build an atomic Windows PowerShell update script that:
/// 1. Waits cleanly for `pid` (`pdfcraft.exe`) to exit.
/// 2. Extracts the verified portable zip into a staging subfolder and re-checks binary hashes.
/// 3. Safely swaps `pdfcraft.exe`, `pdfcraft-cli.exe`, `pdfcraft-preview.dll` (handling
///    `prevhost.exe` DLL locks via `.old` rename), `BUILD-INFO.txt`, and `models\`.
/// 4. Re-registers `pdfcraft-preview.dll` (PreviewHandler + ThumbnailProvider) in HKCU if present.
/// 5. Relaunches `pdfcraft.exe` and cleans up the staging folder.
pub fn build_windows_update_script(pid: u32, zip_path: &Path, install_dir: &Path, staging_dir: &Path, sums_path: &Path) -> Result<String, String> {
    let q_zip = ps_single_quote(&zip_path.to_string_lossy())?;
    let q_install = ps_single_quote(&install_dir.to_string_lossy())?;
    let q_staging = ps_single_quote(&staging_dir.to_string_lossy())?;
    let q_sums = ps_single_quote(&sums_path.to_string_lossy())?;

    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$TargetPid = {pid}
$ZipPath = {q_zip}
$InstallDir = {q_install}
$StagingDir = {q_staging}
$SumsPath = {q_sums}
$ExtractDir = Join-Path $StagingDir 'extracted'

# 1. Wait for PdfCraft to exit cleanly (up to 120 seconds).
$deadline = (Get-Date).AddSeconds(120)
while ((Get-Date) -lt $deadline) {{
    $proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
    if (-not $proc) {{ break }}
    Start-Sleep -Milliseconds 250
}}
Start-Sleep -Milliseconds 400

# 2. Extract the already SHA-256 verified zip archive.
if (Test-Path -LiteralPath $ExtractDir) {{
    Remove-Item -LiteralPath $ExtractDir -Recurse -Force
}}
Expand-Archive -LiteralPath $ZipPath -DestinationPath $ExtractDir -Force

$srcApp = Join-Path $ExtractDir 'ferricpdf.exe'
if (-not (Test-Path -LiteralPath $srcApp)) {{
    $altApp = Join-Path $ExtractDir 'pdfcraft.exe'
    if (Test-Path -LiteralPath $altApp) {{ $srcApp = $altApp }} else {{
        throw "Extracted update archive is missing ferricpdf.exe"
    }}
}}

# Defense-in-depth: re-verify extracted binaries listed in SHA256SUMS.txt.
if (Test-Path -LiteralPath $SumsPath) {{
    foreach ($line in (Get-Content -LiteralPath $SumsPath)) {{
        $trimmed = $line.Trim()
        if (-not $trimmed -or $trimmed.StartsWith('#')) {{ continue }}
        $parts = $trimmed -split '\s+', 2
        if ($parts.Count -ne 2) {{ continue }}
        $expectedHash = $parts[0].Trim().ToLowerInvariant()
        $relName = $parts[1].Trim().TrimStart('*')
        if ($relName -in @('ferricpdf.exe', 'ferricpdf-cli.exe', 'ferricpdf-preview.dll', 'pdfcraft.exe', 'pdfcraft-cli.exe', 'pdfcraft-preview.dll')) {{
            $candidate = Join-Path $ExtractDir $relName
            if (Test-Path -LiteralPath $candidate) {{
                $actualHash = (Get-FileHash -LiteralPath $candidate -Algorithm SHA256).Hash.ToLowerInvariant()
                if ($actualHash -ne $expectedHash) {{
                    throw "SHA-256 mismatch on extracted $relName"
                }}
            }}
        }}
    }}
}}

# 3. Safely swap binaries into $InstallDir.
function Swap-Binary([string]$src, [string]$dst, [switch]$AllowRenameFallback) {{
    if (-not (Test-Path -LiteralPath $src)) {{ return $false }}
    $newTmp = "$dst.new"
    $oldBak = "$dst.old"
    if (Test-Path -LiteralPath $newTmp) {{ Remove-Item -LiteralPath $newTmp -Force -ErrorAction SilentlyContinue }}
    if (Test-Path -LiteralPath $oldBak) {{ Remove-Item -LiteralPath $oldBak -Force -ErrorAction SilentlyContinue }}
    Copy-Item -LiteralPath $src -Destination $newTmp -Force
    try {{
        if (Test-Path -LiteralPath $dst) {{
            Move-Item -LiteralPath $dst -Destination $oldBak -Force
        }}
        Move-Item -LiteralPath $newTmp -Destination $dst -Force
        if (Test-Path -LiteralPath $oldBak) {{
            Remove-Item -LiteralPath $oldBak -Force -ErrorAction SilentlyContinue
        }}
    }} catch {{
        if ($AllowRenameFallback -and (Test-Path -LiteralPath $newTmp)) {{
            Copy-Item -LiteralPath $newTmp -Destination $dst -Force
            Remove-Item -LiteralPath $newTmp -Force -ErrorAction SilentlyContinue
        }} else {{
            if ((Test-Path -LiteralPath $oldBak) -and -not (Test-Path -LiteralPath $dst)) {{
                Move-Item -LiteralPath $oldBak -Destination $dst -Force -ErrorAction SilentlyContinue
            }}
            throw
        }}
    }}
    return $true
}}

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$dstApp = Join-Path $InstallDir 'ferricpdf.exe'
$dstCli = Join-Path $InstallDir 'ferricpdf-cli.exe'
$dstPreview = Join-Path $InstallDir 'ferricpdf-preview.dll'

[void](Swap-Binary $srcApp $dstApp)
[void](Swap-Binary (Join-Path $ExtractDir 'ferricpdf-cli.exe') $dstCli)

$srcPreview = Join-Path $ExtractDir 'ferricpdf-preview.dll'
if (-not (Test-Path -LiteralPath $srcPreview)) {{
    $altPreview = Join-Path $ExtractDir 'pdfcraft-preview.dll'
    if (Test-Path -LiteralPath $altPreview) {{ $srcPreview = $altPreview }}
}}
if (-not (Test-Path -LiteralPath $srcPreview)) {{
    $altPreview = Join-Path $ExtractDir 'pdfcraft_preview.dll'
    if (Test-Path -LiteralPath $altPreview) {{ $srcPreview = $altPreview }}
}}
$previewUpdated = Swap-Binary $srcPreview $dstPreview -AllowRenameFallback

foreach ($meta in @('BUILD-INFO.txt', 'install-windows.ps1', 'LAUNCH-FERRICPDF.cmd')) {{
    $srcMeta = Join-Path $ExtractDir $meta
    if (Test-Path -LiteralPath $srcMeta) {{
        Copy-Item -LiteralPath $srcMeta -Destination (Join-Path $InstallDir $meta) -Force
    }}
}}

$srcModels = Join-Path $ExtractDir 'models'
if (Test-Path -LiteralPath $srcModels) {{
    $dstModels = Join-Path $InstallDir 'models'
    New-Item -ItemType Directory -Force -Path $dstModels | Out-Null
    Copy-Item -Path (Join-Path $srcModels '*') -Destination $dstModels -Recurse -Force
}}

# 4. Re-register ferricpdf-preview.dll COM handlers in HKCU (PreviewHandler + ThumbnailProvider).
if ($previewUpdated -and (Test-Path -LiteralPath $dstPreview)) {{
    function Set-RegString([string]$subPath, [string]$name, [string]$value) {{
        $full = Join-Path 'HKCU:\Software' $subPath
        if (-not (Test-Path -LiteralPath $full)) {{ New-Item -Path $full -Force | Out-Null }}
        if ($name -eq '') {{
            Set-Item -Path $full -Value $value
        }} else {{
            New-ItemProperty -Path $full -Name $name -Value $value -PropertyType String -Force | Out-Null
        }}
    }}
    function Set-RegDword([string]$subPath, [string]$name, [int]$value) {{
        $full = Join-Path 'HKCU:\Software' $subPath
        if (-not (Test-Path -LiteralPath $full)) {{ New-Item -Path $full -Force | Out-Null }}
        New-ItemProperty -Path $full -Name $name -Value $value -PropertyType DWord -Force | Out-Null
    }}

    Set-RegString 'Classes\CLSID\{PREVIEW_HANDLER_CLSID}' '' 'FerricPDF Previewer'
    Set-RegString 'Classes\CLSID\{PREVIEW_HANDLER_CLSID}' 'DisplayName' 'FerricPDF Previewer'
    Set-RegString 'Classes\CLSID\{PREVIEW_HANDLER_CLSID}' 'AppID' '{PREVHOST64_APPID}'
    Set-RegDword 'Classes\CLSID\{PREVIEW_HANDLER_CLSID}' 'EnablePreviewHandler' 1
    Set-RegString 'Classes\CLSID\{PREVIEW_HANDLER_CLSID}\InprocServer32' '' $dstPreview
    Set-RegString 'Classes\CLSID\{PREVIEW_HANDLER_CLSID}\InprocServer32' 'ThreadingModel' 'Apartment'
    Set-RegString 'Microsoft\Windows\CurrentVersion\PreviewHandlers' '{PREVIEW_HANDLER_CLSID}' 'FerricPDF Previewer'
    Set-RegString 'Classes\.pdf\shellex\{PREVIEW_HANDLER_SHELL_GUID}' '' '{PREVIEW_HANDLER_CLSID}'

    Set-RegString 'Classes\CLSID\{THUMBNAIL_PROVIDER_CLSID}' '' 'FerricPDF Thumbnail Provider'
    Set-RegString 'Classes\CLSID\{THUMBNAIL_PROVIDER_CLSID}\InprocServer32' '' $dstPreview
    Set-RegString 'Classes\CLSID\{THUMBNAIL_PROVIDER_CLSID}\InprocServer32' 'ThreadingModel' 'Apartment'
    Set-RegString 'Classes\.pdf\ShellEx\{THUMBNAIL_PROVIDER_SHELL_GUID}' '' '{THUMBNAIL_PROVIDER_CLSID}'

    try {{
        Add-Type -Namespace FerricPdfUpdater -Name ShellNotify -MemberDefinition '[DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, uint f, System.IntPtr a, System.IntPtr b);'
        [FerricPdfUpdater.ShellNotify]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
    }} catch {{}}
}}

# 5. Relaunch the updated FerricPDF executable and clean up staging.
Start-Process -FilePath $dstApp -WorkingDirectory $InstallDir
Remove-Item -LiteralPath $StagingDir -Recurse -Force -ErrorAction SilentlyContinue
"#
    );
    Ok(script)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("pdfcraft-updater-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn pure_rust_sha256_matches_nist_fips_180_4_vectors() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Multi-block streaming check (1,000,000 'a' bytes).
        let mut hasher = Sha256::new();
        let chunk = [b'a'; 1000];
        for _ in 0..1000 {
            hasher.update(&chunk);
        }
        assert_eq!(hex_lower(&hasher.finalize()), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    }

    #[test]
    fn parse_sha256sums_handles_valid_formats_and_rejects_malformed_lines() {
        let valid = "\
# Release checksums
ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  PdfCraft-windows-x64-portable.zip\r\n\
E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855 *./pdfcraft.exe\n";
        let entries = parse_sha256sums(valid).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0],
            ("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(), "PdfCraft-windows-x64-portable.zip".into())
        );
        assert_eq!(entries[1], ("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(), "pdfcraft.exe".into()));

        // Rejects empty, truncated hash, non-hex hash, and missing filename.
        for bad in [
            "",
            "# only comments\n",
            "deadbeef  PdfCraft-windows-x64-portable.zip\n",
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz  file.zip\n",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n",
        ] {
            assert!(parse_sha256sums(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn verify_file_sha256_accepts_match_and_deletes_on_mismatch() {
        let dir = scratch_dir("sha256");
        let zip = dir.join(WINDOWS_PORTABLE_ZIP);
        std::fs::write(&zip, b"abc").unwrap();
        let sums = format!("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  {WINDOWS_PORTABLE_ZIP}\n");
        let digest = verify_file_sha256(&zip, WINDOWS_PORTABLE_ZIP, &sums).unwrap();
        assert_eq!(digest, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(zip.exists(), "verified archive stays in staging");

        // Tamper 1 byte -> verification MUST fail and immediately delete the tampered file.
        std::fs::write(&zip, b"abd").unwrap();
        let err = verify_file_sha256(&zip, WINDOWS_PORTABLE_ZIP, &sums).unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "{err}");
        assert!(!zip.exists(), "tampered download must be deleted on mismatch");

        // Missing entry in SHA256SUMS.txt -> rejected.
        std::fs::write(&zip, b"abc").unwrap();
        let other_sums = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  other.zip\n";
        let err = verify_file_sha256(&zip, WINDOWS_PORTABLE_ZIP, other_sums).unwrap_err();
        assert!(err.contains("no entry"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gh_and_api_release_parsers_validate_urls_and_assets() {
        let repo = "TPZZ759/ferric-pdf";
        let gh_json = r#"{
            "tagName": "v1.0.0",
            "url": "https://github.com/TPZZ759/ferric-pdf/releases/tag/v1.0.0",
            "assets": [
                {"name": "FerricPDF-windows-x64-portable.zip", "url": "https://github.com/TPZZ759/ferric-pdf/releases/download/v1.0.0/FerricPDF-windows-x64-portable.zip"},
                {"name": "SHA256SUMS.txt", "url": "https://github.com/TPZZ759/ferric-pdf/releases/download/v1.0.0/SHA256SUMS.txt"}
            ]
        }"#;
        let parsed = parse_gh_release_json(gh_json, repo).unwrap();
        assert_eq!(parsed.release.version, "v1.0.0");
        assert_eq!(parsed.release.url, "https://github.com/TPZZ759/ferric-pdf/releases/tag/v1.0.0");
        assert_eq!(parsed.assets.len(), 2);
        assert_eq!(select_windows_zip_asset(&parsed.assets).map(|a| a.name.as_str()), Some(WINDOWS_PORTABLE_ZIP));

        // Untrusted redirect URL falls back to canonical releases page.
        let evil_api = r#"{"tag_name":"v1.1.0","html_url":"https://evil.example/phish","assets":[]}"#;
        let api_parsed = parse_api_release_json(evil_api, repo).unwrap();
        assert_eq!(api_parsed.release.url, releases_page_for(repo));
    }

    #[test]
    fn repo_and_build_info_validation() {
        assert!(validate_repo("TPZZ759/ferric-pdf"));
        assert!(validate_repo("org-1/repo_2.rs"));
        for bad in ["", "no-slash", "a/b/c", "../evil", "owner/..", "owner/repo;whoami", "owner/repo with space"] {
            assert!(!validate_repo(bad), "should reject {bad:?}");
        }

        let info = "Repository:   TPZZ759/ferric-pdf\nTag:          v1.0.0\n";
        assert_eq!(parse_build_info_tag(info).as_deref(), Some("v1.0.0"));
        assert_eq!(parse_build_info_tag("No tag line here"), None);

        assert!(is_allowed_download_url("https://github.com/TPZZ759/ferric-pdf/releases/download/v1.0.0/a.zip"));
        assert!(is_allowed_download_url("https://objects.githubusercontent.com/abc"));
        assert!(!is_allowed_download_url("http://github.com/insecure"));
        assert!(!is_allowed_download_url("https://evil.example/a.zip"));
    }

    #[test]
    fn windows_update_script_escapes_paths_and_includes_preview_reregistration() {
        let script = build_windows_update_script(
            4242,
            Path::new(r"C:\Temp\O'Brien $test\FerricPDF-windows-x64-portable.zip"),
            Path::new(r"C:\Users\Alice\AppData\Local\Programs\FerricPDF"),
            Path::new(r"C:\Temp\O'Brien $test"),
            Path::new(r"C:\Temp\O'Brien $test\SHA256SUMS.txt"),
        )
        .unwrap();
        assert!(script.contains("$TargetPid = 4242"));
        // Single-quoted PowerShell literal doubles apostrophe and keeps `$test` unexpanded.
        assert!(script.contains(r"'C:\Temp\O''Brien $test\FerricPDF-windows-x64-portable.zip'"));
        assert!(script.contains(PREVIEW_HANDLER_CLSID));
        assert!(script.contains(THUMBNAIL_PROVIDER_CLSID));
        assert!(script.contains("Start-Process -FilePath $dstApp"));

        // Paths containing newlines must be rejected.
        assert!(build_windows_update_script(1, Path::new("bad\npath.zip"), Path::new("C:\\ok"), Path::new("C:\\ok"), Path::new("C:\\ok")).is_err());
    }
}
