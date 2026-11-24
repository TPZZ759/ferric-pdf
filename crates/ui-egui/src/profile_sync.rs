//! Portable settings profile export and import for syncing preferences between machines
//! (e.g. Home PC ↔ Work PC).
//!
//! Exports only portable user preferences, themes, signatures, custom stamps, custom actions,
//! and docking layout. Machine-specific paths (`recent` files, `pinned` folders, `last_session`,
//! local `digital_ids`) are intentionally excluded so synced profiles stay spotless.

use std::fmt;

use egui::RichText;
use serde::{Deserialize, Serialize};

use crate::theme::{self, AccentColor, DarkTheme, LightTheme, ThemePreference, Tokens};
use crate::{
    MAX_AUTHOR_CHARS, Mode, PdfCraftApp, actions_ui, canvas, docking, fill_sign, i18n, motion, scroll_speed, sign_ui, stamps_ui, ui_scale, units,
    widgets,
};

/// Current portable profile schema version.
pub const PROFILE_VERSION: u32 = 1;

/// Upper bound for imported profile JSON (16 MiB) to guard against hostile inputs.
pub const MAX_PROFILE_BYTES: usize = 16 << 20;

/// Maximum custom stamps accepted from an untrusted profile.
const MAX_CUSTOM_STAMPS: usize = 256;

/// Maximum custom actions accepted from an untrusted profile.
const MAX_CUSTOM_ACTIONS: usize = 256;

/// Maximum drawn signature strokes and points accepted from an untrusted profile.
const MAX_SIG_STROKES: usize = 2_000;
const MAX_SIG_POINTS: usize = 50_000;

/// Portable view defaults (`canvas::ViewDefaults` serialized in human-readable form).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortableViewDefaults {
    /// Display mode token (`single`, `continuous`, `two-up`, `two-page`).
    pub layout: String,
    /// Continuous scrolling toggle.
    pub continuous: bool,
    /// Zoom preset or percentage (`fit-width`, `fit-page`, `125%`, …).
    pub zoom: String,
    /// Highlight existing form fields on open.
    pub highlight_fields: bool,
}

impl PortableViewDefaults {
    fn from_view_defaults(vd: canvas::ViewDefaults) -> Self {
        Self {
            layout: canvas::display_token(vd.layout, vd.continuous).to_string(),
            continuous: vd.continuous,
            zoom: vd.zoom_name(),
            highlight_fields: vd.highlight_fields,
        }
    }

    fn to_view_defaults(&self) -> Result<canvas::ViewDefaults, String> {
        let (layout, _) = canvas::parse_display_token(&self.layout)
            .ok_or_else(|| format!("invalid view_defaults.layout {:?} (expected single, continuous, two-up, or two-page)", self.layout))?;
        let base =
            canvas::ViewDefaults { layout, continuous: self.continuous, highlight_fields: self.highlight_fields, ..canvas::ViewDefaults::default() };
        base.with_zoom(&self.zoom).ok_or_else(|| format!("invalid view_defaults.zoom {:?} (expected fit-width, fit-page, or 8%..6400%)", self.zoom))
    }
}

/// Portable PdfCraft user profile (schema v1).
///
/// Machine-specific state such as recent files, pinned folders, last session paths, and local
/// digital ID paths are intentionally omitted.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PortableProfile {
    pub version: u32,
    pub exported_at: String,
    pub theme_preference: ThemePreference,
    pub light_theme: LightTheme,
    pub dark_theme: DarkTheme,
    pub accent_color: AccentColor,
    pub default_mode: Mode,
    pub view_defaults: PortableViewDefaults,
    pub units: units::Unit,
    pub scroll_speed: scroll_speed::ScrollSpeed,
    pub animation_effects: motion::AnimationEffects,
    pub language: String,
    pub ui_scale: Option<f32>,
    pub flatten_fill_sign_on_save: bool,
    pub comment_author: String,
    pub signature: Option<fill_sign::SavedSig>,
    pub initials: Option<fill_sign::SavedSig>,
    pub sign_graphic: sign_ui::SignGraphic,
    pub custom_stamps: Vec<stamps_ui::CustomStamp>,
    pub custom_actions: serde_json::Value,
    pub docking: docking::Workspace,
}

/// Summary of items imported from a [`PortableProfile`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileSummary {
    /// Count of scalar/preference settings applied (themes, view defaults, units, language, etc.).
    pub settings_applied: usize,
    pub signature_imported: bool,
    pub initials_imported: bool,
    pub custom_stamps_imported: usize,
    pub custom_actions_imported: usize,
    pub docking_imported: bool,
}

impl fmt::Display for ProfileSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = vec![format!("{} preferences", self.settings_applied)];
        if self.signature_imported {
            parts.push("signature".to_string());
        }
        if self.initials_imported {
            parts.push("initials".to_string());
        }
        if self.custom_stamps_imported > 0 {
            let noun = if self.custom_stamps_imported == 1 { "custom stamp" } else { "custom stamps" };
            parts.push(format!("{} {noun}", self.custom_stamps_imported));
        }
        if self.custom_actions_imported > 0 {
            let noun = if self.custom_actions_imported == 1 { "custom action" } else { "custom actions" };
            parts.push(format!("{} {noun}", self.custom_actions_imported));
        }
        if self.docking_imported {
            parts.push("workspace layout".to_string());
        }
        write!(f, "Imported profile ({})", parts.join(", "))
    }
}

/// Build a [`PortableProfile`] snapshot from `app`.
pub fn build_profile(app: &PdfCraftApp) -> PortableProfile {
    PortableProfile {
        version: PROFILE_VERSION,
        exported_at: utc_timestamp_now(),
        theme_preference: app.theme_preference,
        light_theme: app.light_theme,
        dark_theme: app.dark_theme,
        accent_color: app.accent_color,
        default_mode: app.default_mode,
        view_defaults: PortableViewDefaults::from_view_defaults(app.view_defaults),
        units: app.units,
        scroll_speed: app.scroll_speed,
        animation_effects: app.animation_effects,
        language: app.language.clone(),
        ui_scale: app.ui_scale,
        flatten_fill_sign_on_save: app.flatten_fill_sign_on_save,
        comment_author: app.comment_prefs.author.clone(),
        signature: app.signature.clone(),
        initials: app.initials.clone(),
        sign_graphic: app.sign_graphic.clone(),
        custom_stamps: app.custom_stamps.clone(),
        custom_actions: actions_ui::encode(&app.custom_actions),
        docking: app.docking.clone(),
    }
}

/// Serialize `app`'s portable settings to pretty-printed JSON.
///
/// Explicitly excludes machine-specific recent file paths and local pinned folder paths.
pub fn export_profile(app: &PdfCraftApp) -> String {
    let profile = build_profile(app);
    serde_json::to_string_pretty(&profile).unwrap_or_else(|_| "{}".to_string())
}

/// Validate and import a portable profile JSON string into `app`.
///
/// All fields are validated before mutating `app`, so malformed or hostile JSON leaves the
/// current settings untouched. Machine-specific `recent` files and `pinned` folders are never
/// modified.
pub fn import_profile(app: &mut PdfCraftApp, json: &str) -> Result<ProfileSummary, String> {
    if json.len() > MAX_PROFILE_BYTES {
        return Err(format!("profile exceeds maximum supported size ({} MB)", MAX_PROFILE_BYTES >> 20));
    }
    let raw: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("invalid profile JSON: {e}"))?;
    let Some(obj) = raw.as_object() else {
        return Err("profile must be a JSON object".into());
    };
    let version = obj.get("version").and_then(serde_json::Value::as_u64).ok_or("missing or invalid profile version")?;
    if version != u64::from(PROFILE_VERSION) {
        return Err(format!("unsupported profile version {version} (expected {PROFILE_VERSION})"));
    }

    let profile: PortableProfile = serde_json::from_value(raw).map_err(|e| format!("malformed profile fields: {e}"))?;

    // Validate every field before mutating `app`.
    let view_defaults = profile.view_defaults.to_view_defaults()?;
    let language = i18n::normalize_pref(&profile.language).ok_or_else(|| format!("unsupported language {:?}", profile.language))?.to_string();
    let ui_scale = match profile.ui_scale {
        None => None,
        Some(factor) => Some(ui_scale::valid(f64::from(factor)).ok_or_else(|| format!("ui_scale {factor} is out of valid range"))?),
    };
    if let Some(sig) = &profile.signature {
        validate_saved_sig(sig, "signature")?;
    }
    if let Some(init) = &profile.initials {
        validate_saved_sig(init, "initials")?;
    }
    validate_stamps(&profile.custom_stamps)?;
    let custom_actions = validate_and_decode_actions(&profile.custom_actions)?;
    profile.docking.validate().map_err(|e| format!("invalid docking layout: {e}"))?;

    // All validation passed — apply atomically to `app`.
    app.light_theme = profile.light_theme;
    app.dark_theme = profile.dark_theme;
    app.accent_color = profile.accent_color;
    app.set_theme_preference(profile.theme_preference);
    app.default_mode = profile.default_mode;
    app.view_defaults = view_defaults;
    app.units = profile.units;
    app.scroll_speed = profile.scroll_speed;
    app.animation_effects = profile.animation_effects;
    app.language = language;
    app.ui_scale = ui_scale;
    app.flatten_fill_sign_on_save = profile.flatten_fill_sign_on_save;

    let author: String = profile.comment_author.trim().chars().take(MAX_AUTHOR_CHARS).collect();
    if !author.is_empty() {
        app.comment_prefs.author = author;
    }

    let signature_imported = profile.signature.is_some();
    let initials_imported = profile.initials.is_some();
    app.signature = profile.signature;
    app.initials = profile.initials;
    app.sign_graphic = profile.sign_graphic;
    // Clear cached preview textures so the newly imported signatures render fresh.
    app.saved_signature_previews = [None, None];
    app.sign_graphic_preview = None;

    let custom_stamps_imported = profile.custom_stamps.len();
    app.custom_stamps = profile.custom_stamps;

    let custom_actions_imported = custom_actions.len();
    app.custom_actions = custom_actions;

    app.docking = profile.docking;
    app.left_open = app.docking.layout.contains(&docking::Panel::Tools);

    Ok(ProfileSummary {
        // theme_preference, light_theme, dark_theme, accent_color, default_mode, view_defaults,
        // units, scroll_speed, animation_effects, language, ui_scale, flatten_fill_sign_on_save,
        // comment_author, sign_graphic = 14 core preferences.
        settings_applied: 14,
        signature_imported,
        initials_imported,
        custom_stamps_imported,
        custom_actions_imported,
        docking_imported: true,
    })
}

fn validate_saved_sig(sig: &fill_sign::SavedSig, label: &str) -> Result<(), String> {
    match sig {
        fill_sign::SavedSig::Drawn(strokes) => {
            if strokes.len() > MAX_SIG_STROKES {
                return Err(format!("{label} has too many strokes"));
            }
            let mut total_points = 0usize;
            for stroke in strokes {
                total_points = total_points.saturating_add(stroke.len());
                if total_points > MAX_SIG_POINTS {
                    return Err(format!("{label} has too many points"));
                }
                if !stroke.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
                    return Err(format!("{label} contains non-finite coordinates"));
                }
            }
            Ok(())
        }
        fill_sign::SavedSig::Typed(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.chars().count() > MAX_AUTHOR_CHARS {
                return Err(format!("{label} typed text is empty or too long"));
            }
            Ok(())
        }
        fill_sign::SavedSig::Image(_) => Ok(()),
    }
}

fn validate_stamps(stamps: &[stamps_ui::CustomStamp]) -> Result<(), String> {
    if stamps.len() > MAX_CUSTOM_STAMPS {
        return Err(format!("profile contains too many custom stamps (max {MAX_CUSTOM_STAMPS})"));
    }
    for (idx, stamp) in stamps.iter().enumerate() {
        if stamp.name.trim().is_empty() || stamp.category.trim().is_empty() {
            return Err(format!("custom stamp #{idx} is missing a name or category"));
        }
        if stamp.data.len() > stamps_ui::MAX_STAMP_BYTES {
            return Err(format!("custom stamp {:?} exceeds size limit", stamp.name));
        }
    }
    Ok(())
}

fn validate_and_decode_actions(value: &serde_json::Value) -> Result<Vec<pdfcraft_engine::actions::Action>, String> {
    let Some(list) = value.as_array() else {
        return Err("custom_actions must be a JSON array".into());
    };
    if list.len() > MAX_CUSTOM_ACTIONS {
        return Err(format!("profile contains too many custom actions (max {MAX_CUSTOM_ACTIONS})"));
    }
    for (idx, entry) in list.iter().enumerate() {
        let name = entry.get("name").and_then(serde_json::Value::as_str).map(str::trim).unwrap_or("");
        if name.is_empty() {
            return Err(format!("custom action #{idx} is missing a name"));
        }
        let Some(steps) = entry.get("steps").and_then(serde_json::Value::as_array) else {
            return Err(format!("custom action {name:?} must contain a steps array"));
        };
        for step in steps {
            let Some(pair) = step.as_array() else {
                return Err(format!("custom action {name:?} has a malformed step"));
            };
            let Some(id) = pair.first().and_then(serde_json::Value::as_str) else {
                return Err(format!("custom action {name:?} has a step without an id"));
            };
            let arg = pair.get(1).and_then(serde_json::Value::as_str).unwrap_or("");
            if pdfcraft_engine::actions::Step::from_id(id, arg).is_none() {
                return Err(format!("custom action {name:?} references unknown step {id:?}"));
            }
        }
    }
    Ok(actions_ui::decode(value))
}

/// Format the current UTC wall-clock time as ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`).
fn utc_timestamp_now() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    #[cfg(target_arch = "wasm32")]
    let secs = (js_sys::Date::now() / 1000.0).max(0.0) as u64;
    format_unix_utc(secs)
}

/// Civil calendar date/time from Unix seconds (Howard Hinnant's algorithm, pure stdlib).
fn format_unix_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Open a Save dialog to export the user's portable settings profile JSON.
pub fn export_profile_dialog(app: &mut PdfCraftApp) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let payload = export_profile(app);
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Export PdfCraft Profile")
            .set_file_name("pdfcraft-profile.json")
            .add_filter("PdfCraft Profile", &["json"]);
        app.ask_one(crate::pickers::Ask::Save(dialog), None, move |app, path| {
            match crate::editing::write_atomically(&path.to_string_lossy(), payload.as_bytes()) {
                Ok(()) => app.notify(format!("Exported portable profile to {}", path.display())),
                Err(e) => app.notify(format!("Couldn't export profile: {e}")),
            }
        });
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        app.notify("Profile file export is available in the desktop app.");
    }
}

/// Open a File dialog to import a portable settings profile JSON.
pub fn import_profile_dialog(app: &mut PdfCraftApp) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let dialog = rfd::AsyncFileDialog::new().set_title("Import PdfCraft Profile").add_filter("PdfCraft Profile", &["json"]);
        app.ask_one(crate::pickers::Ask::File(dialog), None, move |app, path| {
            if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_PROFILE_BYTES as u64) {
                app.notify(format!("Profile file is too large (max {} MB).", MAX_PROFILE_BYTES >> 20));
                return;
            }
            match std::fs::read_to_string(&path) {
                Ok(json) => match import_profile(app, &json) {
                    Ok(summary) => app.notify(summary.to_string()),
                    Err(e) => app.notify(format!("Couldn't import profile: {e}")),
                },
                Err(e) => app.notify(format!("Couldn't read profile: {e}")),
            }
        });
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        app.notify("Profile file import is available in the desktop app.");
    }
}

/// Preferences section for exporting and importing a portable settings profile.
pub fn preferences_section(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) {
    ui.label(RichText::new("Portable settings profile").font(theme::semibold(13.0)));
    egui::Frame::new().fill(t.hover).corner_radius(egui::CornerRadius::same(6)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(
                "Transfer themes, viewer defaults, signatures, custom stamps, actions, and layout between PCs. Recent file paths and pinned local folders are never exported.",
            )
            .small()
            .color(t.text_muted),
        );
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if widgets::icon_pill(ui, "file-output", "Export Profile…", false).clicked() {
                export_profile_dialog(app);
            }
            if widgets::icon_pill(ui, "file-input", "Import Profile…", false).clicked() {
                import_profile_dialog(app);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;
    use crate::RecentFile;

    #[test]
    fn unix_utc_formatting_matches_known_dates() {
        assert_eq!(format_unix_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn round_trip_export_and_import_preserves_portable_settings() {
        let mut src = PdfCraftApp::new();
        src.set_light_theme(LightTheme::Alabaster);
        src.set_dark_theme(DarkTheme::Midnight);
        src.set_accent_color(AccentColor::Teal);
        src.set_theme_preference(ThemePreference::Dark);
        src.default_mode = Mode::Edit;
        src.view_defaults =
            canvas::ViewDefaults { layout: canvas::PageLayout::TwoUp, continuous: false, fit: canvas::Fit::None, zoom: 1.5, highlight_fields: true };
        src.units = units::Unit::Millimetres;
        src.scroll_speed = scroll_speed::ScrollSpeed::Fast;
        src.animation_effects = motion::AnimationEffects::Off;
        src.language = "de".to_string();
        src.ui_scale = Some(1.25);
        src.flatten_fill_sign_on_save = true;
        src.comment_prefs.author = "Alice Reviewer".to_string();
        src.signature = Some(fill_sign::SavedSig::Drawn(vec![vec![[0.1, 0.2], [0.8, 0.6]]]));
        src.initials = Some(fill_sign::SavedSig::Typed("AR".to_string()));
        src.sign_graphic = sign_ui::SignGraphic::FillSign;
        src.custom_stamps.push(stamps_ui::CustomStamp {
            category: "Accounting".to_string(),
            name: "Approved Stamp".to_string(),
            file: "approved.png".to_string(),
            page: 0,
            data: Arc::new(vec![1, 2, 3, 4]),
        });
        src.custom_actions.push(pdfcraft_engine::actions::Action {
            name: "Clean & Flatten".to_string(),
            description: "Remove metadata".to_string(),
            steps: vec![pdfcraft_engine::actions::Step::Sanitize],
            builtin: false,
        });
        src.docking.set_tools_on_right(true).unwrap();

        let json = export_profile(&src);
        let mut dst = PdfCraftApp::new();
        let summary = import_profile(&mut dst, &json).expect("valid exported profile imports cleanly");

        assert_eq!(summary.settings_applied, 14);
        assert!(summary.signature_imported);
        assert!(summary.initials_imported);
        assert_eq!(summary.custom_stamps_imported, 1);
        assert_eq!(summary.custom_actions_imported, 1);
        assert!(summary.docking_imported);

        assert_eq!(dst.theme_preference, ThemePreference::Dark);
        assert_eq!(dst.light_theme, LightTheme::Alabaster);
        assert_eq!(dst.dark_theme, DarkTheme::Midnight);
        assert_eq!(dst.accent_color, AccentColor::Teal);
        assert_eq!(dst.default_mode, Mode::Edit);
        assert_eq!(dst.view_defaults.layout, canvas::PageLayout::TwoUp);
        assert!(!dst.view_defaults.continuous);
        assert_eq!(dst.view_defaults.fit, canvas::Fit::None);
        assert!((dst.view_defaults.zoom - 1.5).abs() < 0.001);
        assert!(dst.view_defaults.highlight_fields);
        assert_eq!(dst.units, units::Unit::Millimetres);
        assert_eq!(dst.scroll_speed, scroll_speed::ScrollSpeed::Fast);
        assert_eq!(dst.animation_effects, motion::AnimationEffects::Off);
        assert_eq!(dst.language, "de");
        assert_eq!(dst.ui_scale, Some(1.25));
        assert!(dst.flatten_fill_sign_on_save);
        assert_eq!(dst.comment_prefs.author, "Alice Reviewer");
        assert_eq!(dst.signature, src.signature);
        assert_eq!(dst.initials, src.initials);
        assert_eq!(dst.sign_graphic, sign_ui::SignGraphic::FillSign);
        assert_eq!(dst.custom_stamps, src.custom_stamps);
        assert_eq!(dst.custom_actions.len(), 1);
        assert_eq!(dst.custom_actions[0].name, "Clean & Flatten");
        assert!(dst.docking.tools_on_right());
    }

    #[test]
    fn machine_local_recent_files_and_pinned_folders_are_stripped() {
        let mut src = PdfCraftApp::new();
        src.recent.push(RecentFile {
            name: "secret-tax-return.pdf".into(),
            path: r"C:\Users\HomePC\Documents\secret-tax-return.pdf".into(),
            pages: 5,
            size: 4096,
        });
        src.pinned.folders.push(r"C:\Users\HomePC\Desktop\PrivateInvoices".into());
        src.digital_ids.push(crate::DigitalIdEntry {
            path: r"C:\Users\HomePC\keys\cert.p12".into(),
            name: "Alice".into(),
            issuer: "CA".into(),
            email: "alice@example.com".into(),
            expires: "2030-01-01".into(),
            unusable: None,
        });

        let json = export_profile(&src);
        assert!(!json.contains("secret-tax-return.pdf"), "recent file leaked into export: {json}");
        assert!(!json.contains("PrivateInvoices"), "pinned folder leaked into export: {json}");
        assert!(!json.contains("cert.p12"), "digital id path leaked into export: {json}");
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(parsed.get("recent").is_none());
        assert!(parsed.get("pinned").is_none());
        assert!(parsed.get("pinned_folders").is_none());
        assert!(parsed.get("last_session").is_none());
        assert!(parsed.get("digital_ids").is_none());

        // Importing on Work PC preserves Work PC's existing recent files and pinned folders,
        // even if a tampered file adds `recent` or `pinned_folders` keys.
        let mut work_pc = PdfCraftApp::new();
        work_pc.recent.push(RecentFile { name: "work.pdf".into(), path: r"D:\Work\work.pdf".into(), pages: 2, size: 512 });
        work_pc.pinned.folders.push(r"D:\Work\Projects".into());
        let mut tampered: serde_json::Value = serde_json::from_str(&json).unwrap();
        tampered["recent"] = serde_json::json!([{"name": "injected.pdf", "path": "C:\\evil.pdf", "pages": 1, "size": 10}]);
        tampered["pinned_folders"] = serde_json::json!(["C:\\evil_dir"]);
        import_profile(&mut work_pc, &tampered.to_string()).unwrap();

        assert_eq!(work_pc.recent.len(), 1);
        assert_eq!(work_pc.recent[0].path, r"D:\Work\work.pdf");
        assert_eq!(work_pc.pinned.folders, vec![r"D:\Work\Projects"]);
    }

    #[test]
    fn hostile_and_malformed_json_is_rejected_without_mutating_app() {
        let mut app = PdfCraftApp::new();
        app.set_accent_color(AccentColor::Amber);
        app.language = "fr".to_string();

        let base = export_profile(&app);

        // 1. Garbage / non-object / wrong version
        for bad in ["not json", "[]", "null", "{}", r#"{"version": 2}"#, r#"{"version": 0}"#, r#"{"version": "1"}"#] {
            assert!(import_profile(&mut app, bad).is_err(), "expected rejection for {bad}");
        }

        // 2. Out-of-range ui_scale
        let mut bad_scale: serde_json::Value = serde_json::from_str(&base).unwrap();
        bad_scale["ui_scale"] = serde_json::json!(99.0);
        assert!(import_profile(&mut app, &bad_scale.to_string()).is_err());

        // 3. Unknown language
        let mut bad_lang: serde_json::Value = serde_json::from_str(&base).unwrap();
        bad_lang["language"] = serde_json::json!("klingon");
        assert!(import_profile(&mut app, &bad_lang.to_string()).is_err());

        // 4. Invalid view_defaults layout / zoom
        let mut bad_layout: serde_json::Value = serde_json::from_str(&base).unwrap();
        bad_layout["view_defaults"]["layout"] = serde_json::json!("mosaic-99");
        assert!(import_profile(&mut app, &bad_layout.to_string()).is_err());

        let mut bad_zoom: serde_json::Value = serde_json::from_str(&base).unwrap();
        bad_zoom["view_defaults"]["zoom"] = serde_json::json!("99999%");
        assert!(import_profile(&mut app, &bad_zoom.to_string()).is_err());

        // 5. Invalid docking layout (missing Canvas)
        let mut bad_dock: serde_json::Value = serde_json::from_str(&base).unwrap();
        bad_dock["docking"]["layout"]["root"] = serde_json::Value::Null;
        assert!(import_profile(&mut app, &bad_dock.to_string()).is_err());

        // 6. Malformed custom_actions
        let mut bad_actions: serde_json::Value = serde_json::from_str(&base).unwrap();
        bad_actions["custom_actions"] = serde_json::json!([{"name": "Evil", "steps": [["unknown.step", ""]]}]);
        assert!(import_profile(&mut app, &bad_actions.to_string()).is_err());

        // 7. Empty typed signature
        let mut bad_sig: serde_json::Value = serde_json::from_str(&base).unwrap();
        bad_sig["signature"] = serde_json::json!({"Typed": "   "});
        assert!(import_profile(&mut app, &bad_sig.to_string()).is_err());

        // App remained untouched after all rejected imports.
        assert_eq!(app.accent_color, AccentColor::Amber);
        assert_eq!(app.language, "fr");
    }

    #[test]
    fn preferences_section_renders_export_and_import_buttons() {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        let mut fonts = false;
        let mut h = Harness::builder().with_size(egui::vec2(560.0, 260.0)).build_ui_state(
            move |ui, app: &mut PdfCraftApp| {
                if !fonts {
                    ui.ctx().set_fonts(theme::font_definitions());
                    theme::apply_spec(ui.ctx(), app.theme_spec());
                    fonts = true;
                    return;
                }
                let t = Tokens::get(ui.ctx());
                preferences_section(ui, app, &t);
            },
            app,
        );
        h.run();
        assert!(h.query_by_label("Export Profile…").is_some());
        assert!(h.query_by_label("Import Profile…").is_some());
    }
}
