//! Preferences › Appearance: the appearance mode (follow the system, light or dark), curated
//! light and dark viewer themes (keeping PDF pages crisp white), and selectable accent colours.

use egui::{Align2, Color32, CornerRadius, Rect, RichText, Sense, Stroke, pos2, vec2};

use crate::PdfCraftApp;
use crate::theme::{self, AccentColor, DarkTheme, LightTheme, ThemeKind, ThemePreference, ThemeSpec, Tokens};
use crate::widgets;

fn mode_label(preference: ThemePreference) -> &'static str {
    match preference {
        ThemePreference::System => "Use system setting",
        ThemePreference::Light => "Light",
        ThemePreference::Dark => "Dark",
    }
}

fn mode_command(preference: ThemePreference) -> &'static str {
    match preference {
        ThemePreference::System => "view.theme.system",
        ThemePreference::Light => "view.theme.light",
        ThemePreference::Dark => "view.theme.dark",
    }
}

/// A miniature PdfCraft window in `spec`'s colours: title bar and active tab, the tool bar, the
/// page thumbnails, a crisp white PDF page on the pasteboard, and the right-hand panel.
fn preview(ui: &mut egui::Ui, spec: ThemeSpec, width: f32) {
    let p = Tokens::for_spec(spec);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 118.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, p.chrome);
    let title = Rect::from_min_size(rect.min, vec2(rect.width(), 12.0));
    painter.rect_filled(title, CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 }, p.titlebar);
    // The active tab (with accent top cap) and the theme button.
    let active_tab = Rect::from_min_size(title.min + vec2(6.0, 2.5), vec2(40.0, 9.5));
    painter.rect_filled(active_tab, CornerRadius { nw: 2, ne: 2, sw: 0, se: 0 }, p.chrome);
    painter.rect_filled(Rect::from_min_size(active_tab.min + vec2(2.0, 0.0), vec2(active_tab.width() - 4.0, 1.8)), 1.0, p.accent);
    painter.rect_filled(Rect::from_min_size(active_tab.min + vec2(5.0, 4.5), vec2(22.0, 2.0)), 1.0, p.text);
    painter.circle_filled(pos2(title.right() - 7.0, title.center().y), 2.5, p.icon);
    // The tool bar, with its first tool active in the chosen accent colour.
    let tools = Rect::from_min_size(pos2(rect.left(), title.bottom()), vec2(rect.width(), 12.0));
    painter.rect_filled(tools, 0.0, p.panel);
    for i in 0..8 {
        let c = if i == 0 { p.accent } else { p.icon };
        painter.rect_filled(Rect::from_min_size(tools.min + vec2(8.0 + i as f32 * 9.0, 3.5), vec2(5.0, 5.0)), 1.0, c);
    }
    let body = Rect::from_min_max(pos2(rect.left(), tools.bottom() + 1.0), rect.max);
    // Page thumbnails on the left, the second one selected with accent highlight.
    let rail = Rect::from_min_size(body.min, vec2((body.width() * 0.16).round(), body.height()));
    painter.rect_filled(rail, 0.0, p.panel);
    for i in 0..3 {
        let thumb = Rect::from_min_size(rail.min + vec2(rail.width() * 0.25, 6.0 + i as f32 * 26.0), vec2(rail.width() * 0.5, 20.0));
        if i == 1 {
            painter.rect_filled(thumb.expand(2.0), 2.0, p.accent_soft);
            painter.rect_stroke(thumb.expand(2.0), 2.0, Stroke::new(1.0, p.accent), egui::StrokeKind::Inside);
        }
        painter.rect_filled(thumb, 1.0, Color32::WHITE);
        painter.rect_stroke(thumb, 1.0, Stroke::new(0.5, p.border), egui::StrokeKind::Outside);
    }
    // The right-hand panel: a heading and a few rows.
    let side = Rect::from_min_max(pos2(body.right() - (body.width() * 0.22).round(), body.top()), body.max);
    painter.rect_filled(side, 0.0, p.panel);
    painter.rect_filled(Rect::from_min_size(side.min + vec2(5.0, 5.0), vec2(side.width() * 0.5, 2.5)), 1.0, p.text);
    for i in 0..4 {
        let y = side.top() + 14.0 + i as f32 * 8.0;
        let c = if i == 0 { p.accent_text } else { p.text_muted };
        painter.rect_filled(Rect::from_min_size(pos2(side.left() + 5.0, y), vec2(side.width() * 0.7, 2.0)), 1.0, c);
    }
    // The PDF page, always crisp white in both light and dark viewer themes.
    let paste = Rect::from_min_max(pos2(rail.right(), body.top()), pos2(side.left(), body.bottom()));
    painter.rect_filled(paste, 0.0, p.pasteboard);
    let page_h = paste.height() - 10.0;
    let page = Rect::from_center_size(paste.center(), vec2(page_h * 0.77, page_h));
    painter.rect_filled(page.translate(vec2(1.0, 1.0)), 1.0, p.page_shadow);
    painter.rect_filled(page, 1.0, Color32::WHITE);
    let ink = Color32::from_gray(0x60);
    painter.rect_filled(Rect::from_min_size(page.min + vec2(6.0, 7.0), vec2(page.width() * 0.5, 3.0)), 1.0, Color32::from_gray(0x30));
    for i in 0..8 {
        let w = if i % 4 == 3 { 0.45 } else { 0.8 };
        painter.rect_filled(Rect::from_min_size(page.min + vec2(6.0, 15.0 + i as f32 * 6.0), vec2(page.width() * w - 6.0, 1.5)), 0.5, ink);
    }
    painter.rect_stroke(rect, 4.0, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
}

/// Compact dual-tone swatch chip next to a theme radio option.
fn theme_chip(ui: &mut egui::Ui, t: &Tokens, colors: (Color32, Color32)) {
    let (rect, _) = ui.allocate_exact_size(vec2(18.0, 12.0), Sense::hover());
    let left = Rect::from_min_max(rect.min, pos2(rect.center().x, rect.max.y));
    let right = Rect::from_min_max(pos2(rect.center().x, rect.min.y), rect.max);
    ui.painter().rect_filled(left, CornerRadius { nw: 3, ne: 0, sw: 3, se: 0 }, colors.0);
    ui.painter().rect_filled(right, CornerRadius { nw: 0, ne: 3, sw: 0, se: 3 }, colors.1);
    ui.painter().rect_stroke(rect, CornerRadius::same(3), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
}

/// One theme card: its title, Active when it is what shows now, a live preview of the chosen
/// theme + accent colour, and radio rows for every variant.
#[allow(clippy::too_many_arguments)]
fn theme_card<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    t: &Tokens,
    title: &str,
    active: bool,
    spec: ThemeSpec,
    variants: &[T],
    selected: T,
    label: impl Fn(T) -> &'static str,
    swatch: impl Fn(T) -> (Color32, Color32),
) -> Option<T> {
    let mut picked = None;
    egui::Frame::new()
        .fill(t.card)
        .stroke(Stroke::new(if active { 1.5 } else { 1.0 }, if active { t.accent } else { t.border }))
        .corner_radius(6.0)
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).font(theme::semibold(12.5)).color(t.text));
                if active {
                    ui.label(RichText::new(tl!("Active")).color(t.accent_text).small());
                }
            });
            ui.add_space(4.0);
            preview(ui, spec, ui.available_width());
            ui.add_space(6.0);
            for &variant in variants {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    theme_chip(ui, t, swatch(variant));
                    if ui.add(widgets::radio(variant == selected, label(variant))).clicked() {
                        picked = Some(variant);
                    }
                });
            }
        });
    picked
}

/// Clickable accent colour pill in Preferences ▸ Appearance.
fn accent_pill(ui: &mut egui::Ui, t: &Tokens, accent: AccentColor, active: bool) -> egui::Response {
    let label = accent.label();
    let font = if active { theme::semibold(12.0) } else { theme::regular(12.0) };
    let text_w = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), font.clone(), t.text).size().x);
    let (rect, resp) = ui.allocate_exact_size(vec2(text_w + 34.0, 28.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, label));
    let press = theme::Press::track(ui, &resp);
    press.wash(ui, rect, 14, active);
    let border = if active { t.accent } else { t.border };
    ui.painter().rect_stroke(rect, CornerRadius::same(14), Stroke::new(if active { 1.5 } else { 1.0 }, border), egui::StrokeKind::Inside);
    let body = rect.translate(press.offset());
    let dot = pos2(body.left() + 13.0, body.center().y);
    ui.painter().circle_filled(dot, 6.0, accent.swatch());
    if active {
        ui.painter().circle_filled(dot, 2.2, Color32::WHITE);
    }
    let text_color = if active { t.accent_text } else { t.text };
    ui.painter().text(pos2(body.left() + 24.0, body.center().y), Align2::LEFT_CENTER, label, font, text_color);
    theme::hand(resp)
}

/// The Appearance section of Preferences.
pub fn preferences_section(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) {
    ui.label(RichText::new(tl!("Appearance")).font(theme::semibold(13.0)));
    ui.horizontal(|ui| {
        ui.label(tl!("Appearance mode"));
        egui::ComboBox::from_id_salt("appearance-mode").selected_text(tl!(mode_label(app.theme_preference))).show_ui(ui, |ui| {
            for preference in [ThemePreference::System, ThemePreference::Light, ThemePreference::Dark] {
                if ui.selectable_label(app.theme_preference == preference, tl!(mode_label(preference))).clicked() {
                    app.execute(mode_command(preference));
                    ui.close();
                }
            }
        });
    });
    ui.label(RichText::new("Viewer chrome themes and accent colours keep PDF pages crisp white.").small().color(t.text_muted));
    ui.add_space(4.0);
    let light_active = app.theme == ThemeKind::Light;
    let light_spec = ThemeSpec { kind: ThemeKind::Light, light: app.light_theme, dark: app.dark_theme, accent: app.accent_color };
    let dark_spec = ThemeSpec { kind: ThemeKind::Dark, light: app.light_theme, dark: app.dark_theme, accent: app.accent_color };
    let mut picked_light = None;
    let mut picked_dark = None;
    ui.columns(2, |cols| {
        let [light, dark] = cols else { return };
        picked_light = theme_card(
            light,
            t,
            tl!("Light theme"),
            light_active,
            light_spec,
            &LightTheme::ALL,
            app.light_theme,
            LightTheme::label,
            LightTheme::swatch,
        );
        picked_dark =
            theme_card(dark, t, tl!("Dark theme"), !light_active, dark_spec, &DarkTheme::ALL, app.dark_theme, DarkTheme::label, DarkTheme::swatch);
    });
    if let Some(light) = picked_light {
        app.set_light_theme(light);
        if app.theme != ThemeKind::Light {
            app.set_theme_preference(ThemePreference::Light);
        }
    }
    if let Some(dark) = picked_dark {
        app.set_dark_theme(dark);
        if app.theme != ThemeKind::Dark {
            app.set_theme_preference(ThemePreference::Dark);
        }
    }
    ui.add_space(8.0);
    ui.label(RichText::new("Accent colour").font(theme::semibold(12.5)).color(t.text));
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for accent in AccentColor::ALL {
            if accent_pill(ui, t, accent, app.accent_color == accent).clicked() {
                app.set_accent_color(accent);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;

    /// The mode, viewer theme variants, and accent colour are chosen in Preferences and both
    /// theme cards show with the active one marked.
    #[test]
    fn preferences_choose_the_appearance_mode_and_show_both_themes() {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        let mut fonts = false;
        let mut h = Harness::builder().with_size(egui::vec2(640.0, 480.0)).build_ui_state(
            move |ui, app: &mut PdfCraftApp| {
                // The app's fonts (the semibold headings) take effect from the next frame.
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
        assert!(h.query_by_label("Light theme").is_some() && h.query_by_label("Dark theme").is_some());
        assert!(h.query_by_label("Porcelain Slate").is_some() && h.query_by_label("Midnight Navy").is_some());
        assert!(h.query_by_label("Emerald Teal").is_some());
        assert_eq!(h.query_all_by_label("Active").count(), 1);
        if let Ok(path) = std::env::var("PDFCRAFT_APPEARANCE_SHOT") {
            h.render().unwrap().save(path).unwrap();
        }

        // Clicking a dark theme variant selects it and switches to Dark mode.
        h.get_by_label("Midnight Navy").click();
        h.run();
        assert_eq!(h.state().dark_theme, DarkTheme::Midnight);
        assert_eq!(h.state().theme_preference, ThemePreference::Dark);

        // Clicking an accent colour pill updates the viewer accent colour live.
        h.get_by_label("Emerald Teal").click();
        h.run();
        assert_eq!(h.state().accent_color, AccentColor::Teal);

        // Clicking a light theme variant selects it and switches to Light mode.
        h.get_by_label("Warm Alabaster").click();
        h.run();
        assert_eq!(h.state().light_theme, LightTheme::Alabaster);
        assert_eq!(h.state().theme_preference, ThemePreference::Light);

        let combo = egui::accesskit::Role::ComboBox;
        h.get_by_role(combo).click();
        h.run();
        h.get_by_label("Dark").click();
        h.run();
        assert_eq!(h.state().theme_preference, ThemePreference::Dark);
        h.get_by_role(combo).click();
        h.run();
        h.get_by_label("Use system setting").click();
        h.run();
        assert_eq!(h.state().theme_preference, ThemePreference::System);
    }
}
