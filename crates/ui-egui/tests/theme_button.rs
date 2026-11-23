//! The title bar's theme button: a click cycles System, Light and Dark; a right-click opens the
//! menu with the appearance settings.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_ui_egui::PdfCraftApp;

fn harness() -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(|_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app
    });
    h.run_steps(6);
    h
}

fn preference(h: &Harness<'static, PdfCraftApp>) -> String {
    format!("{:?}", h.state().theme_preference)
}

#[test]
fn a_click_cycles_the_theme_and_a_right_click_opens_the_menu() {
    let mut h = harness();
    assert_eq!(preference(&h), "System", "new installs follow the system theme");
    for (label, next) in
        [("Display theme: Use system setting", "Light"), ("Display theme: Light gray", "Dark"), ("Display theme: Dark gray", "System")]
    {
        h.get_by_label(label).click();
        h.run_steps(4);
        assert_eq!(preference(&h), next);
    }
    assert!(h.query_by_label("Appearance settings…").is_none(), "a plain click opens no menu");

    h.get_by_label("Display theme: Use system setting").click_secondary();
    h.run_steps(4);
    h.get_by_label("Appearance settings…").click();
    h.run_steps(4);
    h.run_steps(10);
    assert!(h.query_by_label("Light theme").is_some(), "Preferences opens on Appearance");
}

#[test]
fn toolbar_theme_picker_switches_viewer_themes_accents_and_persists() {
    use pdfcraft_ui_egui::theme::{AccentColor, DarkTheme, LightTheme, ThemeKind, ThemePreference};

    let mut h = harness();
    h.get_by_label("Viewer theme & colours").click();
    h.run_steps(4);

    assert!(h.query_by_label("Pages stay white").is_some());
    assert!(h.query_by_label("Midnight Navy").is_some());
    assert!(h.query_by_label("Warm Alabaster").is_some());

    h.get_by_label("Midnight Navy").click();
    h.run_steps(4);
    assert_eq!(h.state().dark_theme, DarkTheme::Midnight);
    assert_eq!(h.state().theme_preference, ThemePreference::Dark);
    assert_eq!(h.state().theme, ThemeKind::Dark);

    h.get_by_label("Warm Amber").click();
    h.run_steps(4);
    assert_eq!(h.state().accent_color, AccentColor::Amber);

    if let Ok(path) = std::env::var("PDFCRAFT_THEME_PICKER_SHOT") {
        h.render().unwrap().save(path).unwrap();
    }

    h.get_by_label("Warm Alabaster").click();
    h.run_steps(4);
    assert_eq!(h.state().light_theme, LightTheme::Alabaster);
    assert_eq!(h.state().theme_preference, ThemePreference::Light);
    assert_eq!(h.state().theme, ThemeKind::Light);

    // Round-trip through persist() / restore().
    let saved = h.state().persist();
    let mut restored = PdfCraftApp::new();
    restored.restore(&saved);
    assert_eq!(restored.theme_preference, ThemePreference::Light);
    assert_eq!(restored.light_theme, LightTheme::Alabaster);
    assert_eq!(restored.dark_theme, DarkTheme::Midnight);
    assert_eq!(restored.accent_color, AccentColor::Amber);
}
