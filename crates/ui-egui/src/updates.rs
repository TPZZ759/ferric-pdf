//! Help ▸ Check for updates (issue #28): ask for the latest release and offer its download page
//! or an opt-in, SHA-256 verified 1-click install on supported desktop installs.
//!
//! The desktop app supplies how to ask ([`PdfCraftApp::update_source`]) and optionally how to
//! download, verify, and stage an update ([`PdfCraftApp::set_update_installer`]), so this crate
//! has no network or process code. Without a source (the web build, tests) the command opens the
//! releases page. It asks only when the user clicks Help ▸ Check for updates: there is never any
//! background check at startup.

use std::sync::Arc;

use egui::{Align, Color32, Layout};

use crate::{PdfCraftApp, theme, widgets};

/// Default GitHub repository (`owner/repo`) queried for PdfCraft releases.
pub const DEFAULT_REPO: &str = "TPZZ759/rust-pdf-editor";

/// Where every PdfCraft release is listed.
pub const RELEASES_PAGE: &str = "https://github.com/TPZZ759/rust-pdf-editor/releases";

/// The latest published release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Its version tag, such as `v0.2.0` or `dev-20261124-a1b2c3d4e`.
    pub version: String,
    /// Its page on [`RELEASES_PAGE`], where the downloads are.
    pub url: String,
}

impl Release {
    /// Construct a release entry.
    pub fn new(version: impl Into<String>, url: impl Into<String>) -> Self {
        Self { version: version.into(), url: url.into() }
    }

    /// The human-readable version or build tag (leading `v`/`V` trimmed for semver tags).
    pub fn display_version(&self) -> &str {
        let trimmed = self.version.trim();
        if parse_dev_tag(trimmed).is_some() { trimmed } else { trimmed.trim_start_matches(['v', 'V']) }
    }

    /// Whether this release carries a `dev-YYYYMMDD-<sha>` build tag.
    pub fn is_dev_tag(&self) -> bool {
        parse_dev_tag(&self.version).is_some()
    }
}

/// Asks for the latest release (blocking; it runs on its own thread).
pub type UpdateSource = Arc<dyn Fn() -> Result<Release, String> + Send + Sync>;

/// Downloads, verifies, and stages an update for `release` (blocking; runs on its own thread).
/// Returns a user-facing status message on success or an error description on failure.
pub type UpdateInstaller = Arc<dyn Fn(&Release) -> Result<String, String> + Send + Sync>;

/// Parsed release tag: either semantic version (`vX.Y.Z` / `dev-vX.Y.Z`) or a dated dev snapshot
/// (`dev-YYYYMMDD-<hexsha>`).
#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedTag {
    Semver(u64, u64, u64),
    DevBuild { date: u32, sha: String },
}

/// Whether release `latest` (a semver tag such as `v0.2.0` or a dated build tag such as
/// `dev-20261124-a1b2c3d4e`) is newer than `current` (e.g. `0.7.0` or an older `dev-` tag).
/// Pre-release and build suffixes on semver tags are ignored; an unrecognised tag is never newer.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_tag(latest), parse_tag(current)) {
        (Some(ParsedTag::Semver(l_maj, l_min, l_pat)), Some(ParsedTag::Semver(c_maj, c_min, c_pat))) => (l_maj, l_min, l_pat) > (c_maj, c_min, c_pat),
        (Some(ParsedTag::DevBuild { date: ld, sha: ls }), Some(ParsedTag::DevBuild { date: cd, sha: cs })) => {
            if ld != cd {
                ld > cd
            } else {
                !shas_match(&ls, &cs)
            }
        }
        // A valid dated private dev build is offered as an update over an untagged semver build,
        // and a formal semver release is offered over a dated dev build.
        (Some(ParsedTag::DevBuild { .. }), Some(ParsedTag::Semver(..))) => true,
        (Some(ParsedTag::Semver(..)), Some(ParsedTag::DevBuild { .. })) => true,
        _ => false,
    }
}

fn parse_tag(tag: &str) -> Option<ParsedTag> {
    let trimmed = tag.trim();
    if let Some((date, sha)) = parse_dev_tag(trimmed) {
        return Some(ParsedTag::DevBuild { date, sha });
    }
    let semver_candidate = strip_dev_v_prefix(trimmed).unwrap_or(trimmed);
    let (maj, min, pat) = parse_semver(semver_candidate)?;
    Some(ParsedTag::Semver(maj, min, pat))
}

/// Strips a leading `dev-` when immediately followed by a `v`/`V` semver tag (`dev-v0.8.0`).
fn strip_dev_v_prefix(tag: &str) -> Option<&str> {
    let rest = tag.get(4..)?;
    if tag.get(..4)?.eq_ignore_ascii_case("dev-") && (rest.starts_with('v') || rest.starts_with('V')) { Some(rest) } else { None }
}

/// Parses `dev-YYYYMMDD-<hexsha>` (case-insensitive `dev-`, valid calendar date, 4..=40 hex chars).
fn parse_dev_tag(tag: &str) -> Option<(u32, String)> {
    let prefix = tag.get(..4)?;
    if !prefix.eq_ignore_ascii_case("dev-") {
        return None;
    }
    let rest = tag.get(4..)?;
    let (date_str, sha_str) = rest.split_once('-')?;
    if date_str.len() != 8 || !date_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: u32 = date_str.get(0..4)?.parse().ok()?;
    let month: u32 = date_str.get(4..6)?.parse().ok()?;
    let day: u32 = date_str.get(6..8)?.parse().ok()?;
    if !(2020..=2999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let sha_trimmed = sha_str.trim();
    if !(4..=40).contains(&sha_trimmed.len()) || !sha_trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let date = year * 10_000 + month * 100 + day;
    Some((date, sha_trimmed.to_ascii_lowercase()))
}

/// Whether two lowercase hex SHAs refer to the same commit (exact or prefix match for short SHAs).
fn shas_match(a: &str, b: &str) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn parse_semver(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let core = v.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let mut next = |required: bool| match parts.next() {
        Some(p) => p.parse::<u64>().ok(),
        None if required => None,
        None => Some(0),
    };
    let version = (next(true)?, next(false)?, next(false)?);
    parts.next().is_none().then_some(version)
}

/// Where a check is.
#[derive(Default)]
pub(crate) enum Check {
    #[default]
    Idle,
    #[cfg(not(target_arch = "wasm32"))]
    Running(std::sync::mpsc::Receiver<Result<Release, String>>),
    Done(Result<Release, String>),
}

/// Where a 1-click update download/verification/staging run is.
#[derive(Default)]
pub(crate) enum InstallState {
    #[default]
    Idle,
    #[cfg(not(target_arch = "wasm32"))]
    Running(std::sync::mpsc::Receiver<Result<String, String>>),
    Done(Result<String, String>),
}

#[derive(Default)]
pub(crate) struct Updates {
    pub(crate) check: Check,
    pub(crate) install: InstallState,
    pub(crate) installer: Option<UpdateInstaller>,
    pub(crate) current_build: Option<String>,
    /// The Updates dialog is showing.
    pub(crate) open: bool,
}

impl PdfCraftApp {
    /// Register an optional 1-click desktop installer callback (download, verify SHA-256, stage).
    pub fn set_update_installer(&mut self, installer: UpdateInstaller) {
        self.updates.installer = Some(installer);
    }

    /// Set the current build tag (e.g. `dev-20261124-a1b2c3d4e` from `BUILD-INFO.txt`) used when
    /// comparing against the latest GitHub release.
    pub fn set_current_build_tag(&mut self, tag: impl Into<String>) {
        let tag = tag.into();
        let trimmed = tag.trim();
        self.updates.current_build = (!trimmed.is_empty()).then(|| trimmed.to_string());
    }

    /// The current version or dev build tag reported to the Updates dialog.
    pub fn current_version_tag(&self) -> &str {
        self.updates.current_build.as_deref().unwrap_or(env!("CARGO_PKG_VERSION"))
    }

    /// Help ▸ Check for updates: ask for the latest release and show the outcome.
    pub fn check_for_updates(&mut self) {
        let Some(source) = self.update_source.clone() else {
            self.open_url(RELEASES_PAGE);
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.updates.open = true;
            if matches!(self.updates.check, Check::Running(_)) || matches!(self.updates.install, InstallState::Running(_)) {
                return;
            }
            self.updates.install = InstallState::Idle;
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                // The receiver may be gone (the app quit): nothing to report to then.
                let _ = tx.send(source());
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
            });
            self.updates.check = Check::Running(rx);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = source;
            self.open_url(RELEASES_PAGE);
        }
    }

    /// Start downloading, verifying, and staging `release` via the configured [`UpdateInstaller`].
    pub fn install_update(&mut self, release: Release) {
        let Some(installer) = self.updates.installer.clone() else {
            self.open_url(&release.url);
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            if matches!(self.updates.install, InstallState::Running(_)) {
                return;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(installer(&release));
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
            });
            self.updates.install = InstallState::Running(rx);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = installer;
            self.open_url(&release.url);
        }
    }

    /// Pick up a finished check or installer run (each frame).
    pub(crate) fn poll_updates(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Check::Running(rx) = &self.updates.check {
                match rx.try_recv() {
                    Ok(r) => self.updates.check = Check::Done(r),
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.updates.check = Check::Done(Err("the update check stopped unexpectedly".into()));
                    }
                }
            }
            if let InstallState::Running(rx) = &self.updates.install {
                match rx.try_recv() {
                    Ok(r) => self.updates.install = InstallState::Done(r),
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.updates.install = InstallState::Done(Err("the update installer stopped unexpectedly".into()));
                    }
                }
            }
        }
    }
}

/// The Updates dialog.
pub(crate) fn dialog(app: &mut PdfCraftApp, ctx: &egui::Context) {
    if !app.updates.open {
        return;
    }
    let t = theme::Tokens::get(ctx);
    let current = app.current_version_tag().to_string();
    let has_installer = app.updates.installer.is_some();
    let mut close = false;
    let mut restart_now = false;
    let mut download_url: Option<String> = None;
    let mut start_install: Option<Release> = None;

    let modal = crate::widgets::show_modal(ctx, "updates", |ui| {
        ui.set_width(450.0);
        ui.horizontal(|ui| {
            ui.add(crate::icons::image("cloud", 22.0, t.accent));
            ui.label(egui::RichText::new(tl!("Check for updates")).font(theme::semibold(16.0)));
        });
        ui.add_space(8.0);
        let mut available_release: Option<Release> = None;
        match &app.updates.check {
            Check::Idle => {
                ui.label(tl!("No check has run yet."));
            }
            #[cfg(not(target_arch = "wasm32"))]
            Check::Running(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(tl!("Checking for a newer version…"));
                });
            }
            Check::Done(Ok(r)) if is_newer(&r.version, &current) => {
                let version = r.display_version();
                ui.label(egui::RichText::new(crate::i18n::fmt(tl!("PdfCraft {v} is available."), &[("v", version)])).strong());
                ui.label(
                    egui::RichText::new(crate::i18n::fmt(
                        tl!("You have version {c}. Download the new version from its release page."),
                        &[("c", &current)],
                    ))
                    .color(t.text_muted),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Current:").small().color(t.text_muted));
                    ui.label(egui::RichText::new(&current).small().monospace());
                    ui.label(egui::RichText::new("→ Latest:").small().color(t.text_muted));
                    ui.label(egui::RichText::new(&r.version).small().monospace().strong());
                });
                available_release = Some(r.clone());
            }
            Check::Done(Ok(r)) => {
                ui.label(crate::i18n::fmt(tl!("PdfCraft {c} is up to date."), &[("c", &current)]));
                if r.version != current {
                    ui.label(egui::RichText::new(format!("Latest release: {}", r.version)).small().color(t.text_muted));
                }
            }
            Check::Done(Err(e)) => {
                ui.label(crate::i18n::fmt(tl!("Couldn't check for updates: {e}"), &[("e", &e.to_string())]));
                ui.label(
                    egui::RichText::new(crate::i18n::fmt(
                        tl!("You have version {c}. All releases are listed at {page}."),
                        &[("c", &current), ("page", RELEASES_PAGE)],
                    ))
                    .color(t.text_muted),
                );
            }
        }

        // 1-click installer progress / outcome.
        let mut install_running = false;
        let mut install_done_ok = false;
        match &app.updates.install {
            InstallState::Idle => {}
            #[cfg(not(target_arch = "wasm32"))]
            InstallState::Running(_) => {
                install_running = true;
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Downloading, verifying SHA-256 checksum, and staging update…");
                });
            }
            InstallState::Done(Ok(msg)) => {
                install_done_ok = true;
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add(crate::icons::image("check-circle-2", 16.0, Color32::from_rgb(0x1E, 0x8E, 0x3E)));
                    ui.add(egui::Label::new(egui::RichText::new(msg).color(Color32::from_rgb(0x1E, 0x8E, 0x3E))).wrap());
                });
            }
            InstallState::Done(Err(err)) => {
                ui.add_space(10.0);
                ui.add(
                    egui::Label::new(egui::RichText::new(format!("Update install failed: {err}")).color(Color32::from_rgb(0xD1, 0x3B, 0x3B))).wrap(),
                );
            }
        }

        ui.add_space(10.0);
        ui.label(
            egui::RichText::new(tl!("Asks GitHub for the latest release. Nothing is downloaded or installed automatically."))
                .color(t.text_muted)
                .small(),
        );
        ui.add_space(12.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if install_done_ok {
                if widgets::pill_button(ui, "Restart Now", true).clicked() {
                    restart_now = true;
                    close = true;
                }
                if widgets::pill_button(ui, tl!("Close"), false).clicked() {
                    close = true;
                }
            } else if install_running {
                ui.add_enabled_ui(false, |ui| widgets::pill_button(ui, "Installing…", true));
            } else if let Some(rel) = available_release {
                if has_installer {
                    if widgets::pill_button(ui, "Download, Verify & Install Update", true).clicked() {
                        start_install = Some(rel.clone());
                    }
                    if widgets::pill_button(ui, tl!("Download"), false).clicked() {
                        download_url = Some(rel.url);
                        close = true;
                    }
                    if widgets::pill_button(ui, tl!("Later"), false).clicked() {
                        close = true;
                    }
                } else {
                    let get = widgets::pill_button(ui, tl!("Download"), true).clicked();
                    let later = widgets::pill_button(ui, tl!("Later"), false).clicked();
                    close = get || later;
                    download_url = get.then_some(rel.url);
                }
            } else if widgets::pill_button(ui, tl!("Close"), true).clicked() {
                close = true;
            }
        });
    });

    if modal.should_close() && !matches!(app.updates.install, InstallState::Running(_)) {
        close = true;
        download_url = None;
        start_install = None;
    }
    if let Some(release) = start_install {
        app.install_update(release);
    }
    if close {
        app.updates.open = false;
        if let Some(url) = download_url {
            app.open_url(&url);
        }
        if restart_now {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_tags_compare_cleanly() {
        assert!(is_newer("v0.8.0", "0.7.0"));
        assert!(is_newer("v0.7.10", "0.7.9"));
        assert!(is_newer("1", "0.9.9"));
        assert!(is_newer("dev-v0.8.0", "0.7.0"));
        assert!(!is_newer("v0.7.0", "0.7.0"));
        assert!(!is_newer("dev-v0.7.0", "0.7.0"));
        assert!(!is_newer("v0.6.9", "0.7.0"));
        assert!(!is_newer("v0.7.0-beta.1", "0.7.0"));
        assert!(!is_newer("v1.2.3.4", "0.7.0"));
        assert!(!is_newer("v99999999999999999999.0.0", "0.7.0"));
    }

    #[test]
    fn dev_dated_tags_compare_by_date_and_sha() {
        // Newer date is an update.
        assert!(is_newer("dev-20261125-a1b2c3d4e", "dev-20261124-f9e8d7c6b"));
        // Older date is not an update.
        assert!(!is_newer("dev-20261123-a1b2c3d4e", "dev-20261124-f9e8d7c6b"));
        // Same date, different commit SHA -> recognized as newer build.
        assert!(is_newer("dev-20261124-bbbbbbbbb", "dev-20261124-aaaaaaaaa"));
        // Same date, identical SHA (or short/long prefix match) -> up to date.
        assert!(!is_newer("dev-20261124-a1b2c3d4e", "dev-20261124-a1b2c3d4e"));
        assert!(!is_newer("DEV-20261124-A1B2C3D4E", "dev-20261124-a1b2c3d"));
        assert!(!is_newer("dev-20261124-a1b2c3d", "dev-20261124-a1b2c3d4e"));
    }

    #[test]
    fn dev_tags_versus_semver_and_invalid_tags() {
        // A valid dated dev release is recognized as an update over plain semver.
        assert!(is_newer("dev-20261124-a1b2c3d4e", "0.7.0"));
        // A formal semver release is offered over a dev snapshot.
        assert!(is_newer("v0.8.0", "dev-20261124-a1b2c3d4e"));
        // Unrecognised or malformed tags are never newer.
        for bad in [
            "nightly",
            "latest",
            "dev-",
            "dev-20261124",
            "dev-20261301-abcdef1",
            "dev-20261100-abcdef1",
            "dev-20261132-abcdef1",
            "dev-19990101-abcdef1",
            "dev-20261124-xyz1234",
            "dev-20261124-abc",
            "",
        ] {
            assert!(!is_newer(bad, "0.7.0"), "bad tag should not be newer than semver: {bad:?}");
            assert!(!is_newer(bad, "dev-20261124-a1b2c3d4e"), "bad tag should not be newer than dev: {bad:?}");
        }
    }

    #[test]
    fn installer_callback_runs_in_background_and_reports_outcome() {
        let mut app = PdfCraftApp::new();
        app.set_current_build_tag("dev-20261120-1111111");
        assert_eq!(app.current_version_tag(), "dev-20261120-1111111");
        app.set_update_installer(Arc::new(|rel| Ok(format!("staged {}", rel.version))));
        app.install_update(Release::new("dev-20261124-abcdef123", RELEASES_PAGE));
        for _ in 0..200 {
            app.poll_updates();
            if matches!(app.updates.install, InstallState::Done(_)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        match &app.updates.install {
            InstallState::Done(Ok(msg)) => assert_eq!(msg, "staged dev-20261124-abcdef123"),
            _ => panic!("expected InstallState::Done(Ok)"),
        }
    }

    #[test]
    fn release_display_version_preserves_dev_tags() {
        assert_eq!(Release::new("v0.8.0", RELEASES_PAGE).display_version(), "0.8.0");
        assert_eq!(Release::new("dev-20261124-a1b2c3d4e", RELEASES_PAGE).display_version(), "dev-20261124-a1b2c3d4e");
        assert!(Release::new("dev-20261124-a1b2c3d4e", RELEASES_PAGE).is_dev_tag());
        assert!(!Release::new("v0.8.0", RELEASES_PAGE).is_dev_tag());
    }
}
