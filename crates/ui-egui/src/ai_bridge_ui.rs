//! Opt-in local AI / agent bridge settings (Claude & Antigravity via MCP + loopback UI control).
//!
//! Strictly opt-in and off by default. PdfCraft has NO in-app LLM: when enabled (via Preferences
//! or `--ai-bridge`), the desktop app binds a loopback-only (`127.0.0.1`) control channel with a
//! per-session random auth token written to [`default_control_file_path`], allowing external MCP
//! clients (`pdfcraft-cli mcp --compact`) to inspect and navigate the live window.

use std::path::{Path, PathBuf};

use egui::{Color32, CornerRadius, RichText, Stroke};

use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, widgets};

/// Persisted preference file name (stored in PdfCraft's settings directory).
const PREFS_FILENAME: &str = "ai-bridge.json";

/// Canonical control file path used by `--ai-bridge` and discovered automatically by
/// `ferricpdf-cli mcp`:
/// - Windows: `%LOCALAPPDATA%\FerricPDF\control.json`
/// - Unix: `$XDG_RUNTIME_DIR/ferricpdf-control.json` (fallback: `$HOME/.ferricpdf-control.json`)
pub fn default_control_file_path() -> PathBuf {
    let local_appdata = std::env::var("LOCALAPPDATA").ok();
    let xdg_runtime = std::env::var("XDG_RUNTIME_DIR").ok();
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).ok();
    let temp = std::env::temp_dir();
    resolve_control_file_path(cfg!(windows), local_appdata.as_deref(), xdg_runtime.as_deref(), home.as_deref(), &temp)
}

/// Pure, platform-parameterized resolver behind [`default_control_file_path`].
pub fn resolve_control_file_path(
    windows: bool,
    local_appdata: Option<&str>,
    xdg_runtime_dir: Option<&str>,
    home: Option<&str>,
    temp_dir: &Path,
) -> PathBuf {
    fn non_empty(v: Option<&str>) -> Option<&str> {
        v.map(str::trim).filter(|s| !s.is_empty())
    }
    if windows {
        if let Some(dir) = non_empty(local_appdata) {
            return PathBuf::from(dir).join("FerricPDF").join("control.json");
        }
        if let Some(home) = non_empty(home) {
            return PathBuf::from(home).join("AppData").join("Local").join("FerricPDF").join("control.json");
        }
        temp_dir.join("FerricPDF").join("control.json")
    } else {
        if let Some(dir) = non_empty(xdg_runtime_dir) {
            return PathBuf::from(dir).join("ferricpdf-control.json");
        }
        if let Some(home) = non_empty(home) {
            return PathBuf::from(home).join(".ferricpdf-control.json");
        }
        temp_dir.join("ferricpdf-control.json")
    }
}

/// Whether `app` currently has an active loopback control channel attached.
pub fn is_bridge_active(app: &PdfCraftApp) -> bool {
    app.control.is_some()
}

/// Where the opt-in AI bridge preference is stored on disk (respecting portable mode).
pub fn default_prefs_file_path() -> PathBuf {
    if let Some(dir) = crate::portable::data_dir() {
        return dir.join(PREFS_FILENAME);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(dir) = eframe::storage_dir("FerricPDF") {
        return dir.join(PREFS_FILENAME);
    }
    default_control_file_path().with_file_name(PREFS_FILENAME)
}

/// Read the opt-in preference from `path`. Missing or unreadable files return `false` (strictly
/// opt-in).
pub fn load_enabled_preference(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    val.get("enabled").and_then(serde_json::Value::as_bool).unwrap_or(false)
}

/// Atomically persist the opt-in preference to `path`.
pub fn save_enabled_preference(path: &Path, enabled: bool) -> Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("couldn't create settings folder: {e}"))?;
        }
        let body = serde_json::json!({ "enabled": enabled }).to_string();
        crate::editing::write_atomically(&path.to_string_lossy(), body.as_bytes()).map_err(|e| e.to_string())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, enabled);
        Err("local AI bridge is only available in the desktop app".into())
    }
}

/// Whether the user has opted into starting the local AI agent bridge on launch.
pub fn is_enabled_preference() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        load_enabled_preference(&default_prefs_file_path())
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

/// Persist whether the local AI agent bridge should start automatically on launch.
pub fn set_enabled_preference(enabled: bool) -> Result<(), String> {
    save_enabled_preference(&default_prefs_file_path(), enabled)
}

/// Resolve the `ferricpdf-cli` binary path for the MCP config snippet: prefers a sibling
/// `ferricpdf-cli(.exe)` beside the running executable, falling back to `ferricpdf-cli`.
pub fn resolve_cli_command() -> String {
    let binaries: &[&str] = if cfg!(windows) { &["ferricpdf-cli.exe", "pdfcraft-cli.exe"] } else { &["ferricpdf-cli", "pdfcraft-cli"] };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for binary in binaries {
            let sibling = dir.join(binary);
            if sibling.is_file() {
                return sibling.to_string_lossy().into_owned();
            }
        }
    }
    "ferricpdf-cli".to_string()
}

/// Generate a ready-to-paste Claude Desktop / Claude Code / Antigravity MCP server JSON block
/// pointing to `ferricpdf-cli mcp --compact`.
pub fn mcp_config_json(cli_command: &str) -> String {
    let command = if cli_command.trim().is_empty() { "ferricpdf-cli" } else { cli_command.trim() };
    let value = serde_json::json!({
        "mcpServers": {
            "ferricpdf": {
                "command": command,
                "args": ["mcp", "--compact"]
            }
        }
    });
    serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string())
}

/// Preferences section for the opt-in local AI agent bridge (Claude & Antigravity).
pub fn preferences_section(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens, bridge_active: bool, control_path: &Path) {
    let prefs_path = default_prefs_file_path();
    preferences_section_with_prefs(ui, app, t, bridge_active, control_path, &prefs_path);
}

/// [`preferences_section`] with an explicit preference file path (used by unit tests).
pub(crate) fn preferences_section_with_prefs(
    ui: &mut egui::Ui,
    app: &mut PdfCraftApp,
    t: &Tokens,
    bridge_active: bool,
    control_path: &Path,
    prefs_path: &Path,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Local AI agent bridge").font(theme::semibold(13.0)));
        ui.add_space(6.0);
        status_badge(ui, t, bridge_active);
    });
    egui::Frame::new().fill(t.hover).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let state_id = egui::Id::new(("pdfcraft-ai-bridge-enabled", prefs_path));
        let mut enabled = ui.ctx().data_mut(|d| {
            *d.get_temp_mut_or_insert_with(state_id, || load_enabled_preference(prefs_path))
        });
        let changed = ui.add(widgets::checkbox(&mut enabled, "Enable local AI agent bridge (Claude & Antigravity)")).changed();
        if changed {
            ui.ctx().data_mut(|d| d.insert_temp(state_id, enabled));
            match save_enabled_preference(prefs_path, enabled) {
                Ok(()) => {
                    if enabled && !bridge_active {
                        app.notify("Local AI bridge enabled. Restart FerricPDF (or pass --ai-bridge) to activate on loopback.");
                    } else if !enabled && bridge_active {
                        app.notify("Local AI bridge disabled for future launches (current session remains active until closed).");
                    } else if enabled {
                        app.notify("Local AI bridge preference saved.");
                    } else {
                        app.notify("Local AI bridge turned off.");
                    }
                }
                Err(e) => {
                    app.notify(format!("Couldn't save AI bridge setting: {e}"));
                }
            }
        }
        ui.label(
            RichText::new(
                "Opt-in only. Listens exclusively on loopback (127.0.0.1) with a per-session random auth token. No built-in LLM or external cloud calls.",
            )
            .small()
            .color(t.text_muted),
        );
        if bridge_active || enabled {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Control file:").small().color(t.text_muted));
                ui.label(RichText::new(control_path.display().to_string()).small().monospace().color(t.text_muted));
            });
        }
        ui.add_space(6.0);
        if widgets::icon_pill(ui, "copy", "Copy Claude / Antigravity MCP Config", false).clicked() {
            let snippet = mcp_config_json(&resolve_cli_command());
            ui.ctx().copy_text(snippet);
            app.notify("Copied Claude / Antigravity MCP config to clipboard.");
        }
    });
}

fn status_badge(ui: &mut egui::Ui, t: &Tokens, active: bool) {
    let (label, fill, border, text_color) = if active {
        (
            "Active on loopback",
            Color32::from_rgba_unmultiplied(0x1E, 0x8E, 0x3E, 28),
            Color32::from_rgba_unmultiplied(0x1E, 0x8E, 0x3E, 110),
            if t.dark() { Color32::from_rgb(0x6D, 0xD5, 0x8C) } else { Color32::from_rgb(0x13, 0x73, 0x33) },
        )
    } else {
        ("Off", t.card, t.border, t.text_muted)
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(label).font(theme::medium(11.0)).color(text_color));
        });
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("pdfcraft-ai-bridge-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn control_file_path_matches_platform_conventions() {
        let tmp = Path::new("/tmp");
        assert_eq!(
            resolve_control_file_path(true, Some(r"C:\Users\Alice\AppData\Local"), None, Some(r"C:\Users\Alice"), tmp),
            PathBuf::from(r"C:\Users\Alice\AppData\Local").join("FerricPDF").join("control.json")
        );
        assert_eq!(
            resolve_control_file_path(true, Some(""), None, Some(r"C:\Users\Alice"), tmp),
            PathBuf::from(r"C:\Users\Alice").join("AppData").join("Local").join("FerricPDF").join("control.json")
        );
        assert_eq!(
            resolve_control_file_path(false, None, Some("/run/user/1000"), Some("/home/alice"), tmp),
            PathBuf::from("/run/user/1000").join("ferricpdf-control.json")
        );
        assert_eq!(
            resolve_control_file_path(false, None, None, Some("/home/alice"), tmp),
            PathBuf::from("/home/alice").join(".ferricpdf-control.json")
        );
    }

    #[test]
    fn mcp_config_json_is_valid_and_escapes_windows_paths() {
        let win_path = r"C:\Users\Alice\AppData\Local\Programs\FerricPDF\ferricpdf-cli.exe";
        let raw = mcp_config_json(win_path);
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("MCP config must be valid JSON");
        assert_eq!(parsed["mcpServers"]["ferricpdf"]["command"].as_str(), Some(win_path));
        let args: Vec<&str> = parsed["mcpServers"]["ferricpdf"]["args"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        assert_eq!(args, vec!["mcp", "--compact"]);

        // Empty command falls back cleanly to `ferricpdf-cli`.
        let fallback: serde_json::Value = serde_json::from_str(&mcp_config_json("   ")).unwrap();
        assert_eq!(fallback["mcpServers"]["ferricpdf"]["command"].as_str(), Some("ferricpdf-cli"));
    }

    #[test]
    fn enabled_preference_defaults_off_and_round_trips() {
        let dir = temp_dir("prefs");
        let file = dir.join("nested").join("ai-bridge.json");
        assert!(!load_enabled_preference(&file), "strictly off by default when missing");
        save_enabled_preference(&file, true).unwrap();
        assert!(load_enabled_preference(&file));
        save_enabled_preference(&file, false).unwrap();
        assert!(!load_enabled_preference(&file));
        // Corrupted file stays safely off.
        std::fs::write(&file, "{not valid json").unwrap();
        assert!(!load_enabled_preference(&file));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preferences_section_shows_status_badge_toggle_and_copy_button() {
        let dir = temp_dir("ui");
        let prefs_path = dir.join("ai-bridge.json");
        let control_path = dir.join("control.json");
        let prefs_for_ui = prefs_path.clone();
        let control_for_ui = control_path.clone();

        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        let mut fonts = false;
        let mut h = Harness::builder().with_size(egui::vec2(580.0, 260.0)).build_ui_state(
            move |ui, app: &mut PdfCraftApp| {
                if !fonts {
                    ui.ctx().set_fonts(theme::font_definitions());
                    theme::apply_spec(ui.ctx(), app.theme_spec());
                    fonts = true;
                    return;
                }
                let t = Tokens::get(ui.ctx());
                preferences_section_with_prefs(ui, app, &t, false, &control_for_ui, &prefs_for_ui);
            },
            app,
        );
        h.run();
        assert!(h.query_by_label("Off").is_some());
        assert!(h.query_by_label("Enable local AI agent bridge (Claude & Antigravity)").is_some());
        assert!(h.query_by_label("Copy Claude / Antigravity MCP Config").is_some());

        // Clicking Copy notifies the user.
        h.get_by_label("Copy Claude / Antigravity MCP Config").click();
        h.run();
        assert!(h.state().toast.as_ref().is_some_and(|(m, _)| m.contains("Copied Claude / Antigravity MCP config")));

        // Toggling the checkbox persists enabled = true to disk.
        h.get_by_label("Enable local AI agent bridge (Claude & Antigravity)").click();
        h.run();
        assert!(load_enabled_preference(&prefs_path));

        // Active badge renders when bridge_active is true.
        let control_active = control_path.clone();
        let prefs_active = prefs_path.clone();
        let mut fonts2 = false;
        let mut h_active = Harness::builder().with_size(egui::vec2(580.0, 260.0)).build_ui_state(
            move |ui, app: &mut PdfCraftApp| {
                if !fonts2 {
                    ui.ctx().set_fonts(theme::font_definitions());
                    theme::apply_spec(ui.ctx(), app.theme_spec());
                    fonts2 = true;
                    return;
                }
                let t = Tokens::get(ui.ctx());
                preferences_section_with_prefs(ui, app, &t, true, &control_active, &prefs_active);
            },
            PdfCraftApp::new(),
        );
        h_active.run();
        assert!(h_active.query_by_label("Active on loopback").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
