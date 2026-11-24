//! Window chrome: tab strip (with the integrated macOS title bar), mode bar, right rail.

use egui::{Align, Align2, Color32, CornerRadius, Layout, Rect, Sense, Stroke, vec2};
use pdfcraft_engine::catalog;

use crate::canvas::{DocView, Fit, PageLayout};
use crate::theme::{self, AccentColor, DarkTheme, LightTheme, ThemeKind, ThemePreference, ThemeSpec, Tokens};
use crate::{Dialog, LeftPanel, Mode, PdfCraftApp, PropsTab, RightPanel, icons, panels::human_size, widgets};

/// Height of the tab strip when it doubles as the macOS title bar (#789). AppKit draws the traffic
/// lights itself, centred in the standard 28 pt title-bar band at the top of the window, and moving
/// them takes AppKit calls the workspace forbids (`unsafe`). So on macOS the strip is that band:
/// the lights sit vertically centred in it, and the controls beside them shrink to fit, as in
/// WordCraft (storytold/wordcraft#255).
pub const MAC_TITLE_BAR: f32 = 28.0;
/// The traffic lights as AppKit lays them out: button diameter, centre-to-centre pitch and the
/// first button's left edge (8–10 pt depending on the macOS version; the larger value keeps the
/// gap after them from shrinking).
const MAC_LIGHT: f32 = 12.0;
const MAC_LIGHT_PITCH: f32 = 20.0;
const MAC_LIGHTS_LEFT: f32 = 10.0;
/// Where the strip's content starts to the right of the traffic lights: the end of the three
/// lights plus the same gap the lights keep from the top of the window.
pub const MAC_CONTENT_LEFT: f32 = MAC_LIGHTS_LEFT + 2.0 * MAC_LIGHT_PITCH + MAC_LIGHT + (MAC_TITLE_BAR - MAC_LIGHT) / 2.0;
/// The strip and its controls everywhere else.
const TAB_STRIP: f32 = 38.0;
const TAB_HEIGHT: f32 = 30.0;
const STRIP_BUTTON: f32 = 28.0;

pub fn tab_strip(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    // macOS: the strip is the 28 pt title bar, so the traffic lights are centred in it; tabs and
    // buttons shrink to keep a margin above and below.
    let mac = cfg!(target_os = "macos") && app.integrated_titlebar;
    let left = if mac { MAC_CONTENT_LEFT as i8 } else { 8 };
    let (tab_h, button) = if mac { (MAC_TITLE_BAR - 2.0, 24.0) } else { (TAB_HEIGHT, STRIP_BUTTON) };
    egui::Panel::top("tab_strip")
        .exact_size(if mac { MAC_TITLE_BAR } else { TAB_STRIP })
        .frame(egui::Frame::NONE.fill(t.titlebar).inner_margin(egui::Margin { left, right: 10, top: 0, bottom: 0 }))
        .show(ui, |ui| {
            let full = ui.max_rect();
            let drag = ui.interact(full, ui.id().with("titledrag"), Sense::click_and_drag());
            if drag.drag_started() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if drag.double_clicked() {
                let max = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
            }
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if icons::button(ui, "house", button, app.active.is_none() && !app.combine_showing(), tl!("Home")).clicked() {
                    app.active = None;
                    app.combine_tab.focused = false;
                }
                // Keep the three right-side utility icon buttons (Settings, Shortcuts, Theme) and gaps outside scrolling tabs.
                let controls_width = 3.0 * button + 24.0;
                // Open stays in sight after the tabs: its icon, text and padding, and the gaps around it.
                let open_width = ui.fonts_mut(|f| f.layout_no_wrap(tl!("Open").into(), theme::medium(13.0), t.text).size().x) + 38.0 + 12.0;
                let mut tabs_width = (ui.available_width() - controls_width - open_width).max(0.0);
                // Tabs shrink to share the strip (names end in "…") and scroll only once they reach
                // their narrowest; then arrows either side say so and step through them.
                let mut natural: Vec<f32> = Vec::with_capacity(app.views.len() + 1);
                for v in &app.views {
                    if let Some(doc) = app.session.get(v.id) {
                        natural.push(tab_natural_width(ui, &t, &doc.display_name()));
                    }
                }
                if app.combine_tab.open {
                    natural.push(tab_natural_width(ui, &t, tl!("Combine files")));
                }
                let gap = ui.spacing().item_spacing.x;
                let overflow = tabs_overflow(&natural, tabs_width, gap, TAB_MIN_WIDTH);
                if overflow {
                    tabs_width = (tabs_width - 2.0 * (TAB_ARROW + gap)).max(0.0);
                }
                let cap = tab_cap(&natural, tabs_width, gap, TAB_MIN_WIDTH);
                // Where the tabs were scrolled to last frame, and how far they can go.
                let scroll_id = ui.id().with("tab_scroll");
                let (offset, max_offset) = ui.data(|d| d.get_temp::<(f32, f32)>(scroll_id)).unwrap_or((0.0, 0.0));
                let mut scroll_to = None;
                if overflow && arrow(ui, "chevron-left", offset > 0.5, tl!("Scroll tabs left")) {
                    scroll_to = Some((offset - (TAB_MIN_WIDTH + gap)).max(0.0));
                }
                let state = (app.active, app.views.len(), app.combine_showing());
                let changed = ui.data_mut(|data| {
                    let id = ui.id().with("active_tab");
                    let changed = data.get_temp::<(Option<usize>, usize, bool)>(id) != Some(state);
                    data.insert_temp(id, state);
                    changed
                });
                let mut action = None;
                let mut close = None;
                ui.scope(|ui| {
                    ui.style_mut().always_scroll_the_only_direction = true;
                    let mut area = egui::ScrollArea::horizontal().id_salt("document_tabs").max_width(tabs_width).auto_shrink([true, true]);
                    if let Some(x) = ui.data_mut(|d| d.remove_temp::<f32>(scroll_id.with("to"))) {
                        area = area.horizontal_scroll_offset(x);
                    }
                    let out = area.show(ui, |ui| {
                        ui.horizontal_centered(|ui| {
                            for i in 0..app.views.len() {
                                let Some(doc) = app.session.get(app.views[i].id) else { continue };
                                let (name, dirty) = (doc.display_name(), doc.dirty);
                                // A tab showing the document's title names its file on hover.
                                let file = (name != doc.name).then_some(doc.name.as_str());
                                let response = tab(
                                    ui,
                                    ui.id().with(("document-tab", app.views[i].id)),
                                    &t,
                                    "file-text",
                                    &name,
                                    file,
                                    dirty,
                                    app.active == Some(i),
                                    &mut close,
                                    i,
                                    cap,
                                    tab_h,
                                );
                                if changed && app.active == Some(i) && !app.combine_showing() {
                                    response.scroll_to_me(Some(Align::Center));
                                }
                                let id = app.views[i].id;
                                if app.page_drag.is_dragging() {
                                    app.page_drag.hover_tab(id, &name, response.rect, ui, &t);
                                }
                                let reveal = cfg!(not(target_arch = "wasm32")) && doc.path.is_some();
                                response.context_menu(|ui| {
                                    if ui.button(tl!("Close Tab")).clicked() {
                                        action = Some(crate::tab_context::Action::Close(id));
                                        ui.close();
                                    }
                                    if ui.add_enabled(!app.closed_tabs.is_empty(), egui::Button::new(tl!("Reopen Closed Tab"))).clicked() {
                                        action = Some(crate::tab_context::Action::Reopen);
                                        ui.close();
                                    }
                                    let label = if cfg!(target_os = "macos") { tl!("Reveal in Finder") } else { tl!("Reveal in File Explorer") };
                                    if ui.add_enabled(reveal, egui::Button::new(label)).clicked() {
                                        action = Some(crate::tab_context::Action::Reveal(id));
                                        ui.close();
                                    }
                                    ui.separator();
                                    if ui.button("Open in Split View").clicked() {
                                        action = Some(crate::tab_context::Action::OpenInSplit(id));
                                        ui.close();
                                    }
                                    if ui.add_enabled(cfg!(not(target_arch = "wasm32")), egui::Button::new("Open in New Window")).clicked() {
                                        action = Some(crate::tab_context::Action::OpenInNewWindow(id));
                                        ui.close();
                                    }
                                });
                                if response.clicked() {
                                    app.active = Some(i);
                                }
                            }
                            if let Some(i) = close
                                && let Some(view) = app.views.get(i)
                            {
                                action.get_or_insert(crate::tab_context::Action::Close(view.id));
                            }
                            if let Some(action) = action {
                                app.tab_action(action);
                            }
                            if app.combine_tab.open {
                                // After the document tabs; its index can't clash with theirs.
                                let mut close = None;
                                let response = tab(
                                    ui,
                                    ui.id().with("combine-tab"),
                                    &t,
                                    "files",
                                    tl!("Combine files"),
                                    None,
                                    false,
                                    app.combine_showing(),
                                    &mut close,
                                    usize::MAX,
                                    cap,
                                    tab_h,
                                );
                                if changed && app.combine_showing() {
                                    response.scroll_to_me(Some(Align::Center));
                                }
                                if response.clicked() {
                                    app.open_combine_tab();
                                }
                                if close.is_some() {
                                    app.close_combine_tab();
                                }
                            }
                        });
                    });
                    let max = (out.content_size.x - out.inner_rect.width()).max(0.0);
                    ui.data_mut(|d| d.insert_temp(scroll_id, (out.state.offset.x, max)));
                });
                if overflow && arrow(ui, "chevron-right", offset < max_offset - 0.5, tl!("Scroll tabs right")) {
                    scroll_to = Some((offset + TAB_MIN_WIDTH + gap).min(max_offset));
                }
                if let Some(x) = scroll_to {
                    ui.data_mut(|d| d.insert_temp(scroll_id.with("to"), x));
                    ui.ctx().request_repaint();
                }
                ui.add_space(4.0);
                let tip = crate::commands::command_tip(ui.ctx(), tl!("Open a PDF ({key})"), "file.open");
                if widgets::ghost_button_sized(ui, "plus", tl!("Open"), tab_h).on_hover_text(tip).clicked() {
                    app.open_dialog();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (icon, label) = match app.theme_preference {
                        ThemePreference::System => ("monitor", tl!("Use system setting")),
                        ThemePreference::Light => ("sun", tl!("Light gray")),
                        ThemePreference::Dark => ("moon", tl!("Dark gray")),
                    };
                    let tip = format!("{}: {label}", tl!("Display theme"));
                    let response = icons::button(ui, icon, button, false, &tip);
                    // A click cycles System, Light, Dark; a right-click opens the menu.
                    if response.clicked() {
                        app.execute(match app.theme_preference {
                            ThemePreference::System => "view.theme.light",
                            ThemePreference::Light => "view.theme.dark",
                            ThemePreference::Dark => "view.theme.system",
                        });
                    }
                    egui::Popup::context_menu(&response)
                        .id(response.id.with("theme_menu"))
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| appearance_menu(app, ui));
                    if icons::button(ui, "circle-help", button, false, tl!("Keyboard shortcuts")).clicked() {
                        app.dialog = Some(Dialog::Shortcuts);
                    }
                    if icons::button(ui, "settings", button, app.dialog == Some(Dialog::Preferences), tl!("Settings")).clicked() {
                        app.dialog = Some(Dialog::Preferences);
                    }
                });
            });
        });
}

/// Menu ▸ View ▸ Display theme: full live viewer theme & accent colour picker.
fn theme_menu(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    viewer_theme_picker(app, ui);
}

/// The right-click menu on the title bar's theme button.
fn appearance_menu(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    viewer_theme_picker(app, ui);
}

/// Compact pill trigger in the executive toolbar for the Sign & Send vault popover
/// (signatures, initials, quick office stamps, flatten & email handoff).
fn sign_and_send_button(ui: &mut egui::Ui, t: &Tokens) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(46.0, 30.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Sign & Send"));
    let press = theme::Press::track(ui, &resp);
    let fill = if ui.is_enabled() { press.fill(t.panel, t.hover, t.pressed) } else { t.panel.gamma_multiply(0.6) };
    ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
    ui.painter().rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
    let body = rect.translate(press.offset());
    let icon_color = if ui.is_enabled() { t.icon } else { t.text_faint };
    let chev_color = if ui.is_enabled() { t.text_muted } else { t.text_faint };
    icons::paint(ui, Rect::from_min_size(body.min + vec2(8.0, 7.0), vec2(16.0, 16.0)), "signature", 15.0, icon_color);
    icons::paint(ui, Rect::from_min_size(body.min + vec2(27.0, 9.0), vec2(12.0, 12.0)), "chevron-down", 12.0, chev_color);
    theme::hand(resp).on_hover_text("Signatures, stamps & email")
}

/// Compact pill trigger in the executive toolbar showing the palette icon, active theme/accent
/// swatch, and chevron. Always enabled (including on the Home screen).
fn theme_picker_button(ui: &mut egui::Ui, app: &PdfCraftApp, t: &Tokens) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(60.0, 30.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Viewer theme & colours"));
    let press = theme::Press::track(ui, &resp);
    let fill = press.fill(t.panel, t.hover, t.pressed);
    ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
    ui.painter().rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
    let body = rect.translate(press.offset());
    icons::paint(ui, Rect::from_min_size(body.min + vec2(7.0, 7.0), vec2(16.0, 16.0)), "palette", 15.0, t.icon);
    let dot_center = egui::pos2(body.left() + 33.0, body.center().y);
    ui.painter().circle_filled(dot_center, 5.5, app.accent_color.swatch());
    ui.painter().circle_stroke(dot_center, 5.5, Stroke::new(1.0, t.border));
    icons::paint(ui, Rect::from_min_size(body.min + vec2(43.0, 9.0), vec2(12.0, 12.0)), "chevron-down", 12.0, t.text_muted);
    let active_name = match app.theme {
        ThemeKind::Dark => app.dark_theme.label(),
        ThemeKind::Light => app.light_theme.label(),
    };
    theme::hand(resp).on_hover_text(format!("Viewer theme & colours ({active_name} · {})", app.accent_color.label()))
}

/// Miniature 26×18 viewer swatch showing the theme's pasteboard, title bar, sidebar, and a crisp
/// white PDF page inside.
fn paint_theme_swatch(ui: &egui::Ui, rect: Rect, spec: ThemeSpec, t: &Tokens) {
    let p = Tokens::for_spec(spec);
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(4), p.pasteboard);
    let top = Rect::from_min_size(rect.min, vec2(rect.width(), 4.5));
    painter.rect_filled(top, CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 }, p.titlebar);
    // Active accent tab pip in the title bar.
    painter.rect_filled(Rect::from_min_size(rect.min + vec2(3.0, 1.5), vec2(7.0, 2.0)), CornerRadius::same(1), p.accent);
    // Sidebar rail.
    let rail = Rect::from_min_size(egui::pos2(rect.left(), top.bottom()), vec2(5.5, rect.height() - top.height()));
    painter.rect_filled(rail, CornerRadius { nw: 0, ne: 0, sw: 4, se: 0 }, p.panel);
    // Crisp white PDF page in the pasteboard.
    let page_area = Rect::from_min_max(egui::pos2(rail.right(), top.bottom()), rect.max);
    let page = Rect::from_center_size(page_area.center(), vec2(8.5, 9.5));
    painter.rect_filled(page, CornerRadius::same(1), Color32::WHITE);
    painter.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
}

/// Full-width clickable theme row with live miniature preview swatch and active checkmark.
fn theme_row(ui: &mut egui::Ui, t: &Tokens, spec: ThemeSpec, label: &str, active: bool, staged: bool) -> egui::Response {
    let w = ui.available_width().max(240.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 28.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), active, label));
    let press = theme::Press::track(ui, &resp);
    press.wash(ui, rect, 6, active);
    if active {
        ui.painter().rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, t.accent.gamma_multiply(0.45)), egui::StrokeKind::Inside);
    }
    let body = rect.translate(press.offset());
    let swatch = Rect::from_min_size(body.min + vec2(6.0, 5.0), vec2(26.0, 18.0));
    paint_theme_swatch(ui, swatch, spec, t);
    let font = if active { theme::semibold(12.5) } else { theme::regular(12.5) };
    let color = if active { t.accent_text } else { t.text };
    ui.painter().text(egui::pos2(swatch.right() + 9.0, body.center().y), Align2::LEFT_CENTER, label, font, color);
    if active {
        let chk = Rect::from_center_size(egui::pos2(body.right() - 14.0, body.center().y), vec2(14.0, 14.0));
        icons::paint(ui, chk, "check", 14.0, t.accent_text);
    } else if staged {
        ui.painter().circle_filled(egui::pos2(body.right() - 14.0, body.center().y), 3.0, t.text_faint);
    }
    theme::hand(resp)
}

/// Live viewer theme & accent colour popover shared by the toolbar palette button, the title-bar
/// right-click menu, and Menu ▸ View ▸ Display theme.
pub(crate) fn viewer_theme_picker(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    ui.set_min_width(272.0);
    ui.set_max_width(272.0);
    ui.spacing_mut().item_spacing.y = 3.0;

    // Header row with explicit reassurance that PDF pages stay white.
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Viewer theme").font(theme::semibold(12.5)).color(t.text));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(egui::RichText::new("Pages stay white").font(theme::regular(10.5)).color(t.text_muted));
        });
    });
    ui.add_space(3.0);

    // Segmented mode bar: System | Light | Dark.
    egui::Frame::NONE
        .fill(t.pasteboard)
        .stroke(Stroke::new(1.0, t.divider))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            ui.columns(3, |cols| {
                let modes = [
                    (ThemePreference::System, "view.theme.system", "System"),
                    (ThemePreference::Light, "view.theme.light", "Light"),
                    (ThemePreference::Dark, "view.theme.dark", "Dark"),
                ];
                for (col, (pref, cmd, label)) in cols.iter_mut().zip(modes) {
                    let selected = app.theme_preference == pref;
                    let w = col.available_width();
                    let (rect, resp) = col.allocate_exact_size(vec2(w, 24.0), Sense::click());
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, label));
                    let fill = if selected {
                        t.selected
                    } else if resp.hovered() {
                        t.hover
                    } else {
                        Color32::TRANSPARENT
                    };
                    if fill.a() > 0 {
                        col.painter().rect_filled(rect, CornerRadius::same(5), fill);
                    }
                    if selected {
                        col.painter().rect_stroke(
                            rect,
                            CornerRadius::same(5),
                            Stroke::new(1.0, t.accent.gamma_multiply(0.55)),
                            egui::StrokeKind::Inside,
                        );
                    }
                    let font = if selected { theme::semibold(11.5) } else { theme::medium(11.5) };
                    let color = if selected { t.accent_text } else { t.text_muted };
                    col.painter().text(rect.center(), Align2::CENTER_CENTER, label, font, color);
                    if theme::hand(resp).clicked() {
                        app.execute(cmd);
                    }
                }
            });
        });

    ui.add_space(6.0);
    ui.label(egui::RichText::new("Dark themes").font(theme::medium(11.0)).color(t.text_muted));
    for dark in DarkTheme::ALL {
        let spec = ThemeSpec { kind: ThemeKind::Dark, light: app.light_theme, dark, accent: app.accent_color };
        let active = app.theme == ThemeKind::Dark && app.dark_theme == dark;
        let staged = app.theme != ThemeKind::Dark && app.dark_theme == dark;
        if theme_row(ui, &t, spec, dark.label(), active, staged).clicked() {
            app.set_dark_theme(dark);
            if app.theme != ThemeKind::Dark {
                app.set_theme_preference(ThemePreference::Dark);
            }
        }
    }

    ui.add_space(5.0);
    ui.label(egui::RichText::new("Light themes").font(theme::medium(11.0)).color(t.text_muted));
    for light in LightTheme::ALL {
        let spec = ThemeSpec { kind: ThemeKind::Light, light, dark: app.dark_theme, accent: app.accent_color };
        let active = app.theme == ThemeKind::Light && app.light_theme == light;
        let staged = app.theme != ThemeKind::Light && app.light_theme == light;
        if theme_row(ui, &t, spec, light.label(), active, staged).clicked() {
            app.set_light_theme(light);
            if app.theme != ThemeKind::Light {
                app.set_theme_preference(ThemePreference::Light);
            }
        }
    }

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Accent colour").font(theme::medium(11.0)).color(t.text_muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(egui::RichText::new(app.accent_color.label()).font(theme::medium(11.0)).color(t.accent_text));
        });
    });
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let n = AccentColor::ALL.len() as f32;
        let gap = ((ui.available_width() - n * 28.0) / (n - 1.0)).clamp(4.0, 14.0);
        ui.spacing_mut().item_spacing.x = gap;
        for accent in AccentColor::ALL {
            let active = app.accent_color == accent;
            let (rect, resp) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, accent.label()));
            let center = rect.center();
            let fill = accent.swatch();
            if active {
                ui.painter().circle_stroke(center, 12.5, Stroke::new(2.0, t.text));
            } else if resp.hovered() {
                ui.painter().circle_stroke(center, 12.5, Stroke::new(1.5, fill.gamma_multiply(0.75)));
            }
            ui.painter().circle_filled(center, 9.5, fill);
            if active {
                icons::paint(ui, Rect::from_center_size(center, vec2(11.0, 11.0)), "check", 11.0, Color32::WHITE);
            }
            if theme::hand(resp).on_hover_text(accent.label()).clicked() {
                app.set_accent_color(accent);
            }
        }
    });

    ui.add_space(4.0);
    ui.separator();
    if ui.button(tl!("Appearance settings…")).clicked() {
        app.dialog = Some(Dialog::Preferences);
        ui.close();
    }
}

/// A tab's chrome around its name: the icon on the left, the close button on the right.
const TAB_CHROME: f32 = 64.0;
/// The narrowest a tab shrinks to before the strip scrolls: room for most of a name.
const TAB_MIN_WIDTH: f32 = 180.0;
/// The arrows either side of tabs that don't fit.
const TAB_ARROW: f32 = 24.0;

/// Whether tabs of `natural` widths, `gap` apart, are wider than `budget` even at `min` each.
fn tabs_overflow(natural: &[f32], budget: f32, gap: f32, min: f32) -> bool {
    let narrowest: f32 = natural.iter().map(|w| w.min(min)).sum();
    narrowest + gap * natural.len().saturating_sub(1) as f32 > budget
}

/// A scroll arrow beside the tabs; dimmed (and inert) at its end. True when clicked.
fn arrow(ui: &mut egui::Ui, icon: &str, enabled: bool, tip: &str) -> bool {
    ui.add_enabled_ui(enabled, |ui| icons::button(ui, icon, TAB_ARROW, false, tip)).inner.clicked()
}

/// A tab name, at most 28 characters (longer names end in "…").
fn tab_name(name: &str) -> String {
    if name.chars().count() > 28 { format!("{}…", name.chars().take(27).collect::<String>()) } else { name.to_string() }
}

/// The width a tab takes when nothing has to shrink.
fn tab_natural_width(ui: &egui::Ui, t: &Tokens, name: &str) -> f32 {
    let label = crate::bidi::visual(&tab_name(name)).into_owned();
    ui.fonts_mut(|f| f.layout_no_wrap(label, theme::regular(13.0), t.text).size().x) + TAB_CHROME
}

/// The widest any tab may be so that tabs of `natural` widths, `gap` apart, fit in `budget`:
/// narrow tabs keep their width and the rest share what is left equally (as browsers do).
/// `None` when every tab fits as it is; never below `min` (then the strip scrolls).
fn tab_cap(natural: &[f32], budget: f32, gap: f32, min: f32) -> Option<f32> {
    let n = natural.len();
    if n == 0 {
        return None;
    }
    let mut left = budget - gap * (n - 1) as f32;
    if natural.iter().sum::<f32>() <= left {
        return None;
    }
    let mut sorted = natural.to_vec();
    sorted.sort_by(f32::total_cmp);
    for (k, w) in sorted.iter().enumerate() {
        let share = left / (n - k) as f32;
        if *w > share {
            return Some(share.max(min));
        }
        left -= w;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn tab(
    ui: &mut egui::Ui,
    id: egui::Id,
    t: &Tokens,
    icon: &str,
    name: &str,
    file: Option<&str>,
    dirty: bool,
    active: bool,
    close: &mut Option<usize>,
    index: usize,
    cap: Option<f32>,
    height: f32,
) -> egui::Response {
    let font = theme::regular(13.0);
    let mut label = tab_name(name);
    // A shrunk tab shows as much of its name as fits (the tooltip has all of it).
    if let Some(cap) = cap {
        let room = (cap - TAB_CHROME).max(0.0);
        label = ui.fonts_mut(|f| {
            crate::panels::ellipsized_prefix(&label, |s| f.layout_no_wrap(crate::bidi::visual(s).into_owned(), font.clone(), t.text).size().x <= room)
        });
    }
    // Painted text only: the accessibility name below keeps the logical order.
    let label = crate::bidi::visual(&label).into_owned();
    let text_w = ui.fonts_mut(|f| f.layout_no_wrap(label.clone(), font.clone(), t.text).size().x);
    let width = cap.map_or(text_w + TAB_CHROME, |cap| (text_w + TAB_CHROME).min(cap));
    // Full strip height so the active tab sits on the mode bar instead of floating in the title bar.
    let height = ui.available_height().max(height);
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let a11y = if dirty { format!("{name} (edited)") } else { name.to_string() };
    let resp = craft_ui::tabs::Tab::new(id, &a11y, active).focus_stroke(Stroke::new(1.0, t.accent)).show_at(ui, rect, |ui, resp| {
        let press = theme::Press::track(ui, resp);
        let bg = if active {
            press.fill(t.chrome, t.chrome.lerp_to_gamma(t.hover, 0.65), t.hover)
        } else {
            press.fill(Color32::TRANSPARENT, t.hover, t.pressed)
        };
        if bg.a() > 0 {
            ui.painter().rect_filled(rect, CornerRadius { nw: 7, ne: 7, sw: 0, se: 0 }, bg);
        }
        if active {
            let cap_bar = Rect::from_min_max(rect.left_top() + vec2(6.0, 0.0), rect.right_top() + vec2(-6.0, 2.5));
            ui.painter().rect_filled(cap_bar, CornerRadius { nw: 0, ne: 0, sw: 2, se: 2 }, t.accent);
        }
        icons::paint(
            ui,
            Rect::from_min_size(rect.min + vec2(6.0, (height - 16.0) / 2.0), vec2(16.0, 16.0)),
            icon,
            15.0,
            if active { t.accent } else { t.text_muted },
        );
        ui.painter().text(rect.min + vec2(28.0, rect.height() / 2.0), Align2::LEFT_CENTER, label, font, if active { t.text } else { t.text_muted });
    });
    let x_rect = Rect::from_center_size(rect.right_center() - vec2(16.0, 0.0), vec2(20.0, 20.0));
    let x = ui.interact(x_rect, id.with("close"), Sense::click());
    let x_press = theme::Press::track(ui, &x);
    x_press.wash(ui, x_rect, 4, false);
    // Unsaved changes: a dot where the close button sits, until the tab is hovered.
    if dirty && !resp.hovered() && !x.hovered() {
        ui.painter().circle_filled(x_rect.center(), 4.0, if active { t.text } else { t.text_muted });
    } else if active || resp.hovered() || x.hovered() {
        icons::paint(ui, x_rect.translate(x_press.offset()), "x", 13.0, t.text_muted);
    }
    if theme::hand(x).clicked() {
        *close = Some(index);
    }
    let shown = match file {
        Some(file) => std::borrow::Cow::Owned(format!("{}\n{}", crate::bidi::visual(name), crate::bidi::visual(file))),
        None => crate::bidi::visual(name),
    };
    theme::hand(resp).on_hover_text(if dirty {
        crate::i18n::fmt(tl!("{name} — unsaved changes"), &[("name", shown.as_ref())])
    } else {
        shown.into_owned()
    })
}

pub fn mode_bar(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    egui::Panel::top("mode_bar")
        .exact_size(42.0)
        .frame(egui::Frame::NONE.fill(t.chrome).inner_margin(egui::Margin::symmetric(10, 0)).stroke(Stroke::new(1.0, t.divider)))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                main_menu(app, ui);
                ui.add_space(6.0);
                ui.painter().vline(ui.cursor().left(), ui.max_rect().y_range().shrink(10.0), Stroke::new(1.0, t.divider));
                ui.add_space(8.0);
                for (mode, label) in
                    [(Mode::AllTools, "All tools"), (Mode::Read, "Read"), (Mode::Edit, "Edit"), (Mode::Convert, "Convert"), (Mode::Sign, "E-Sign")]
                {
                    if widgets::mode_tab(ui, tl!(label), app.mode == mode).clicked() {
                        app.switch_mode(mode, true);
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let has_doc = app.active.is_some();
                    ui.add_enabled_ui(has_doc, |ui| {
                        let tip = crate::commands::command_tip(ui.ctx(), tl!("Print ({key})"), "print.dialog");
                        if icons::button(ui, "printer", 30.0, false, &tip).clicked() {
                            app.run_command("print.dialog");
                        }
                        let tip = crate::commands::command_tip(ui.ctx(), tl!("Save ({key})"), "file.save");
                        if icons::button(ui, "save", 30.0, false, &tip).clicked() {
                            app.run_command("file.save");
                        }
                        let tip = crate::commands::command_tip(ui.ctx(), tl!("Document properties ({key})"), "file.properties");
                        if icons::button(ui, "info", 30.0, false, &tip).clicked() {
                            app.dialog = Some(Dialog::Properties(PropsTab::Description));
                        }
                    });
                    ui.add_space(4.0);
                    ui.painter().vline(ui.cursor().right(), ui.max_rect().y_range().shrink(10.0), Stroke::new(1.0, t.divider));
                    ui.add_space(4.0);
                    let theme_btn = theme_picker_button(ui, app, &t);
                    egui::Popup::menu(&theme_btn)
                        .id(theme_btn.id.with("viewer_theme_picker"))
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| viewer_theme_picker(app, ui));
                    ui.add_enabled_ui(has_doc, |ui| {
                        let split_tip = if matches!(ui.ctx().os(), egui::os::OperatingSystem::Mac | egui::os::OperatingSystem::IOS) {
                            "Split View (⌘\\)"
                        } else {
                            "Split View (Ctrl+\\)"
                        };
                        if icons::button(ui, "columns-2", 30.0, app.split.is_active(), split_tip).clicked() {
                            app.toggle_split_view();
                        }
                        let sign_btn = sign_and_send_button(ui, &t);
                        egui::Popup::menu(&sign_btn)
                            .id(sign_btn.id.with("sign_and_send_vault"))
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                if let Some(vault_action) = crate::sig_vault_ui::signature_vault_popover(ui, app, &t)
                                    && !matches!(vault_action, crate::sig_vault_ui::VaultAction::RemoveSignature { .. })
                                {
                                    ui.close();
                                }
                            });
                    });
                    ui.add_space(6.0);
                    if widgets::search_box(ui, tl!("Find tools and commands"), 220.0).clicked() {
                        app.palette_open = true;
                    }
                });
            });
        });
}

/// Executive contextual command ribbon (38 px): one-click access to the tools for the active mode.
pub fn command_bar(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    if app.active.is_none() || app.mode == Mode::Read {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let tools: &[&str] = match app.mode {
        Mode::AllTools => &["edit", "fill_sign", "comment", "scan", "organize", "combine", "export", "redact", "protect"],
        Mode::Edit => &["edit", "organize", "redact", "form", "measure"],
        Mode::Convert => &["export", "scan", "combine", "create", "compress"],
        Mode::Sign => &["fill_sign", "stamp", "certificate", "form", "protect"],
        Mode::Read => &[],
    };
    let active_group = match app.left {
        LeftPanel::Tool(id) => Some(id),
        LeftPanel::AllTools => None,
    };

    egui::Panel::top("command_bar")
        .exact_size(38.0)
        .frame(egui::Frame::NONE.fill(t.panel).inner_margin(egui::Margin::symmetric(10, 0)).stroke(Stroke::new(1.0, t.divider)))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let tools_tip = format!("{} — {}", tl!("All tools"), tl!("Side panels"));
                if icons::button(ui, "panel-left", 28.0, app.left_open, &tools_tip).clicked() {
                    app.left_open = !app.left_open;
                }
                ui.add_space(2.0);
                ui.painter().vline(ui.cursor().left(), ui.max_rect().y_range().shrink(9.0), Stroke::new(1.0, t.divider));
                ui.add_space(4.0);

                egui::ScrollArea::horizontal()
                    .id_salt("exec_command_bar")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let mut pick = None;
                            for &id in tools {
                                let Some(g) = catalog::group(id) else { continue };
                                let selected = active_group == Some(g.id);
                                if ribbon_tool_button(ui, &t, g.icon, tl!(g.label), selected).clicked() {
                                    pick = Some(g.id);
                                }
                            }
                            if let Some(id) = pick {
                                app.select_tool(id);
                            }
                        });
                    });
            });
        });
}

fn ribbon_tool_button(ui: &mut egui::Ui, t: &Tokens, icon: &str, label: &str, selected: bool) -> egui::Response {
    let font = if selected { theme::semibold(12.0) } else { theme::medium(12.0) };
    let text_w = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), font.clone(), t.text).size().x);
    let (rect, resp) = ui.allocate_exact_size(vec2(text_w + 34.0, 28.0), Sense::click());
    // Distinct AccessKit label so kittest exact-match assertions on the left tool panel stay unique.
    let a11y = format!("{}: {label}", tl!("All tools"));
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, a11y.clone()));
    let press = theme::Press::track(ui, &resp);
    press.wash(ui, rect, 6, selected);
    if selected {
        ui.painter().rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, t.accent.gamma_multiply(0.35)), egui::StrokeKind::Inside);
    }
    let body = rect.translate(press.offset());
    let icon_color = if selected { t.accent } else { t.icon };
    let text_color = if selected { t.accent_text } else { t.text };
    icons::paint(ui, Rect::from_min_size(body.min + vec2(8.0, 6.0), vec2(16.0, 16.0)), icon, 15.0, icon_color);
    ui.painter().text(body.min + vec2(28.0, body.height() * 0.5), Align2::LEFT_CENTER, label, font, text_color);
    theme::hand(resp)
}

fn main_menu(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let resp = widgets::ghost_button(ui, "panel-left", tl!("Menu"));
    egui::Popup::menu(&resp).show(|ui| {
        ui.set_min_width(230.0);
        ui.menu_button(tl!("File"), |ui| crate::commands::registry_menu(app, ui, "File"));
        ui.menu_button(tl!("Edit"), |ui| crate::commands::registry_menu(app, ui, "Edit"));
        ui.menu_button(tl!("Pages"), |ui| crate::commands::registry_menu(app, ui, "Pages"));
        ui.menu_button(tl!("View"), |ui| {
            if let Some(i) = app.active {
                let v = &mut app.views[i];
                let ctx = ui.ctx().clone();
                let key = |s| crate::commands::shortcut_label(&ctx, s);
                use crate::commands::{ACTUAL_SIZE, FIT_WIDTH, NEXT_VIEW, PAGE_LEVEL, PREV_VIEW, ROTATE_CCW, ROTATE_CW, ZOOM_IN, ZOOM_OUT};
                ui.label(egui::RichText::new(tl!("Zoom")).color(t.text_faint).small());
                if widgets::menu_item(ui, tl!("Actual size"), &key(ACTUAL_SIZE)).clicked() {
                    v.set_zoom(1.0);
                }
                if widgets::menu_item(ui, tl!("Zoom to page level"), &key(PAGE_LEVEL)).clicked() {
                    v.fit = Fit::Page;
                }
                if widgets::menu_item(ui, tl!("Fit to width"), &key(FIT_WIDTH)).clicked() {
                    v.fit = Fit::Width;
                }
                if widgets::menu_item(ui, tl!("Fit to height"), "").clicked() {
                    v.fit = Fit::Height;
                    v.goto = Some((v.current, 0.0));
                }
                if widgets::menu_item(ui, tl!("Fit visible"), &crate::commands::command_shortcut_label(&ctx, "view.fit_visible")).clicked() {
                    ui.close();
                    app.execute("view.fit_visible");
                    return;
                }
                if widgets::menu_item(ui, tl!("Zoom in"), &key(ZOOM_IN)).clicked() {
                    v.zoom_step(true);
                }
                if widgets::menu_item(ui, tl!("Zoom out"), &key(ZOOM_OUT)).clicked() {
                    v.zoom_step(false);
                }
                if widgets::menu_item(ui, tl!("Rotate view clockwise"), &key(ROTATE_CW)).clicked() {
                    v.rotate_view(true);
                }
                if widgets::menu_item(ui, tl!("Rotate view counterclockwise"), &key(ROTATE_CCW)).clicked() {
                    v.rotate_view(false);
                }
                ui.separator();
                ui.label(egui::RichText::new(tl!("Page navigation")).color(t.text_faint).small());
                if ui.add_enabled(!v.back.is_empty(), egui::Button::new(tl!("Previous view")).shortcut_text(key(PREV_VIEW))).clicked() {
                    v.view_history(false);
                }
                if ui.add_enabled(!v.forward.is_empty(), egui::Button::new(tl!("Next view")).shortcut_text(key(NEXT_VIEW))).clicked() {
                    v.view_history(true);
                }
                ui.separator();
                if let Some(id) = page_display_menu(ui, &app.views[i]) {
                    app.execute(id);
                }
                ui.separator();
            }
            crate::commands::registry_menu(app, ui, "View");
            ui.menu_button(tl!("Display theme"), |ui| theme_menu(app, ui));
            ui.menu_button(tl!("Side panels"), |ui| {
                for (p, label) in [
                    (RightPanel::Comments, tl!("Comments")),
                    (RightPanel::Bookmarks, tl!("Bookmarks")),
                    (RightPanel::Pages, tl!("Pages")),
                    (RightPanel::Fields, tl!("Fields")),
                    (RightPanel::Layers, tl!("Layers")),
                    (RightPanel::Attachments, tl!("Attachments")),
                    (RightPanel::Signatures, tl!("Signatures")),
                    (RightPanel::Accessibility, tl!("Accessibility Checker")),
                    (RightPanel::Tags, tl!("Tags")),
                    (RightPanel::Search, tl!("Search")),
                    (RightPanel::Compare, tl!("Compare")),
                ] {
                    if ui.add(widgets::radio(app.right == Some(p), tl!(label))).clicked() {
                        app.choose_right_panel(Some(p));
                    }
                }
            });
        });
        ui.menu_button(tl!("Help"), |ui| crate::commands::registry_menu(app, ui, "Help"));
    });
}

pub fn right_rail(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let Some((_index, id)) = app.active_ids() else { return };
    let Some(doc) = app.session.get(id) else { return };
    let has_signatures = doc.is_signed();
    let has_check = app.a11y.report.as_ref().is_some_and(|(d, _)| *d == id);
    let (has_comments, has_outline, has_fields, has_layers, has_files) = (
        !doc.info.annotations.is_empty(),
        !doc.info.outline.is_empty(),
        !doc.info.fields.is_empty(),
        !doc.info.layers.is_empty(),
        !doc.info.attachments.is_empty(),
    );
    egui::Panel::right("rail")
        .resizable(false)
        .exact_size(44.0)
        .frame(egui::Frame::NONE.fill(t.chrome).inner_margin(egui::Margin::symmetric(5, 8)).stroke(Stroke::new(1.0, t.divider)))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            let mut rail_button = |ui: &mut egui::Ui, panel: RightPanel, icon: &str, tip: &str, has: bool| {
                let selected = app.right == Some(panel) && (app.mode == Mode::Read || app.docking.exposed(crate::docking::Panel::Inspector));
                let r = icons::button(ui, icon, 32.0, selected, tl!(tip));
                if has && !selected {
                    let c = r.rect.right_top() + vec2(-7.0, 7.0);
                    ui.painter().circle_filled(c, 3.0, t.accent);
                }
                if r.clicked() {
                    app.choose_right_panel(if selected { None } else { Some(panel) });
                }
            };
            rail_button(ui, RightPanel::Pages, "files", "Page thumbnails", false);
            rail_button(ui, RightPanel::Bookmarks, "bookmark", "Bookmarks", has_outline);
            rail_button(ui, RightPanel::Comments, "message-square-text", "Comments", has_comments);
            rail_button(ui, RightPanel::Fields, "text-cursor-input", "Form fields", has_fields);
            rail_button(ui, RightPanel::Layers, "layers", "Layers", has_layers);
            rail_button(ui, RightPanel::Attachments, "paperclip", "Attachments", has_files);
            rail_button(ui, RightPanel::Signatures, "signature", "Signatures", has_signatures);
            if has_check {
                rail_button(ui, RightPanel::Accessibility, "accessibility", "Accessibility Checker", false);
            }
            rail_button(ui, RightPanel::Tags, "tag", "Tags", false);
        });
}

/// Executive bottom status bar (30 px): document metadata on the left, horizontal page navigation
/// in the center, and page-display / rotate / fit / zoom controls on the right.
pub fn status_bar(app: &mut PdfCraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let Some((index, id)) = app.active_ids() else { return };
    let Some(doc) = app.session.get(id) else { return };
    let page_count = doc.info.pages.len();
    let file_size = doc.info.file_size;
    let is_signed = doc.is_signed();
    let labels: Vec<String> = doc.info.pages.iter().map(|p| p.label.clone()).collect();
    let current_dims = doc.info.pages.get(app.views[index].current).map(|p| (p.width, p.height));

    let mut page_display = None;
    egui::Panel::bottom("status_bar")
        .resizable(false)
        .exact_size(30.0)
        .frame(egui::Frame::NONE.fill(t.chrome).inner_margin(egui::Margin::symmetric(12, 0)).stroke(Stroke::new(1.0, t.divider)))
        .show(ui, |ui| {
            let full = ui.max_rect();
            let view = &mut app.views[index];

            // Left: file stats (pages, size, current page dimensions, signed indicator).
            let mut summary = format!(
                "{}  \u{00B7}  {}",
                crate::i18n::trn(crate::i18n::current(), page_count as u64, "{n} page", "{n} pages"),
                human_size(file_size),
            );
            if let Some((w_pt, h_pt)) = current_dims {
                let w_mm = (w_pt * 25.4 / 72.0).round() as i32;
                let h_mm = (h_pt * 25.4 / 72.0).round() as i32;
                summary.push_str(&format!("  \u{00B7}  {w_mm} \u{00D7} {h_mm} mm"));
            }
            if is_signed {
                summary.push_str(&format!("  \u{00B7}  {}", tl!("Signatures")));
            }

            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(egui::RichText::new(summary).font(theme::regular(11.5)).color(t.text_muted));

                // Right cluster: page display, rotate, fit, and zoom controls.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    let tip = crate::commands::key_tip(ui.ctx(), tl!("Zoom in ({key})"), crate::commands::ZOOM_IN);
                    if icons::button(ui, "zoom-in", 24.0, false, &tip).clicked() {
                        view.zoom_step(true);
                    }
                    let zoom_text = format!("{:.0}%", view.zoom * 100.0);
                    let zoom_resp = ui
                        .add(
                            egui::Button::new(egui::RichText::new(zoom_text).font(theme::medium(11.5)).color(t.text))
                                .frame(false)
                                .min_size(vec2(42.0, 22.0)),
                        )
                        .on_hover_text(tl!("Actual size"));
                    if theme::hand(zoom_resp).clicked() {
                        view.set_zoom(1.0);
                    }
                    let tip = crate::commands::key_tip(ui.ctx(), tl!("Zoom out ({key})"), crate::commands::ZOOM_OUT);
                    if icons::button(ui, "zoom-out", 24.0, false, &tip).clicked() {
                        view.zoom_step(false);
                    }

                    ui.add_space(4.0);
                    ui.painter().vline(ui.cursor().right(), full.y_range().shrink(7.0), Stroke::new(1.0, t.divider));
                    ui.add_space(4.0);

                    let fit_icon = if view.fit == Fit::Width { "maximize" } else { "maximize-2" };
                    if icons::button(ui, fit_icon, 24.0, false, tl!("Toggle fit page / fit width")).clicked() {
                        view.fit = if view.fit == Fit::Width { Fit::Page } else { Fit::Width };
                        view.goto = Some((view.current, 0.0));
                    }
                    let tip = crate::commands::key_tip(ui.ctx(), tl!("Rotate view clockwise ({key})"), crate::commands::ROTATE_CW);
                    if icons::button(ui, "rotate-cw", 24.0, false, &tip).clicked() {
                        view.rotate_view(true);
                    }
                    let tip = crate::i18n::fmt(tl!("Page display: {layout}"), &[("layout", tl!(view.layout.label()))]);
                    let resp = icons::button(ui, view.layout.icon(), 24.0, false, &tip);
                    page_display = egui::Popup::menu(&resp)
                        .show(|ui| {
                            ui.set_min_width(220.0);
                            rail_view_menu(ui, view)
                        })
                        .and_then(|r| r.inner);

                    ui.add_space(8.0);
                    ui.painter().vline(ui.cursor().right(), full.y_range().shrink(7.0), Stroke::new(1.0, t.divider));
                    ui.add_space(8.0);

                    // Horizontal page navigation cluster: < [ 1 ] / N >
                    if icons::button(ui, "chevron-right", 24.0, false, tl!("Next page")).clicked() {
                        view.step_page(true);
                    }
                    ui.label(egui::RichText::new(format!("/ {page_count}")).font(theme::regular(11.5)).color(t.text_muted));
                    let edit = egui::TextEdit::singleline(&mut view.page_input)
                        .id(egui::Id::new("page-input"))
                        .desired_width(36.0)
                        .horizontal_align(Align::Center)
                        .font(theme::medium(11.5))
                        .margin(vec2(2.0, 2.0));
                    let r = egui::Frame::NONE
                        .fill(t.field)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(CornerRadius::same(4))
                        .show(ui, |ui| ui.add(edit))
                        .inner
                        .on_hover_text(tl!("Current page — type a page number or label (such as iv) and press Enter"));
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let typed = view.page_input.clone();
                        if !view.go_to_typed(&typed, &labels) {
                            view.page_input = (view.current + 1).to_string();
                        }
                    }
                    if icons::button(ui, "chevron-left", 24.0, false, tl!("Previous page")).clicked() {
                        view.step_page(false);
                    }
                });
            });
        });
    if let Some(cmd) = page_display {
        app.execute(cmd);
    }
}

/// View ▸ Page display and the rail's Page display menu: the layouts and the cover page.
/// Returns the command a click asks for, for the caller to run.
fn page_display_menu(ui: &mut egui::Ui, view: &DocView) -> Option<&'static str> {
    let t = Tokens::get(ui.ctx());
    ui.label(egui::RichText::new(tl!("Page display")).color(t.text_faint).small());
    let mut picked = None;
    for l in PageLayout::ORDER {
        if ui.add(widgets::radio(view.layout == l, tl!(l.label()))).clicked() {
            picked = Some(l.command());
        }
    }
    ui.separator();
    // Continuous scrolling is an independent checkbox over the base layout, as in Acrobat (#752).
    let mut continuous = view.continuous();
    if ui.add(widgets::checkbox(&mut continuous, tl!("Continuous scrolling"))).changed() {
        picked = Some("view.continuous");
    }
    let mut cover = view.cover;
    if ui.add_enabled(view.cover_applies(), widgets::checkbox(&mut cover, tl!("Show cover page in two-page view"))).changed() {
        picked = Some("view.layout.cover");
    }
    if picked.is_some() {
        ui.close();
    }
    picked
}

/// The rail's Page display menu: Acrobat's view choices around the page display. Zoom changes
/// apply at once; the command a click asks for is returned for the caller to run.
fn rail_view_menu(ui: &mut egui::Ui, view: &mut DocView) -> Option<&'static str> {
    let mut picked = None;
    for (id, label) in [("view.fit_width_scrolling", "Fit to width scrolling"), ("view.fit_one_page", "Fit one full page")] {
        if ui.button(tl!(label)).clicked() {
            picked = Some(id);
        }
    }
    ui.separator();
    if ui.button(tl!("Actual size")).clicked() {
        view.set_zoom(1.0);
        ui.close();
    }
    if ui.button(tl!("Zoom to page level")).clicked() {
        view.set_fit(Fit::Page);
        ui.close();
    }
    if ui.button(tl!("Fit visible")).clicked() {
        picked = Some("view.fit_visible");
    }
    ui.separator();
    picked = page_display_menu(ui, view).or(picked);
    ui.separator();
    for (id, label) in [("view.read_mode", "Read mode"), ("view.full_screen", "Full screen mode")] {
        if ui.button(tl!(label)).clicked() {
            picked = Some(id);
        }
    }
    if picked.is_some() {
        ui.close();
    }
    picked
}

#[cfg(test)]
mod tab_widths {
    use super::{MAC_CONTENT_LEFT, MAC_LIGHT, MAC_LIGHT_PITCH, MAC_LIGHTS_LEFT, MAC_TITLE_BAR, tab_cap};

    /// Tabs that fit keep their own widths.
    #[test]
    fn tabs_that_fit_do_not_shrink() {
        assert_eq!(tab_cap(&[200.0, 150.0], 400.0, 4.0, 110.0), None);
        assert_eq!(tab_cap(&[], 0.0, 4.0, 110.0), None);
    }

    /// Too wide: narrow tabs keep their width, the wide ones share the rest equally, and
    /// together they fill the strip exactly.
    #[test]
    fn wide_tabs_share_what_narrow_ones_leave() {
        let natural = [120.0, 300.0, 300.0];
        let cap = tab_cap(&natural, 500.0, 4.0, 110.0).expect("must shrink");
        let used: f32 = natural.iter().map(|w| w.min(cap)).sum::<f32>() + 2.0 * 4.0;
        assert!((used - 500.0).abs() < 0.01, "{cap} uses {used}");
        assert!((cap - 186.0).abs() < 0.01, "{cap}");
    }

    /// Arrows appear only when the tabs can't fit even at their narrowest.
    #[test]
    fn arrows_only_when_the_narrowest_tabs_overflow() {
        use super::tabs_overflow;
        assert!(!tabs_overflow(&[250.0; 3], 600.0, 4.0, 180.0), "three shrunk tabs fit");
        assert!(tabs_overflow(&[250.0; 4], 600.0, 4.0, 180.0), "four don't, even at 180");
        assert!(!tabs_overflow(&[100.0; 5], 600.0, 4.0, 180.0), "narrow tabs fit as they are");
        assert!(!tabs_overflow(&[], 0.0, 4.0, 180.0));
    }

    /// Tabs never get narrower than the minimum: past it, the strip scrolls instead.
    #[test]
    fn tabs_stop_at_their_minimum() {
        assert_eq!(tab_cap(&[250.0; 12], 600.0, 4.0, 110.0), Some(110.0));
        assert_eq!(tab_cap(&[250.0; 3], 0.0, 4.0, 110.0), Some(110.0));
    }

    #[test]
    fn the_mac_title_bar_centres_and_clears_the_traffic_lights() {
        // The lights are centred in the bar, and content keeps the same gap after them (#789).
        let margin = (MAC_TITLE_BAR - MAC_LIGHT) / 2.0;
        let lights_end = MAC_LIGHTS_LEFT + 2.0 * MAC_LIGHT_PITCH + MAC_LIGHT;
        assert_eq!(MAC_CONTENT_LEFT - lights_end, margin);
        // `egui::Margin` is in `i8`.
        assert!(MAC_CONTENT_LEFT <= f32::from(i8::MAX));
    }
}
