//! Inline floating text format bar for in-place text editing.
//!
//! Renders an elevated, compact pill bar anchored directly above the active text-edit bounding
//! rectangle (automatically flipping below when too close to the top of the canvas, and clamped
//! inside the canvas bounds). Returns a structured [`FormatBarAction`] so callers (`edit_text_ui`
//! / `canvas`) can apply formatting changes cleanly as undoable edits.

use egui::{Align2, Color32, CornerRadius, Id, Key, Margin, Order, Pos2, Rect, Sense, Shadow, Stroke, Vec2, pos2, vec2};
use pdfcraft_engine::AddedText;

use crate::theme::{self, Tokens};
use crate::{icons, widgets};

/// Gap between the edited text's bounding box and the floating format pill.
pub const BAR_GAP: f32 = 10.0;
/// Minimum clearance from the canvas edges when clamping the pill.
pub const BAR_MARGIN: f32 = 8.0;
/// Minimum allowed font size in points.
pub const MIN_FONT_SIZE: f64 = 4.0;
/// Maximum allowed font size in points.
pub const MAX_FONT_SIZE: f64 = 144.0;

const DEFAULT_BAR_SIZE: Vec2 = vec2(400.0, 36.0);
const FONT_LABEL_MAX_WIDTH: f32 = 112.0;

/// Six executive ink colours in normalized `[r, g, b]` (`0.0..=1.0`) space.
pub const EXECUTIVE_INK_COLORS: [(&str, [f64; 3]); 6] = [
    ("Jet Black", [0.0, 0.0, 0.0]),
    ("Charcoal Slate", [0.22, 0.25, 0.30]),
    ("Executive Navy", [0.08, 0.21, 0.42]),
    ("Royal Blue", [0.08, 0.45, 0.90]),
    ("Crimson Red", [0.75, 0.12, 0.16]),
    ("Forest Green", [0.09, 0.44, 0.24]),
];

/// Current display state of the active text edit shown by the floating format bar.
#[derive(Clone, Debug, PartialEq)]
pub struct FormatBarState {
    /// Human-readable font family or PDF face label (e.g. `"Helvetica"`, `"Times New Roman"`).
    pub font_label: String,
    /// Current font size in PDF points.
    pub size_pt: f64,
    pub bold: bool,
    pub italic: bool,
    /// Current ink colour in normalized `[r, g, b]` (`0.0..=1.0`).
    pub color: [f64; 3],
    /// Whether the style currently differs from the paragraph's original style.
    pub can_reset: bool,
}

impl FormatBarState {
    /// Build a [`FormatBarState`] from an [`AddedText`] style and optional source PDF font face.
    pub fn from_added_text(look: &AddedText, source_face: Option<&str>, can_reset: bool) -> Self {
        let font_label = source_face.filter(|s| !s.trim().is_empty()).map_or_else(|| look.family.label().to_owned(), str::to_owned);
        Self {
            font_label,
            size_pt: look.size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE),
            bold: look.bold,
            italic: look.italic,
            color: look.color,
            can_reset,
        }
    }
}

/// Structured user action returned by [`show`] for the host editor to apply.
#[derive(Clone, Debug, PartialEq)]
pub enum FormatBarAction {
    /// Change the font size to the specified value in points (clamped to `[MIN_FONT_SIZE, MAX_FONT_SIZE]`).
    SetSize(f64),
    /// Toggle bold weight on or off.
    ToggleBold,
    /// Toggle italic slant on or off.
    ToggleItalic,
    /// Change the ink colour to the specified normalized `[r, g, b]` triple.
    SetColor([f64; 3]),
    /// Restore the paragraph's original style before inline edits began.
    ResetStyle,
    /// Finish editing (`Done` button or `Esc` action).
    Done,
}

/// Computed screen placement of the floating format bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarPlacement {
    /// Top-left screen position of the floating pill.
    pub pos: Pos2,
    /// `true` when placed above `target_rect`; `false` when auto-flipped below.
    pub placed_above: bool,
}

/// Compute the floating pill's top-left screen position relative to `target_rect` and `canvas_rect`.
///
/// Places the bar centred horizontally above `target_rect` with [`BAR_GAP`] clearance. If there is
/// not enough room above inside `canvas_rect`, it automatically flips below `target_rect`. Both
/// coordinates are clamped to remain inside `canvas_rect` with [`BAR_MARGIN`] inset.
pub fn compute_bar_placement(target_rect: Rect, bar_size: Vec2, canvas_rect: Rect) -> BarPlacement {
    let bw = bar_size.x.max(1.0);
    let bh = bar_size.y.max(1.0);

    let min_x = canvas_rect.left() + BAR_MARGIN;
    let max_x = (canvas_rect.right() - BAR_MARGIN - bw).max(min_x);
    let x = (target_rect.center().x - bw * 0.5).clamp(min_x, max_x);

    let min_y = canvas_rect.top() + BAR_MARGIN;
    let max_y = (canvas_rect.bottom() - BAR_MARGIN - bh).max(min_y);

    let above_y = target_rect.top() - BAR_GAP - bh;
    let (raw_y, placed_above) = if above_y >= min_y { (above_y, true) } else { (target_rect.bottom() + BAR_GAP, false) };

    BarPlacement { pos: pos2(x, raw_y.clamp(min_y, max_y)), placed_above }
}

/// Step a font size up or down by whole points, clamped to `[MIN_FONT_SIZE, MAX_FONT_SIZE]`.
pub fn step_font_size(current: f64, delta: i32) -> f64 {
    let base = if !current.is_finite() { 12.0 } else { current };
    let next = if delta > 0 {
        base.floor() + f64::from(delta)
    } else if delta < 0 {
        base.ceil() + f64::from(delta)
    } else {
        base
    };
    next.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
}

/// Format a font size readout cleanly (e.g. `"12 pt"` for whole numbers, `"12.5 pt"` otherwise).
pub fn format_size_label(size_pt: f64) -> String {
    let clamped = if size_pt.is_finite() { size_pt.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE) } else { 12.0 };
    if (clamped - clamped.round()).abs() < 0.05 { format!("{} pt", clamped.round() as i32) } else { format!("{clamped:.1} pt") }
}

/// Apply a [`FormatBarAction`] to an [`AddedText`] style in place.
///
/// Returns `true` when `look` changed (does not modify `look` on [`FormatBarAction::Done`]).
pub fn apply_to_added_text(action: &FormatBarAction, look: &mut AddedText, original: &AddedText) -> bool {
    let before = look.clone();
    match action {
        FormatBarAction::SetSize(pt) => {
            if pt.is_finite() {
                look.size = pt.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
            }
        }
        FormatBarAction::ToggleBold => look.bold = !look.bold,
        FormatBarAction::ToggleItalic => look.italic = !look.italic,
        FormatBarAction::SetColor(rgb) => {
            if rgb.iter().all(|c| c.is_finite()) {
                look.color = [rgb[0].clamp(0.0, 1.0), rgb[1].clamp(0.0, 1.0), rgb[2].clamp(0.0, 1.0)];
            }
        }
        FormatBarAction::ResetStyle => {
            look.family = original.family;
            look.size = original.size;
            look.bold = original.bold;
            look.italic = original.italic;
            look.color = original.color;
            look.align = original.align;
        }
        FormatBarAction::Done => return false,
    }
    *look != before
}

/// Convert a normalized `[f64; 3]` RGB colour to [`Color32`].
pub fn rgb_to_color32(rgb: [f64; 3]) -> Color32 {
    let ch = |v: f64| -> u8 {
        if !v.is_finite() {
            return 0;
        }
        (v.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    Color32::from_rgb(ch(rgb[0]), ch(rgb[1]), ch(rgb[2]))
}

/// Convert an sRGB `[u8; 3]` colour back to normalized `[f64; 3]`.
pub fn srgb_to_rgb(srgb: [u8; 3]) -> [f64; 3] {
    [f64::from(srgb[0]) / 255.0, f64::from(srgb[1]) / 255.0, f64::from(srgb[2]) / 255.0]
}

fn colors_close(a: [f64; 3], b: [f64; 3]) -> bool {
    (a[0] - b[0]).abs() < 0.02 && (a[1] - b[1]).abs() < 0.02 && (a[2] - b[2]).abs() < 0.02
}

fn vertical_rule(ui: &mut egui::Ui, t: &Tokens) {
    let (rect, _) = ui.allocate_exact_size(vec2(5.0, 18.0), Sense::hover());
    let x = rect.center().x;
    ui.painter().line_segment([pos2(x, rect.top() + 1.0), pos2(x, rect.bottom() - 1.0)], Stroke::new(1.0, t.divider));
}

fn color_swatch_trigger(ui: &mut egui::Ui, current: [f64; 3], open: bool, t: &Tokens) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), open, "Text colour"));
    let press = theme::Press::track(ui, &resp);
    press.wash(ui, rect, 6, open);
    let swatch_col = rgb_to_color32(current);
    let c = rect.translate(press.offset()).center();
    ui.painter().circle_filled(c, 7.5, swatch_col);
    ui.painter().circle_stroke(c, 8.0, Stroke::new(1.25, if open { t.accent } else { t.border }));
    theme::hand(resp).on_hover_text("Text colour")
}

fn done_pill(ui: &mut egui::Ui, t: &Tokens) -> egui::Response {
    let label = "Done";
    let font = theme::semibold(12.0);
    let w = widgets::text_width(ui, label, &font);
    let (rect, resp) = ui.allocate_exact_size(vec2(w + 26.0, 24.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label));
    let press = theme::Press::track(ui, &resp);
    let fill = press.fill(t.accent, t.accent_text, t.accent.lerp_to_gamma(Color32::BLACK, 0.2));
    ui.painter().rect_filled(rect, CornerRadius::same(12), fill);
    let body = rect.translate(press.offset());
    icons::paint(ui, Rect::from_min_size(pos2(body.left() + 6.0, body.center().y - 6.0), vec2(12.0, 12.0)), "check", 12.0, Color32::WHITE);
    ui.painter().text(pos2(body.left() + 21.0, body.center().y), Align2::LEFT_CENTER, label, font, Color32::WHITE);
    theme::hand(resp).on_hover_text("Done editing (Esc)")
}

/// Show the elevated inline floating text format bar anchored to `target_rect`.
///
/// Returns `Some(FormatBarAction)` whenever the user interacts with a control.
pub fn show(ctx: &egui::Context, id: Id, target_rect: Rect, canvas_rect: Rect, state: &FormatBarState, t: &Tokens) -> Option<FormatBarAction> {
    let size_key = id.with("measured-size");
    let picker_key = id.with("color-picker-open");
    let bar_size: Vec2 = ctx.data(|d| d.get_temp::<Vec2>(size_key)).unwrap_or(DEFAULT_BAR_SIZE);
    let placement = compute_bar_placement(target_rect, bar_size, canvas_rect);

    let mut action: Option<FormatBarAction> = None;
    let mut picker_open = ctx.data(|d| d.get_temp::<bool>(picker_key)).unwrap_or(false);
    let mut trigger_rect = Rect::NOTHING;

    let frame = egui::Frame::new()
        .fill(t.card)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(CornerRadius::same(18))
        .inner_margin(Margin::symmetric(10, 5))
        .shadow(Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(46) });

    let area_resp = egui::Area::new(id).order(Order::Foreground).fixed_pos(placement.pos).constrain_to(canvas_rect).show(ctx, |ui| {
        frame.show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
            ui.horizontal(|ui| {
                // 1. Font family label pill
                let label_font = theme::medium(12.0);
                let full_name = if state.font_label.is_empty() { "Default font" } else { state.font_label.as_str() };
                let shown = widgets::fit_line(full_name, FONT_LABEL_MAX_WIDTH, |s| widgets::text_width(ui, s, &label_font));
                let shown_w = widgets::text_width(ui, &shown, &label_font);
                let (pill_rect, pill_resp) = ui.allocate_exact_size(vec2((shown_w + 14.0).min(FONT_LABEL_MAX_WIDTH + 14.0), 24.0), Sense::hover());
                ui.painter().rect_filled(pill_rect, CornerRadius::same(10), t.hover);
                ui.painter().text(pill_rect.center(), Align2::CENTER_CENTER, shown, label_font, t.text);
                pill_resp.on_hover_text(full_name);

                vertical_rule(ui, t);

                // 2. Font size: - / numeric readout / +
                let can_dec = state.size_pt > MIN_FONT_SIZE + 1e-3;
                if ui.add_enabled_ui(can_dec, |ui| icons::button(ui, "minus", 24.0, false, "Decrease font size")).inner.clicked() {
                    action = Some(FormatBarAction::SetSize(step_font_size(state.size_pt, -1)));
                }
                let size_text = format_size_label(state.size_pt);
                let (sz_rect, sz_resp) = ui.allocate_exact_size(vec2(44.0, 24.0), Sense::hover());
                ui.painter().text(sz_rect.center(), Align2::CENTER_CENTER, &size_text, theme::semibold(12.0), t.text);
                sz_resp.on_hover_text("Font size");
                let can_inc = state.size_pt < MAX_FONT_SIZE - 1e-3;
                if ui.add_enabled_ui(can_inc, |ui| icons::button(ui, "plus", 24.0, false, "Increase font size")).inner.clicked() {
                    action = Some(FormatBarAction::SetSize(step_font_size(state.size_pt, 1)));
                }

                vertical_rule(ui, t);

                // 3. Bold & Italic toggles
                if icons::button(ui, "bold", 24.0, state.bold, "Bold").clicked() {
                    action = Some(FormatBarAction::ToggleBold);
                }
                if icons::button(ui, "italic", 24.0, state.italic, "Italic").clicked() {
                    action = Some(FormatBarAction::ToggleItalic);
                }

                vertical_rule(ui, t);

                // 4. Ink colour swatch trigger
                let swatch_resp = color_swatch_trigger(ui, state.color, picker_open, t);
                trigger_rect = swatch_resp.rect;
                if swatch_resp.clicked() {
                    picker_open = !picker_open;
                }

                vertical_rule(ui, t);

                // 5. Reset to original style
                if ui.add_enabled_ui(state.can_reset, |ui| icons::button(ui, "rotate-ccw", 24.0, false, "Reset to original style")).inner.clicked() {
                    picker_open = false;
                    action = Some(FormatBarAction::ResetStyle);
                }

                // 6. Done (Esc) button
                if done_pill(ui, t).clicked() {
                    picker_open = false;
                    action = Some(FormatBarAction::Done);
                }
            });
        });
    });

    // Remember the actual measured bar size so subsequent frames centre and clamp accurately.
    let measured = area_resp.response.rect.size();
    if measured.x > 10.0 && measured.y > 10.0 {
        ctx.data_mut(|d| d.insert_temp(size_key, measured));
    }

    // Colour swatch popover (6 executive ink colours + custom sRGB picker).
    if picker_open && trigger_rect.is_finite() {
        let pop_w = 212.0;
        let pop_h = 84.0;
        let pop_x = (trigger_rect.center().x - pop_w * 0.5)
            .clamp(canvas_rect.left() + BAR_MARGIN, (canvas_rect.right() - BAR_MARGIN - pop_w).max(canvas_rect.left() + BAR_MARGIN));
        let below_y = area_resp.response.rect.bottom() + 6.0;
        let pop_y = if below_y + pop_h <= canvas_rect.bottom() - BAR_MARGIN {
            below_y
        } else {
            (area_resp.response.rect.top() - pop_h - 6.0).max(canvas_rect.top() + BAR_MARGIN)
        };
        let pop_frame = egui::Frame::new()
            .fill(t.card)
            .stroke(Stroke::new(1.0, t.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(10, 8))
            .shadow(Shadow { offset: [0, 4], blur: 12, spread: 0, color: Color32::from_black_alpha(48) });
        let pop_resp =
            egui::Area::new(id.with("color-popover")).order(Order::Tooltip).fixed_pos(pos2(pop_x, pop_y)).constrain_to(canvas_rect).show(ctx, |ui| {
                pop_frame.show(ui, |ui| {
                    ui.label(egui::RichText::new("Ink colour").font(theme::semibold(11.5)).color(t.text_muted));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                        for (name, rgb) in EXECUTIVE_INK_COLORS {
                            let selected = colors_close(state.color, rgb);
                            let (r, resp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, name));
                            let col = rgb_to_color32(rgb);
                            ui.painter().circle_filled(r.center(), 9.0, col);
                            let ring = if selected {
                                Stroke::new(2.0, t.accent)
                            } else if resp.hovered() {
                                Stroke::new(1.5, t.text_muted)
                            } else {
                                Stroke::new(1.0, t.border)
                            };
                            ui.painter().circle_stroke(r.center(), 10.5, ring);
                            if theme::hand(resp).on_hover_text(name).clicked() {
                                action = Some(FormatBarAction::SetColor(rgb));
                                picker_open = false;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Custom:").font(theme::regular(11.5)).color(t.text_muted));
                        let c = rgb_to_color32(state.color);
                        let mut srgb = [c.r(), c.g(), c.b()];
                        if egui::color_picker::color_edit_button_srgb(ui, &mut srgb).changed() {
                            action = Some(FormatBarAction::SetColor(srgb_to_rgb(srgb)));
                        }
                    });
                });
            });
        // Close popover on Escape or outside click.
        let esc = ctx.input(|i| i.key_pressed(Key::Escape));
        let clicked_outside = ctx.input(|i| {
            i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|p| !pop_resp.response.rect.contains(p) && !trigger_rect.contains(p))
        });
        if esc || clicked_outside {
            picker_open = false;
        }
    }

    ctx.data_mut(|d| d.insert_temp(picker_key, picker_open));
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    #[test]
    fn placement_prefers_above_and_flips_below_near_top_edge() {
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 800.0));
        let bar = vec2(360.0, 36.0);

        // Plenty of room above -> stays above, horizontally centred on target.
        let mid_target = Rect::from_min_max(pos2(400.0, 200.0), pos2(600.0, 240.0));
        let above = compute_bar_placement(mid_target, bar, canvas);
        assert!(above.placed_above);
        assert!((above.pos.x - (500.0 - 180.0)).abs() < 1e-3);
        assert!((above.pos.y - (200.0 - BAR_GAP - 36.0)).abs() < 1e-3);

        // Near top edge of canvas -> auto-flips below target.
        let top_target = Rect::from_min_max(pos2(400.0, 20.0), pos2(600.0, 48.0));
        let below = compute_bar_placement(top_target, bar, canvas);
        assert!(!below.placed_above);
        assert!((below.pos.y - (48.0 + BAR_GAP)).abs() < 1e-3);
    }

    #[test]
    fn placement_clamps_within_canvas_horizontally_and_vertically() {
        let canvas = Rect::from_min_max(pos2(100.0, 50.0), pos2(600.0, 400.0));
        let bar = vec2(360.0, 36.0);

        // Far left target -> clamped to canvas left + margin.
        let left_target = Rect::from_min_max(pos2(105.0, 200.0), pos2(140.0, 220.0));
        let p_left = compute_bar_placement(left_target, bar, canvas);
        assert!((p_left.pos.x - (100.0 + BAR_MARGIN)).abs() < 1e-3);

        // Far right target -> clamped so bar right edge stays inside canvas - margin.
        let right_target = Rect::from_min_max(pos2(560.0, 200.0), pos2(595.0, 220.0));
        let p_right = compute_bar_placement(right_target, bar, canvas);
        assert!((p_right.pos.x + bar.x - (600.0 - BAR_MARGIN)).abs() < 1e-3);

        // Very low target near bottom -> still stays inside canvas vertically.
        let bottom_target = Rect::from_min_max(pos2(300.0, 420.0), pos2(400.0, 450.0));
        let p_bottom = compute_bar_placement(bottom_target, bar, canvas);
        assert!(p_bottom.pos.y + bar.y <= canvas.bottom() - BAR_MARGIN + 1e-3);
    }

    #[test]
    fn size_stepping_and_formatting_clamp_cleanly() {
        assert_eq!(step_font_size(12.0, 1), 13.0);
        assert_eq!(step_font_size(12.0, -1), 11.0);
        assert_eq!(step_font_size(11.4, 1), 12.0);
        assert_eq!(step_font_size(11.4, -1), 11.0);
        assert_eq!(step_font_size(MIN_FONT_SIZE, -5), MIN_FONT_SIZE);
        assert_eq!(step_font_size(MAX_FONT_SIZE, 10), MAX_FONT_SIZE);
        assert_eq!(format_size_label(12.0), "12 pt");
        assert_eq!(format_size_label(12.5), "12.5 pt");
    }

    #[test]
    fn apply_actions_updates_added_text_and_resets() {
        let original = AddedText { size: 12.0, bold: false, italic: false, color: [0.0, 0.0, 0.0], ..AddedText::default() };
        let mut look = original.clone();

        assert!(apply_to_added_text(&FormatBarAction::SetSize(16.0), &mut look, &original));
        assert_eq!(look.size, 16.0);
        assert!(apply_to_added_text(&FormatBarAction::ToggleBold, &mut look, &original));
        assert!(look.bold);
        assert!(apply_to_added_text(&FormatBarAction::ToggleItalic, &mut look, &original));
        assert!(look.italic);
        assert!(apply_to_added_text(&FormatBarAction::SetColor(EXECUTIVE_INK_COLORS[2].1), &mut look, &original));
        assert_eq!(look.color, EXECUTIVE_INK_COLORS[2].1);
        assert!(!apply_to_added_text(&FormatBarAction::Done, &mut look, &original));

        assert!(apply_to_added_text(&FormatBarAction::ResetStyle, &mut look, &original));
        assert_eq!(look, original);
        assert!(!apply_to_added_text(&FormatBarAction::ResetStyle, &mut look, &original));
    }

    #[test]
    fn interactive_bar_emits_structured_actions() {
        struct HarnessState {
            ready: bool,
            bar: FormatBarState,
            actions: Vec<FormatBarAction>,
        }
        let initial = HarnessState {
            ready: false,
            bar: FormatBarState {
                font_label: "Helvetica".into(),
                size_pt: 12.0,
                bold: false,
                italic: false,
                color: EXECUTIVE_INK_COLORS[0].1,
                can_reset: true,
            },
            actions: Vec::new(),
        };
        let mut h = Harness::builder().with_size(vec2(700.0, 400.0)).build_ui_state(
            |ui, st: &mut HarnessState| {
                let ctx = ui.ctx().clone();
                if !st.ready {
                    st.ready = true;
                    ctx.set_fonts(theme::font_definitions());
                    egui_extras::install_image_loaders(&ctx);
                    theme::apply(&ctx, theme::ThemeKind::Light);
                    return;
                }
                let t = Tokens::get(&ctx);
                let canvas = ctx.content_rect();
                let target = Rect::from_min_max(pos2(200.0, 180.0), pos2(480.0, 230.0));
                if let Some(act) = show(&ctx, Id::new("test-inline-bar"), target, canvas, &st.bar, &t) {
                    st.actions.push(act);
                }
            },
            initial,
        );
        h.run_steps(3);

        h.get_by_label("Increase font size").click();
        h.run_steps(1);
        assert_eq!(h.state().actions.last(), Some(&FormatBarAction::SetSize(13.0)));

        h.get_by_label("Bold").click();
        h.run_steps(1);
        assert_eq!(h.state().actions.last(), Some(&FormatBarAction::ToggleBold));

        h.get_by_label("Italic").click();
        h.run_steps(1);
        assert_eq!(h.state().actions.last(), Some(&FormatBarAction::ToggleItalic));

        h.get_by_label("Text colour").click();
        h.run_steps(2);
        h.get_by_label("Crimson Red").click();
        h.run_steps(1);
        assert_eq!(h.state().actions.last(), Some(&FormatBarAction::SetColor(EXECUTIVE_INK_COLORS[4].1)));

        h.get_by_label("Reset to original style").click();
        h.run_steps(1);
        assert_eq!(h.state().actions.last(), Some(&FormatBarAction::ResetStyle));

        h.get_by_label("Done").click();
        h.run_steps(1);
        assert_eq!(h.state().actions.last(), Some(&FormatBarAction::Done));
    }
}
