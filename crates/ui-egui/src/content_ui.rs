//! Edit a PDF ▸ Add content: the Text tool (click on the page and type), Image (pick a file;
//! it lands in the middle of the page), and editing what was added: select, move, resize
//! (images keep their proportions), double-click text to retype it, format it from the panel,
//! Delete to remove it. Each change is one undoable engine edit.

use egui::{Color32, CornerRadius, Pos2, Rect, Stroke};
use pdfcraft_engine::{Added, AddedContent, AddedText, Edit, FontFamily, TextAlign};
use pdfcraft_render::DocInfo;

use crate::canvas::{DocView, PageXform};
use crate::theme::Tokens;
use crate::widgets;

/// The colour of the warning under text the standard fonts can't draw.
const UNDRAWABLE: Color32 = Color32::from_rgb(0xD7, 0x37, 0x3F);

/// The first character of a draft that can't be drawn, as the engine decides it (it refuses
/// such text, #125): outside the standard fonts and not shaped with the Arabic face.
pub(crate) fn undrawable(d: &TextDraft, memo: &UndrawableMemo) -> Option<char> {
    // Checked as `finish` will commit it: without trailing whitespace.
    let t = AddedText { text: d.text.trim_end().to_string(), rect: d.rect, ..d.style.clone() };
    if let Some((key, c)) = memo.borrow().as_ref()
        && *key == t
    {
        return *c;
    }
    let c = pdfcraft_engine::first_undrawable(&t);
    *memo.borrow_mut() = Some((t, c));
    c
}

/// The last draft [`undrawable`] checked and its answer: the check lays the text out (and shapes
/// Arabic), too slow to repeat every frame for long text, so it reruns only when the text or
/// anything that changes its layout does.
pub(crate) type UndrawableMemo = std::cell::RefCell<Option<(AddedText, Option<char>)>>;

/// The warning shown for text with `c` in it.
pub(crate) fn undrawable_message(c: char) -> String {
    crate::i18n::fmt(
        tl!("The PDF text fonts can't draw “{c}” ({code}). Choose supported text."),
        &[("c", &c.to_string()), ("code", &format!("U+{:04X}", u32::from(c)))],
    )
}

/// The warning after an edit that saved text its font can't draw: PdfCraft drew `?` for it (a form
/// field, which other viewers redraw from its value, or a comment, where the `?` shows everywhere).
pub(crate) fn undrawn_message(n: &pdfcraft_engine::TextNotice) -> String {
    let template = if n.redrawn_elsewhere {
        tl!(
            "This field's font can't draw “{c}” ({code}), so PdfCraft shows ? in its place. The value is saved, and other PDF viewers redraw the field from it."
        )
    } else {
        tl!("The fonts PdfCraft writes with can't draw “{c}” ({code}), so it shows as ? in every PDF viewer. The text is saved.")
    };
    crate::i18n::fmt(template, &[("c", &n.ch.to_string()), ("code", &format!("U+{:04X}", u32::from(n.ch)))])
}

const SELECT_BLUE: Color32 = Color32::from_rgb(0x14, 0x73, 0xE6);

/// The text being typed or retyped in place.
#[derive(Clone, Debug, PartialEq)]
pub struct TextDraft {
    pub page: usize,
    /// `None` for new text; the item index for retyping.
    pub index: Option<usize>,
    /// Display space.
    pub rect: [f64; 4],
    pub text: String,
    pub style: AddedText,
    pub focus: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Grab {
    Move,
    /// Which corner for added text boxes: (left, top) in screen terms.
    Corner(bool, bool),
    /// One of the 8 resize handles for added images.
    ImageResize(crate::image_toolbar::ImageHandle),
    /// Top rotation knob for added images (starting `angle_deg`).
    ImageRotate(f64),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContentView {
    /// The selected added item: (page, index among the page's items).
    pub selected: Option<(usize, usize)>,
    pub draft: Option<TextDraft>,
    /// Select the item an add creates (the page's item count before it).
    pub select_added: Option<(usize, usize)>,
    grab: Option<(usize, Grab, Pos2)>,
    undrawable: UndrawableMemo,
}

impl ContentView {
    /// Whether an added item is currently being dragged, resized, or rotated.
    pub fn is_dragging(&self) -> bool {
        self.grab.is_some()
    }

    /// The draft's first character the standard fonts can't draw. Such a draft is kept open, and
    /// counts as unsaved work, until it is corrected or discarded.
    pub(crate) fn blocked(&self) -> Option<char> {
        self.draft.as_ref().and_then(|d| undrawable(d, &self.undrawable))
    }

    /// Keeps a blocked draft open and focused instead of finishing or replacing it.
    pub(crate) fn hold_blocked(&mut self) -> bool {
        let blocked = self.blocked().is_some();
        if let Some(d) = self.draft.as_mut().filter(|_| blocked) {
            d.focus = true;
        }
        blocked
    }
}

/// Text style for new text (the panel's Format controls set it).
pub fn default_style() -> AddedText {
    AddedText { size: 12.0, ..AddedText::default() }
}

/// Display-space rect → screen.
fn screen_rect(xf: &PageXform, info: &DocInfo, page: usize, r: [f64; 4]) -> Rect {
    let ph = info.pages[page].height as f64;
    xf.view_rect([r[0] as f32, (ph - r[3]) as f32, r[2] as f32, (ph - r[1]) as f32])
}

/// Screen point → display space.
fn to_display(xf: &PageXform, info: &DocInfo, page: usize, p: Pos2) -> [f64; 2] {
    let (vx, vy) = xf.screen_to_view(p);
    [vx as f64, info.pages[page].height as f64 - vy as f64]
}

fn on_page(added: &[Added], page: usize) -> Vec<(usize, &Added)> {
    added.iter().filter(|a| a.page == page).enumerate().collect()
}

fn handles(r: Rect) -> [(Pos2, bool, bool); 4] {
    [(r.left_top(), true, true), (r.right_top(), false, true), (r.left_bottom(), true, false), (r.right_bottom(), false, false)]
}

/// Normalize an angle in degrees into `(-180.0, 180.0]`.
pub(crate) fn normalize_angle_deg(deg: f64) -> f64 {
    if !deg.is_finite() {
        return 0.0;
    }
    let mut a = (deg + 180.0).rem_euclid(360.0) - 180.0;
    if (a + 180.0).abs() < 1e-4 {
        a = 180.0;
    }
    if a.abs() < 1e-4 { 0.0 } else { a }
}

/// Rotate an added image by `ccw_quarters` (1 = 90° CCW, 3 = 90° CW), turning its box about its centre.
pub(crate) fn turn_added_image(img: &pdfcraft_engine::AddedImage, ccw_quarters: u8) -> pdfcraft_engine::AddedImage {
    let mut out = img.clone();
    out.rotation = (out.rotation + ccw_quarters) % 4;
    if ccw_quarters % 2 == 1 {
        let r = out.rect;
        let (cx, cy, w, h) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0, r[2] - r[0], r[3] - r[1]);
        out.rect = [cx - h / 2.0, cy - w / 2.0, cx + h / 2.0, cy + w / 2.0];
    }
    out
}

/// Apply normalized visual crop `[left, top, right, bottom]` (`0.0..=1.0`, top-down) onto an
/// [`pdfcraft_engine::AddedImage`], updating both its placed box and `crop` margins.
pub(crate) fn apply_visual_crop_to_added(img: &pdfcraft_engine::AddedImage, crop_norm: [f32; 4]) -> pdfcraft_engine::AddedImage {
    let l = f64::from(crop_norm[0].clamp(0.0, 1.0));
    let t = f64::from(crop_norm[1].clamp(0.0, 1.0));
    let r = f64::from(crop_norm[2].clamp(0.0, 1.0));
    let b = f64::from(crop_norm[3].clamp(0.0, 1.0));
    let [x0, y0, x1, y1] = [img.rect[0].min(img.rect[2]), img.rect[1].min(img.rect[3]), img.rect[0].max(img.rect[2]), img.rect[1].max(img.rect[3])];
    let (w, h) = ((x1 - x0).max(1.0), (y1 - y0).max(1.0));
    let new_rect = [x0 + l * w, y1 - b * h, x0 + r * w, y1 - t * h];

    // Visual trims on each side [left, bottom, right, top].
    let mut sides = [l, (1.0 - b).clamp(0.0, 1.0), (1.0 - r).clamp(0.0, 1.0), t];
    // Map visual trims back through CCW quarter-turns and flips into image space.
    for _ in 0..img.rotation % 4 {
        sides = [sides[1], sides[2], sides[3], sides[0]];
    }
    if img.flip_v {
        sides.swap(1, 3);
    }
    if img.flip_h {
        sides.swap(0, 2);
    }
    let [cl, cb, cr, ct] = img.crop.map(|v| v.clamp(0.0, 0.45));
    let (sw, sh) = ((1.0 - cl - cr).max(0.05), (1.0 - cb - ct).max(0.05));
    let new_crop = [
        (cl + sides[0] * sw).clamp(0.0, 0.45),
        (cb + sides[1] * sh).clamp(0.0, 0.45),
        (cr + sides[2] * sw).clamp(0.0, 0.45),
        (ct + sides[3] * sh).clamp(0.0, 0.45),
    ];
    pdfcraft_engine::AddedImage { rect: new_rect, crop: new_crop, ..img.clone() }
}

/// The rect while moving or resizing (images keep their proportions).
fn dragged(r: Rect, grab: Grab, start: Pos2, end: Pos2, keep_aspect: bool, shift_held: bool) -> Rect {
    let d = end - start;
    match grab {
        Grab::Move => r.translate(d),
        Grab::ImageResize(handle) => crate::image_toolbar::compute_resized_rect(r, handle, start, end, shift_held),
        Grab::ImageRotate(_) => r,
        Grab::Corner(left, top) => {
            let (mut dx, mut dy) = (if left { -d.x } else { d.x }, if top { -d.y } else { d.y });
            if keep_aspect && r.width() > 0.0 && r.height() > 0.0 {
                let k = ((r.width() + dx) / r.width()).max((r.height() + dy) / r.height()).max(0.05);
                dx = r.width() * k - r.width();
                dy = r.height() * k - r.height();
            }
            let mut out = r;
            if left {
                out.min.x -= dx;
            } else {
                out.max.x += dx;
            }
            if top {
                out.min.y -= dy;
            } else {
                out.max.y += dy;
            }
            Rect::from_two_pos(out.min, out.max)
        }
    }
}

/// Pointer input on one page in Edit mode (`adding_text` with the Text tool). `true` when it
/// used the input.
#[allow(clippy::too_many_arguments)]
pub(crate) fn page_input(
    ui: &egui::Ui,
    resp: &egui::Response,
    xf: &PageXform,
    page: usize,
    info: &DocInfo,
    added: &[Added],
    adding_text: bool,
    style: &AddedText,
    view: &mut DocView,
) -> bool {
    if view.image_crop.as_ref().is_some_and(|c| c.page == page) {
        return true;
    }
    let mut consumed = false;
    let pointer = ui.input(|i| i.pointer.hover_pos().or(i.pointer.interact_pos()));
    let shift_held = ui.input(|i| i.modifiers.shift);
    let cv = &mut view.content;
    if let Some((gp, grab, start)) = cv.grab
        && gp == page
    {
        consumed = true;
        if resp.drag_stopped() || !ui.input(|i| i.pointer.primary_down()) {
            cv.grab = None;
            let end = pointer.unwrap_or(start);
            if let Some((sp, si)) = cv.selected
                && sp == page
                && let Some((_, a)) = on_page(added, page).into_iter().find(|(i, _)| *i == si)
                && (end - start).length() >= 1.0
            {
                let orig_screen = screen_rect(xf, info, page, a.content.rect());
                if let Grab::ImageRotate(start_angle) = grab {
                    if let AddedContent::Image(img) = &a.content {
                        let delta_deg = crate::image_toolbar::compute_rotation_degrees(orig_screen.center(), start, end, shift_held);
                        if delta_deg.abs() > 0.1 {
                            let mut updated = img.clone();
                            updated.angle_deg = normalize_angle_deg(start_angle + f64::from(delta_deg));
                            view.pending_edit = Some(Edit::UpdateContent { page, index: si, content: AddedContent::Image(updated) });
                        }
                    }
                    return consumed;
                }
                let keep = matches!(a.content, AddedContent::Image(_));
                let raw = dragged(orig_screen, grab, start, end, keep, shift_held);
                let r = if grab == Grab::Move {
                    let alt_held = ui.input(|i| i.modifiers.alt);
                    let page_rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(xf.pw, xf.ph));
                    let siblings: Vec<Rect> = on_page(added, page)
                        .into_iter()
                        .filter(|(i, _)| *i != si)
                        .map(|(_, other)| xf.screen_to_view_rect(screen_rect(xf, info, page, other.content.rect())))
                        .collect();
                    let snap = crate::snap_guides::snap_rect(xf.screen_to_view_rect(raw), page_rect, &siblings, alt_held);
                    xf.view_rect_to_screen(snap.snapped_rect)
                } else {
                    raw
                };
                let (p0, p1) = (to_display(xf, info, page, r.left_bottom()), to_display(xf, info, page, r.right_top()));
                let mut rect = [p0[0], p0[1], p1[0], p1[1]];
                if let AddedContent::Text(t) = &a.content
                    && grab == Grab::Move
                {
                    // Text height follows its lines: keep the top edge's offset only.
                    rect = [rect[0], rect[3] - (t.rect[3] - t.rect[1]), rect[2], rect[3]];
                }
                view.pending_edit = Some(Edit::UpdateContent { page, index: si, content: a.content.with_rect(rect) });
            }
        }
        return consumed;
    }
    let Some(p) = pointer.filter(|p| xf.rect.contains(*p)) else { return consumed };
    let items = on_page(added, page);
    let hit = items.iter().rev().find(|(_, a)| screen_rect(xf, info, page, a.content.rect()).expand(2.0).contains(p)).map(|(i, a)| (*i, *a));
    let selected_item = cv.selected.filter(|s| s.0 == page).and_then(|(_, si)| items.iter().find(|(i, _)| *i == si).map(|(_, a)| *a));
    let selected_rect = selected_item.map(|a| screen_rect(xf, info, page, a.content.rect()));
    let selected_is_image = selected_item.is_some_and(|a| matches!(a.content, AddedContent::Image(_)));
    let img_handle = if selected_is_image { selected_rect.and_then(|r| crate::image_toolbar::hit_test_handle(r, p)) } else { None };
    let corner = if !selected_is_image { selected_rect.and_then(|r| handles(r).into_iter().find(|(c, ..)| c.distance(p) <= 6.0)) } else { None };
    if adding_text && hit.is_none() && img_handle.is_none() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
        if resp.clicked() {
            // Text that can't be drawn stays where it is being typed (#125).
            if cv.hold_blocked() {
                return true;
            }
            // A click elsewhere keeps the text being typed and starts a new box (#74). The click
            // can reach the page before the editor sees it lose focus, so finish it here.
            let typed = cv.draft.take().and_then(|d| finish(cv, d, added));
            // The Format panel styles the new text, not the box just kept.
            (cv.selected, cv.select_added) = (None, None);
            let at = to_display(xf, info, page, p);
            let mut style = style.clone();
            style.text.clear();
            cv.draft = Some(TextDraft {
                page,
                index: None,
                rect: [at[0], at[1] - style.size * 1.2, at[0] + 200.0, at[1]],
                text: String::new(),
                style,
                focus: true,
            });
            consumed = true;
            if typed.is_some() {
                view.pending_edit = typed;
            }
        }
        return consumed;
    }
    if let Some(h) = img_handle {
        ui.ctx().set_cursor_icon(crate::image_toolbar::cursor_for_handle(h));
    } else if let Some((_, left, top)) = corner {
        ui.ctx().set_cursor_icon(if left == top { egui::CursorIcon::ResizeNwSe } else { egui::CursorIcon::ResizeNeSw });
    } else if hit.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
    }
    if resp.drag_started() {
        let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(p);
        if selected_is_image && let Some(h) = selected_rect.and_then(|r| crate::image_toolbar::hit_test_handle(r, origin)) {
            let grab = if h == crate::image_toolbar::ImageHandle::Rotate {
                let angle = match selected_item.map(|a| &a.content) {
                    Some(AddedContent::Image(img)) => img.angle_deg,
                    _ => 0.0,
                };
                Grab::ImageRotate(angle)
            } else {
                Grab::ImageResize(h)
            };
            cv.grab = Some((page, grab, origin));
            consumed = true;
        } else if !selected_is_image
            && let Some((_, left, top)) = selected_rect.and_then(|r| handles(r).into_iter().find(|(c, ..)| c.distance(origin) <= 6.0))
        {
            cv.grab = Some((page, Grab::Corner(left, top), origin));
            consumed = true;
        } else if let Some((i, _)) = items.iter().rev().find(|(_, a)| screen_rect(xf, info, page, a.content.rect()).expand(2.0).contains(origin)) {
            cv.selected = Some((page, *i));
            cv.grab = Some((page, Grab::Move, origin));
            view.image_selection = None;
            view.image_crop = None;
            consumed = true;
        }
        return consumed;
    }
    if resp.double_clicked()
        && let Some((i, a)) = hit
        && let AddedContent::Text(t) = &a.content
    {
        if cv.hold_blocked() {
            return true;
        }
        cv.draft = Some(TextDraft { page, index: Some(i), rect: t.rect, text: t.text.clone(), style: t.clone(), focus: true });
        cv.selected = Some((page, i));
        consumed = true;
        return consumed;
    }
    if resp.clicked() {
        match hit {
            Some((i, _)) => {
                cv.selected = Some((page, i));
                view.image_selection = None;
                view.image_crop = None;
                consumed = true;
            }
            None if corner.is_none() && img_handle.is_none() => cv.selected = None,
            None => consumed = true,
        }
    }
    consumed || (hit.is_some() || img_handle.is_some()) && resp.is_pointer_button_down_on()
}

/// Outlines of added items (hover and selection with handles, live pixel preview, and snap guides).
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_page(
    ui: &egui::Ui,
    painter: &egui::Painter,
    xf: &PageXform,
    page: usize,
    doc: &pdfcraft_engine::Document,
    added: &[Added],
    units: crate::units::Unit,
    view: &mut DocView,
) {
    let info = &doc.info;
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let shift_held = ui.input(|i| i.modifiers.shift);
    let selected_pair = view.content.selected;
    let grab = view.content.grab;
    let draft_index = view.content.draft.as_ref().filter(|d| d.page == page).and_then(|d| d.index);
    let crop_target = view.image_crop.as_ref().filter(|c| c.page == page).map(|c| c.target_key);
    let clip_painter = painter.with_clip_rect(painter.clip_rect().intersect(xf.rect));

    for (i, a) in on_page(added, page) {
        if draft_index == Some(i) {
            continue;
        }
        let orig_r = screen_rect(xf, info, page, a.content.rect());
        let mut r = orig_r;
        let selected = selected_pair == Some((page, i));
        let is_image = matches!(a.content, AddedContent::Image(_));
        if selected && is_image && crop_target == Some(crate::canvas::image_target_key(true, page, i)) {
            continue;
        }
        let mut active_handle: Option<crate::image_toolbar::ImageHandle> = None;
        let mut live_badge: Option<String> = None;
        let mut dragging_image = false;
        let mut preview_angle_deg: Option<f32> = None;

        if selected
            && let (Some((gp, g, start)), Some(p)) = (grab, pointer)
            && gp == page
        {
            if is_image {
                dragging_image = true;
            }
            match g {
                Grab::ImageRotate(start_angle) => {
                    let delta = crate::image_toolbar::compute_rotation_degrees(orig_r.center(), start, p, shift_held);
                    let total = normalize_angle_deg(start_angle + f64::from(delta)) as f32;
                    preview_angle_deg = Some(total);
                    active_handle = Some(crate::image_toolbar::ImageHandle::Rotate);
                    live_badge = Some(if (total - total.round()).abs() < 0.05 { format!("{total:.0}°") } else { format!("{total:.1}°") });
                }
                Grab::ImageResize(handle) => {
                    r = dragged(orig_r, g, start, p, true, shift_held);
                    active_handle = Some(handle);
                }
                Grab::Move => {
                    let raw = dragged(orig_r, g, start, p, is_image, shift_held);
                    let alt_held = ui.input(|inp| inp.modifiers.alt);
                    let page_rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(xf.pw, xf.ph));
                    let siblings: Vec<Rect> = on_page(added, page)
                        .into_iter()
                        .filter(|(k, _)| *k != i)
                        .map(|(_, other)| xf.screen_to_view_rect(screen_rect(xf, info, page, other.content.rect())))
                        .collect();
                    let snap = crate::snap_guides::snap_rect(xf.screen_to_view_rect(raw), page_rect, &siblings, alt_held);
                    r = xf.view_rect_to_screen(snap.snapped_rect);
                    crate::snap_guides::paint_guides(
                        painter,
                        &snap.guides,
                        |pt| xf.view_point_to_screen(pt),
                        crate::snap_guides::DEFAULT_GUIDE_COLOR,
                    );
                }
                Grab::Corner(..) => {
                    r = dragged(orig_r, g, start, p, is_image, shift_held);
                }
            }
        }

        if selected {
            if let AddedContent::Image(img) = &a.content {
                if dragging_image {
                    let preview = view.ensure_image_preview(ui.ctx(), doc, true, page, i);
                    let angle_deg = preview_angle_deg.unwrap_or(img.angle_deg as f32);
                    if let Some((pw, ph, tid)) = preview {
                        crate::image_toolbar::paint_live_texture_preview(&clip_painter, tid, r, angle_deg.to_radians(), 0.85);
                        if live_badge.is_none() {
                            let (p0, p1) = (to_display(xf, info, page, r.left_bottom()), to_display(xf, info, page, r.right_top()));
                            let summary = crate::image_studio_ui::ImageQualitySummary::from_meta(&crate::image_studio_ui::ImageMeta {
                                pixel_w: pw,
                                pixel_h: ph,
                                width_pt: (p1[0] - p0[0]).abs(),
                                height_pt: (p1[1] - p0[1]).abs(),
                                is_raster: true,
                                is_added: true,
                                ..Default::default()
                            });
                            live_badge = Some(summary.format_live_badge(units));
                        }
                    }
                    if let Some(deg) = preview_angle_deg {
                        crate::edit_text_ui::paint_rotated_outline(&clip_painter, r, deg.to_radians(), SELECT_BLUE);
                    }
                } else {
                    active_handle = pointer.and_then(|p| crate::image_toolbar::hit_test_handle(r, p));
                }
                crate::image_toolbar::paint_image_selection(painter, r, SELECT_BLUE, active_handle, live_badge.as_deref());
            } else {
                painter.rect_stroke(r.expand(1.0), CornerRadius::ZERO, Stroke::new(1.5, SELECT_BLUE), egui::StrokeKind::Outside);
                for (c, ..) in handles(r.expand(1.0)) {
                    painter.circle(c, 3.5, Color32::WHITE, Stroke::new(1.5, SELECT_BLUE));
                }
            }
        } else if pointer.is_some_and(|p| r.expand(2.0).contains(p)) {
            painter.rect_stroke(r.expand(1.0), CornerRadius::ZERO, Stroke::new(1.0, SELECT_BLUE.gamma_multiply(0.7)), egui::StrokeKind::Outside);
        }
    }
}

/// Delete removes the selected item; Escape clears the selection.
pub(crate) fn keys(ctx: &egui::Context, view: &mut DocView) {
    if view.image_crop.is_some() || view.content.selected.is_none() || view.content.draft.is_some() || ctx.egui_wants_keyboard_input() {
        return;
    }
    let (del, esc) = ctx.input(|i| (i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace), i.key_pressed(egui::Key::Escape)));
    if del && let Some((page, index)) = view.content.selected.take() {
        view.pending_edit = Some(Edit::DeleteContent { page, index });
    } else if esc {
        view.content.selected = None;
    }
}

/// After an add: select the new item.
pub(crate) fn after_refresh(view: &mut DocView, added: &[Added]) {
    if let Some((page, before)) = view.content.select_added.take()
        && on_page(added, page).len() > before
    {
        view.content.selected = Some((page, before));
    }
    if let Some((p, i)) = view.content.selected
        && on_page(added, p).len() <= i
    {
        view.content.selected = None;
    }
}

/// The in-place text editor, with Done and Discard beside it. Returns the edit once the text is
/// committed (a click away, or Done), and whether Done finished adding text. Discard or Escape
/// throws the draft away.
pub(crate) fn editor(ctx: &egui::Context, view: &mut DocView, info: &DocInfo, added: &[Added]) -> (Option<Edit>, bool) {
    let Some((page, rect)) = view.content.draft.as_ref().map(|d| (d.page, d.rect)) else { return (None, false) };
    let Some(xf) = view.page_xform(page) else { return (None, false) };
    let r = screen_rect(&xf, info, page, rect);
    let zoom = xf.rect.width() / xf.pw.max(1.0);
    let tokens = Tokens::get(ctx);
    let (mut commit, mut cancel, mut done) = (false, false, false);
    let mut undrawable = None;
    let memo = &view.content.undrawable;
    egui::Area::new(egui::Id::new(("added-text", view.id.0))).order(egui::Order::Foreground).fixed_pos(r.min).show(ctx, |ui| {
        let Some(t) = view.content.draft.as_mut() else { return };
        // The box is white in every theme, so the caret must not follow the theme (pale in dark mode) (#655).
        ui.visuals_mut().text_cursor.stroke.color = crate::edit_text_ui::caret_color_on(Color32::WHITE);
        let [cr, cg, cb] = t.style.color.map(|v| (v.clamp(0.0, 1.0) * 255.0) as u8);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let resp = ui.add(
                egui::TextEdit::multiline(&mut t.text)
                    .font(egui::FontId::proportional((t.style.size as f32 * zoom).max(8.0)))
                    .desired_width(r.width().max(60.0))
                    .desired_rows(1)
                    .background_color(Color32::from_rgba_unmultiplied(255, 255, 255, 235))
                    .text_color(Color32::from_rgb(cr, cg, cb))
                    .hint_text(tl!("Type text"))
                    .id_salt("added-text-edit"),
            );
            if t.focus {
                resp.request_focus();
                t.focus = false;
            }
            let buttons = egui::Frame::NONE
                .fill(tokens.card)
                .stroke(Stroke::new(1.0, tokens.border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(2)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                    ui.horizontal(|ui| {
                        done = crate::icons::button(ui, "check", 24.0, false, tl!("Done adding text")).clicked();
                        cancel = crate::icons::button(ui, "x", 24.0, false, tl!("Discard this text (Esc)")).clicked();
                    });
                })
                .response
                .rect;
            // Pressing a button takes the focus from the text: that is not a click away.
            let on_buttons = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| buttons.contains(p));
            cancel |= ui.input(|i| i.key_pressed(egui::Key::Escape));
            commit = done || resp.lost_focus() && !on_buttons && !view.objects.hold_editor;
        });
        // Page text is drawn with the standard fonts; anything else would be saved as `?` (#125).
        undrawable = self::undrawable(t, memo);
        if let Some(c) = undrawable {
            ui.label(egui::RichText::new(undrawable_message(c)).small().color(UNDRAWABLE));
        }
    });
    if cancel {
        view.content.draft = None;
        return (None, false);
    }
    // Text that can't be drawn stays in the editor, with the warning, rather than being lost.
    if !commit || undrawable.is_some() {
        return (None, false);
    }
    let edit = view.content.draft.take().and_then(|d| finish(&mut view.content, d, added));
    (edit, done)
}

/// A finished draft as an edit: new text is added (and selected once it exists), retyped text
/// updated, and text emptied by retyping removed. Empty new text adds nothing.
fn finish(cv: &mut ContentView, d: TextDraft, added: &[Added]) -> Option<Edit> {
    let text = d.text.trim_end().to_string();
    match d.index {
        None if text.trim().is_empty() => None,
        None => {
            cv.select_added = Some((d.page, on_page(added, d.page).len()));
            Some(Edit::AddText { page: d.page, text: AddedText { rect: d.rect, text, ..d.style } })
        }
        Some(i) if text.trim().is_empty() => Some(Edit::DeleteContent { page: d.page, index: i }),
        Some(i) => {
            let (_, a) = on_page(added, d.page).into_iter().find(|(k, _)| *k == i)?;
            let AddedContent::Text(old) = &a.content else { return None };
            (old.text != text).then(|| Edit::UpdateContent { page: d.page, index: i, content: AddedContent::Text(AddedText { text, ..old.clone() }) })
        }
    }
}

/// Format text (shown in the Edit panel while a text item is selected, or for new text).
/// Returns the changed style; for a selected item the caller turns it into an update.
pub(crate) fn format_panel(ui: &mut egui::Ui, t: &Tokens, style: &AddedText) -> Option<AddedText> {
    format_panel_with(ui, t, style, None)
}

/// [`format_panel`] for existing text: `face` names the font the text is actually set in, shown
/// until another family is picked (the family list only has the standard faces to change to).
pub(crate) fn format_panel_with(ui: &mut egui::Ui, t: &Tokens, style: &AddedText, face: Option<&str>) -> Option<AddedText> {
    let mut s = style.clone();
    widgets::section_title(ui, tl!("Format text"));
    ui.horizontal(|ui| {
        let shown = face.map_or_else(|| s.family.label().to_string(), str::to_owned);
        egui::ComboBox::from_id_salt("font-family").selected_text(shown).width(110.0).show_ui(ui, |ui| {
            for f in [FontFamily::Helvetica, FontFamily::Times, FontFamily::Courier] {
                ui.selectable_value(&mut s.family, f, f.label());
            }
        });
        // A list rather than a drag value: every change is an undo step.
        egui::ComboBox::from_id_salt("font-size").selected_text(format!("{} pt", s.size)).width(70.0).show_ui(ui, |ui| {
            for size in [8.0, 9.0, 10.0, 11.0, 12.0, 14.0, 16.0, 18.0, 20.0, 24.0, 28.0, 36.0, 48.0, 72.0] {
                ui.selectable_value(&mut s.size, size, format!("{size} pt"));
            }
        });
    });
    ui.horizontal(|ui| {
        if ui.selectable_label(s.bold, egui::RichText::new("B").strong()).on_hover_text(tl!("Bold")).clicked() {
            s.bold = !s.bold;
        }
        if ui.selectable_label(s.italic, egui::RichText::new("I").italics()).on_hover_text(tl!("Italic")).clicked() {
            s.italic = !s.italic;
        }
        ui.separator();
        for (a, icon, tip) in [
            (TextAlign::Left, "align-left", tl!("Align left")),
            (TextAlign::Center, "align-center", tl!("Centre")),
            (TextAlign::Right, "align-right", tl!("Align right")),
            (TextAlign::Justify, "align-justify", tl!("Justify")),
        ] {
            if crate::icons::button(ui, icon, 26.0, s.align == a, tip).clicked() {
                s.align = a;
            }
        }
    });
    let c = s.color;
    if let Some(picked) = crate::comments::swatch_grid(ui, Some(c)) {
        s.color = picked;
    }
    ui.label(egui::RichText::new(tl!("Thai and Arabic use regular fallback fonts when available.")).small().color(t.text_faint));
    (s != *style).then_some(s)
}

/// How to use the tools, under the Add content list.
pub(crate) fn hint(ui: &mut egui::Ui, t: &Tokens) {
    ui.label(
        egui::RichText::new(
            tl!("Click on the page to add text; each click starts a new box, and ✓ finishes. Drag items to move them, drag a corner to resize, double-click text to edit it."),
        )
            .small()
            .color(t.text_faint),
    );
    ui.add_space(4.0);
}

impl crate::PdfCraftApp {
    /// Pick an image file for the active document, read it, and call `then` with its name and
    /// bytes: now when `save_override` answers (tests and automation never see a native dialog),
    /// otherwise on a later frame, and only if that document is still the active one.
    #[cfg(not(target_arch = "wasm32"))]
    fn pick_image(&mut self, title: &str, then: impl FnOnce(&mut Self, String, Vec<u8>) + Send + 'static) {
        let read = |app: &mut Self, path: std::path::PathBuf| match std::fs::read(&path) {
            Ok(bytes) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                then(app, name, bytes);
            }
            Err(e) => app.notify_fmt("Couldn't read {name}: {e}", &[("name", &path.display().to_string()), ("e", &e.to_string())]),
        };
        match self.save_override.clone() {
            Some(p) if p.ends_with(".png") || p.ends_with(".jpg") => read(self, p.into()),
            Some(_) => {}
            None => {
                let dialog = rfd::AsyncFileDialog::new()
                    .add_filter(tl!("Images"), &["png", "jpg", "jpeg", "tif", "tiff", "gif", "bmp", "jp2", "j2k", "jpx"])
                    .set_title(title);
                let target = self.active_ids().map(|(_, id)| id);
                self.ask_one(crate::pickers::Ask::File(dialog), target, read);
            }
        }
    }

    /// Edit a PDF ▸ Add content ▸ Image: pick a file and place it in the middle of the current page.
    pub fn add_image_dialog(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.pick_image(tl!("Choose an image"), |app, name, bytes| app.add_image(name, bytes));
        #[cfg(target_arch = "wasm32")]
        self.notify_tr("Adding images arrives on the web with file pickers for images");
    }

    /// Edit text & images ▸ Replace Image: pick a file to draw in a page image's place.
    pub(crate) fn replace_page_image_dialog(&mut self, page: usize, index: usize) {
        #[cfg(not(target_arch = "wasm32"))]
        self.pick_image(tl!("Replace image"), move |app, name, bytes| {
            app.apply_edit(Edit::EditPageImage {
                page,
                index,
                change: pdfcraft_engine::ImageEdit::Replace { name, bytes: std::sync::Arc::new(bytes) },
            });
        });
        #[cfg(target_arch = "wasm32")]
        self.notify_fmt(
            "Replacing images on page {p} arrives on the web with image pickers ({i})",
            &[("p", &(page + 1).to_string()), ("i", &index.to_string())],
        );
    }

    /// Edit text & images ▸ Save Image As.
    pub(crate) fn save_page_image(&mut self, page: usize, index: usize) {
        let Some((_, id)) = self.active_ids() else { return };
        if !self.may_copy(id) {
            return;
        }
        let file = self.session.get(id).map(|d| d.page_image_file(page, index));
        match file {
            Some(Ok((ext, bytes))) => {
                self.write_files(&[(format!("Image page {} #{}.{ext}", page + 1, index + 1), std::sync::Arc::new(bytes))], "Save image");
            }
            Some(Err(e)) => self.notify_fmt("Couldn't save the image: {e}", &[("e", &e.to_string())]),
            None => {}
        }
    }

    /// Click an image field: pick a picture for it.
    pub fn choose_field_image(&mut self, name: &str) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let name = name.to_string();
            self.pick_image(tl!("Select Icon"), move |app, _, bytes| {
                app.apply_edit(Edit::SetFieldImage { name, image: std::sync::Arc::new(bytes) });
            });
        }
        #[cfg(target_arch = "wasm32")]
        self.notify_fmt("{name}: choosing images arrives on the web with file pickers for images", &[("name", &name)]);
    }

    /// Edit image ▸ Replace: pick a file for the selected image.
    pub fn replace_image_dialog(&mut self, page: usize, index: usize) {
        #[cfg(not(target_arch = "wasm32"))]
        self.pick_image(tl!("Replace image"), move |app, name, bytes| {
            app.apply_edit(Edit::ReplaceImage { page, index, name, bytes: std::sync::Arc::new(bytes) });
        });
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (page, index);
            self.notify_tr("Replacing images arrives on the web with image file pickers");
        }
    }

    /// Place image `bytes` in the middle of the current page and select it.
    pub fn add_image(&mut self, name: String, bytes: Vec<u8>) {
        self.add_image_at(name, bytes, None);
    }

    /// Place image `bytes` on the current page (optionally at `rect` in display points) and select it.
    pub fn add_image_at(&mut self, name: String, bytes: Vec<u8>, rect: Option<[f64; 4]>) -> bool {
        let Some((i, id)) = self.active_ids() else { return false };
        let page = self.views[i].current;
        let before = self.session.get(id).map_or(0, |d| d.added.iter().filter(|a| a.page == page).count());
        if self.apply_edit(Edit::AddImage { page, rect, name, bytes: std::sync::Arc::new(bytes) }) {
            self.views[i].content.select_added = Some((page, before));
            self.views[i].content.selected = Some((page, before));
            self.views[i].image_selection = None;
            self.views[i].image_crop = None;
            self.left = crate::LeftPanel::Tool("edit");
            self.left_open = true;
            return true;
        }
        false
    }

    /// Save an added image to disk as PNG (respecting document copy permissions).
    pub(crate) fn save_added_image(&mut self, page: usize, index: usize) {
        let Some((_, id)) = self.active_ids() else { return };
        if !self.may_copy(id) {
            return;
        }
        let encoded = self
            .session
            .get(id)
            .map(|d| d.added_image_rgba(page, index).and_then(|(w, h, rgba)| crate::image_clipboard::encode_rgba_to_png(w, h, &rgba)));
        match encoded {
            Some(Ok(bytes)) => {
                self.write_files(&[(format!("Image page {} added #{}.png", page + 1, index + 1), std::sync::Arc::new(bytes))], "Save image");
            }
            Some(Err(e)) => self.notify_fmt("Couldn't save the image: {e}", &[("e", &e)]),
            None => {}
        }
    }

    /// Copy the currently selected page image or added image's real RGBA bitmap to the system clipboard.
    pub(crate) fn copy_selected_image_to_clipboard(&mut self) -> bool {
        let Some((vi, id)) = self.active_ids() else { return false };
        let target = if let Some(sel) = self.views[vi].image_selection.as_ref() {
            Some((false, sel.page, sel.index))
        } else if let Some((page, index)) = self.views[vi].content.selected {
            let is_img = self
                .session
                .get(id)
                .and_then(|d| d.added.iter().filter(|a| a.page == page).nth(index))
                .is_some_and(|a| matches!(a.content, AddedContent::Image(_)));
            is_img.then_some((true, page, index))
        } else {
            None
        };
        let Some((is_added, page, index)) = target else { return false };
        if !self.may_copy(id) {
            return true;
        }
        let decoded = self.session.get(id).map(|d| if is_added { d.added_image_rgba(page, index) } else { d.page_image_rgba(page, index) });
        match decoded {
            Some(Ok((w, h, rgba))) => match crate::image_clipboard::write_clipboard_image_rgba(w, h, &rgba) {
                Ok(()) => self.notify("Copied image to clipboard"),
                Err(e) => self.notify(format!("Couldn't copy image: {e}")),
            },
            Some(Err(e)) => self.notify(format!("Couldn't copy image: {e}")),
            None => {}
        }
        true
    }

    /// Duplicate the currently selected page image or added image with a `+18 pt, -18 pt` offset
    /// as a single undoable step.
    pub(crate) fn duplicate_selected_image(&mut self) -> bool {
        let Some((vi, id)) = self.active_ids() else { return false };
        if let Some(sel) = self.views[vi].image_selection.as_ref().map(|s| (s.page, s.index)) {
            let (page, index) = sel;
            if self.apply_edit(Edit::EditPageImage { page, index, change: pdfcraft_engine::ImageEdit::Duplicate { offset: [18.0, -18.0] } }) {
                self.views[vi].image_selection = Some(crate::edit_text_ui::ImageSelection::new(page, index + 1));
                self.views[vi].image_crop = None;
            }
            return true;
        }
        if let Some((page, index)) = self.views[vi].content.selected {
            let dup = self.session.get(id).and_then(|d| {
                let item = d.added.iter().filter(|a| a.page == page).nth(index)?;
                let AddedContent::Image(img) = &item.content else { return None };
                let pg = d.info.pages.get(page)?;
                let (w, h, rgba) = d.added_image_rgba(page, index).ok()?;
                let png = crate::image_clipboard::encode_rgba_to_png(w, h, &rgba).ok()?;
                let count = d.added.iter().filter(|a| a.page == page).count();
                let r = img.rect;
                let bw = (r[2] - r[0]).abs();
                let bh = (r[3] - r[1]).abs();
                let pw = f64::from(pg.width);
                let ph = f64::from(pg.height);
                let x0 = (r[0].min(r[2]) + 18.0).clamp(0.0, (pw - bw).max(0.0));
                let y0 = (r[1].min(r[3]) - 18.0).clamp(0.0, (ph - bh).max(0.0));
                let new_rect = [x0, y0, x0 + bw, y0 + bh];
                let styled = pdfcraft_engine::AddedImage { rect: new_rect, ..img.clone() };
                Some((count, new_rect, png, styled))
            });
            if let Some((before, new_rect, png, styled)) = dup {
                let needs_style = styled.rotation != 0
                    || styled.flip_h
                    || styled.flip_v
                    || styled.crop != [0.0; 4]
                    || (styled.opacity - 1.0).abs() > 1e-4
                    || styled.angle_deg.abs() > 1e-4
                    || styled.border_width > 1e-4;
                let add = Edit::AddImage { page, rect: Some(new_rect), name: "Duplicate.png".into(), bytes: std::sync::Arc::new(png) };
                let edit = if needs_style {
                    Edit::Batch {
                        label: "Duplicate image".into(),
                        edits: vec![add, Edit::UpdateContent { page, index: before, content: AddedContent::Image(styled) }],
                    }
                } else {
                    add
                };
                if self.apply_edit(edit) {
                    self.views[vi].content.select_added = Some((page, before));
                    self.views[vi].content.selected = Some((page, before));
                    self.views[vi].image_crop = None;
                }
                return true;
            }
        }
        false
    }

    /// Nudge the currently selected page image or added image by `(dx_view, dy_view)` in view points
    /// (`+x` right, `+y` down).
    pub(crate) fn nudge_selected_image(&mut self, dx_view: f64, dy_view: f64) -> bool {
        let Some((vi, id)) = self.active_ids() else { return false };
        if let Some((page, index)) = self.views[vi].image_selection.as_ref().map(|s| (s.page, s.index)) {
            let next_rect = self.session.get(id).and_then(|d| {
                let im = d.page_images(page).into_iter().nth(index)?;
                let offset = d.object_move_offset(page, [dx_view, dy_view]).ok()?;
                Some([im.rect[0] + offset[0], im.rect[1] + offset[1], im.rect[2] + offset[0], im.rect[3] + offset[1]])
            });
            if let Some(rect) = next_rect {
                self.apply_edit(Edit::EditPageImage { page, index, change: pdfcraft_engine::ImageEdit::Move(rect) });
            }
            return true;
        }
        if let Some((page, index)) = self.views[vi].content.selected {
            let next_content = self.session.get(id).and_then(|d| {
                let item = d.added.iter().filter(|a| a.page == page).nth(index)?;
                let AddedContent::Image(img) = &item.content else { return None };
                let r = img.rect;
                // Display space has +x right and +y UP, so invert dy_view.
                let moved = [r[0] + dx_view, r[1] - dy_view, r[2] + dx_view, r[3] - dy_view];
                Some(AddedContent::Image(pdfcraft_engine::AddedImage { rect: moved, ..img.clone() }))
            });
            if let Some(content) = next_content {
                self.apply_edit(Edit::UpdateContent { page, index, content });
                return true;
            }
        }
        false
    }
}
