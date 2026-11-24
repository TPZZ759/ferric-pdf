//! Same-page mixed selection in Edit a PDF. Source references belong to one document
//! generation; a drag previews geometry and commits one engine edit on release.

use std::collections::HashMap;

use egui::{Color32, Pos2, Rect, Stroke};
use pdfcraft_engine::{Document, Edit, EditableObject, MAX_MOVE_OBJECTS, ObjectKind, ObjectTarget, PathObject};
use pdfcraft_render::DocInfo;

use crate::canvas::{DocView, PageXform};

const BLUE: Color32 = Color32::from_rgb(0x14, 0x73, 0xE6);

#[derive(Default)]
pub(crate) struct ObjectSelection {
    generation: Option<u64>,
    cache: HashMap<usize, Result<Vec<EditableObject>, String>>,
    page: Option<usize>,
    selected: Vec<EditableObject>,
    gesture: Option<Gesture>,
    /// Expected geometry after our own edit, for remapping indexes that grouping can change.
    pending: Option<Vec<EditableObject>>,
    pub notice: Option<String>,
    pub hold_editor: bool,
    blocked_page: Option<usize>,
    input_blocked: bool,
    /// Vector shapes of the pages seen this generation (for picking and the properties panel).
    paths: HashMap<usize, Vec<PathObject>>,
    /// After our own edit the selection is found again by kind and number alone (not by place).
    pending_loose: bool,
    /// The panel's drafts: rotate-by angle, and the crop margins (left, top, right, bottom).
    pub rotate_degrees: Option<f32>,
    pub crop: Option<CropDraft>,
    pub colour_pending: Option<(bool, [u8; 3])>,
    /// Where the typed crop would cut (user space), drawn on the page while the panel is open.
    pub crop_preview: Option<[f64; 4]>,
    /// Active magnetic snap delta (screen pixels) and guides while dragging selected objects.
    snap_delta: Option<egui::Vec2>,
    snap_guides: Vec<crate::snap_guides::SnapGuide>,
}

/// Crop margins being typed for an image, in displayed points from each side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CropDraft {
    pub page: usize,
    pub index: usize,
    pub margins: [f32; 4],
}

#[derive(Clone, Copy)]
struct Gesture {
    /// Resizing the one selected shape by a corner: the opposite corner stays where it is.
    resize: Option<Pos2>,
    start: Pos2,
    now: Pos2,
    marquee: bool,
    additive: bool,
}

impl ObjectSelection {
    pub fn count(&self) -> usize {
        self.selected.len()
    }

    /// A preview belongs to the active, focused document. Returning from another tab or a
    /// modal must not turn a release that happened elsewhere into a document edit.
    pub fn set_input_blocked(&mut self, blocked: bool) {
        self.input_blocked = blocked;
        if blocked {
            self.gesture = None;
            self.blocked_page = None;
            self.snap_delta = None;
            self.snap_guides.clear();
        }
    }

    fn clear(&mut self) {
        self.page = None;
        self.selected.clear();
        self.gesture = None;
        self.pending = None;
        self.pending_loose = false;
        self.blocked_page = None;
        self.snap_delta = None;
        self.snap_guides.clear();
    }

    /// The selected objects (all on `page()`), for the properties panel.
    pub fn selected(&self) -> &[EditableObject] {
        &self.selected
    }

    pub fn page(&self) -> Option<usize> {
        self.page
    }

    /// Keep this selection through the edit about to be applied: the same kinds and numbers
    /// (`loose`), or the same places after it (`expected` rectangles).
    pub fn keep_through_edit(&mut self, loose: bool) {
        self.pending = Some(self.selected.clone());
        self.pending_loose = loose;
    }

    /// The page's vector shapes, read once per document generation.
    pub fn shapes(&mut self, doc: &Document, page: usize) -> &[PathObject] {
        if self.paths.len() >= 8 && !self.paths.contains_key(&page) {
            self.paths.clear();
        }
        self.paths.entry(page).or_insert_with(|| doc.path_objects(page))
    }

    pub fn prepare(&mut self, doc: &Document, enabled: bool, ctx: &egui::Context) {
        self.hold_editor = false;
        if !enabled {
            self.clear();
            return;
        }
        let generation = doc.edit_generation();
        if self.generation != Some(generation) {
            self.cache.clear();
            self.paths.clear();
            self.gesture = None;
            let loose = std::mem::take(&mut self.pending_loose);
            let expected = self.pending.take();
            let remapped = self.page.zip(expected).and_then(|(page, expected)| {
                let inventory = doc.editable_objects(page).ok()?;
                let mut out = Vec::new();
                for old in expected {
                    let mut matches = inventory.iter().filter(|o| {
                        o.target.kind == old.target.kind
                            && o.content_type == old.content_type
                            && if loose {
                                o.target == old.target
                            } else {
                                o.text == old.text && o.rect.iter().zip(old.rect).all(|(a, b)| (a - b).abs() < 0.01)
                            }
                    });
                    let object = matches.next()?;
                    if matches.next().is_some() || out.iter().any(|o: &EditableObject| o.target == object.target) {
                        return None;
                    }
                    out.push(object.clone());
                }
                Some(out)
            });
            if let Some(objects) = remapped {
                self.selected = objects;
            } else {
                self.clear();
            }
            self.generation = Some(generation);
        } else {
            // A refused edit keeps the generation and the original selection.
            self.pending = None;
        }
        if self.page.is_some() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.clear();
        }
    }

    fn inventory(&mut self, doc: &Document, page: usize) -> Result<Vec<EditableObject>, String> {
        if self.cache.len() >= 8 && !self.cache.contains_key(&page) {
            self.cache.clear();
        }
        self.cache.entry(page).or_insert_with(|| doc.editable_objects(page)).clone()
    }
}

fn screen(xf: &PageXform, info: &DocInfo, page: usize, object: &EditableObject) -> Rect {
    xf.user_rect(info, page, object.rect.map(|v| v as f32))
}

fn modified(ui: &egui::Ui) -> bool {
    ui.input(|i| {
        let modifiers = i
            .events
            .iter()
            .find_map(|e| match e {
                egui::Event::PointerButton { button: egui::PointerButton::Primary, pressed: true, modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or(i.modifiers);
        modifiers.shift || modifiers.ctrl || modifiers.command
    })
}

fn single(view: &DocView, page: usize) -> Option<ObjectTarget> {
    if let Some((_, index)) = view.content.selected.filter(|(p, _)| *p == page) {
        Some(ObjectTarget { kind: ObjectKind::Added, index })
    } else if let Some(s) = view.image_selection.as_ref().filter(|s| s.page == page) {
        Some(ObjectTarget { kind: ObjectKind::Image, index: s.index })
    } else {
        view.line_editor.as_ref().filter(|e| e.page == page).map(|e| ObjectTarget { kind: ObjectKind::Text, index: e.block })
    }
}

fn leave_single(view: &mut DocView) {
    view.content.selected = None;
    view.image_selection = None;
    view.line_editor = None;
    view.block_drag = None;
}

/// Returns true while group selection owns the interaction. Ordinary clicks still reach the
/// single-object text/resize tools. A text draft is finished or discarded through its editor.
pub(crate) fn page_input(ui: &egui::Ui, resp: &egui::Response, xf: &PageXform, page: usize, doc: &Document, view: &mut DocView) -> bool {
    // Group gestures pause while blocked; the single-object tools still draw their outlines
    // (an unfocused window keeps showing what can be edited) and take the clicks that reach them.
    if view.objects.input_blocked {
        return false;
    }
    if view.content.draft.is_some() || view.line_editor.as_ref().is_some_and(|e| e.has_changes()) {
        let blocked = view.objects.blocked_page == Some(page);
        let modifier_press = ui.input(|i| i.pointer.primary_pressed())
            && modified(ui)
            && ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| xf.rect.contains(p) && ui.clip_rect().contains(p));
        if blocked || modifier_press {
            view.objects.hold_editor = true;
            view.objects.blocked_page = ui.input(|i| i.pointer.primary_down()).then_some(page);
            if modifier_press {
                view.objects.notice = Some(tl!("Finish or discard the text being edited before selecting several objects.").into());
            }
            return true;
        }
        return false;
    }
    let mut selection = std::mem::take(&mut view.objects);
    let result = input(&mut selection, ui, resp, xf, page, doc, view);
    view.objects = selection;
    result
}

#[allow(clippy::too_many_arguments)]
fn input(s: &mut ObjectSelection, ui: &egui::Ui, resp: &egui::Response, xf: &PageXform, page: usize, doc: &Document, view: &mut DocView) -> bool {
    let (pointer, pressed, down) = ui.input(|i| (i.pointer.interact_pos(), i.pointer.primary_pressed(), i.pointer.primary_down()));
    let info = &doc.info;
    if s.page == Some(page)
        && s.gesture.is_none()
        && !s.selected.is_empty()
        && !ui.ctx().egui_wants_keyboard_input()
        && ui.input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
    {
        match delete_edit(page, &s.selected) {
            Ok(edit) => {
                s.clear();
                view.pending_edit = Some(edit);
            }
            Err(notice) => s.notice = Some(notice),
        }
        return true;
    }
    if s.page == Some(page)
        && let Some(mut gesture) = s.gesture
    {
        if let Some(p) = pointer {
            gesture.now = p;
            if let Some(fixed) = gesture.resize
                && ui.input(|i| i.modifiers.shift)
                && let Some(object) = s.selected.first()
            {
                // Shift keeps the shape's proportions: the larger relative change decides.
                let old = screen(xf, info, page, object);
                let (w0, h0) = (old.width().max(1.0), old.height().max(1.0));
                let (dx, dy) = ((p.x - fixed.x).abs() / w0, (p.y - fixed.y).abs() / h0);
                let k = dx.max(dy).max(0.02);
                gesture.now = Pos2::new(fixed.x + (p.x - fixed.x).signum() * w0 * k, fixed.y + (p.y - fixed.y).signum() * h0 * k);
            }
        }
        let alt_held = ui.input(|i| i.modifiers.alt);
        let mut snapped_view_delta = None;
        s.snap_delta = None;
        s.snap_guides.clear();
        if !gesture.marquee && gesture.resize.is_none() && !s.selected.is_empty() {
            let union_orig = s.selected.iter().fold(Rect::NOTHING, |r, o| r.union(screen(xf, info, page, o)));
            if union_orig.is_positive() {
                let orig_view = xf.screen_to_view_rect(union_orig);
                let raw_view = xf.screen_to_view_rect(union_orig.translate(gesture.now - gesture.start));
                let page_rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(xf.pw, xf.ph));
                let siblings: Vec<Rect> = s
                    .cache
                    .get(&page)
                    .and_then(|res| res.as_ref().ok())
                    .into_iter()
                    .flatten()
                    .filter(|o| !s.selected.iter().any(|sel| sel.target == o.target))
                    .map(|o| xf.screen_to_view_rect(screen(xf, info, page, o)))
                    .collect();
                let snap = crate::snap_guides::snap_rect(raw_view, page_rect, &siblings, alt_held);
                let snapped_screen = xf.view_rect_to_screen(snap.snapped_rect);
                s.snap_delta = Some(snapped_screen.min - union_orig.min);
                s.snap_guides = snap.guides;
                snapped_view_delta =
                    Some([f64::from(snap.snapped_rect.left() - orig_view.left()), f64::from(snap.snapped_rect.top() - orig_view.top())]);
            }
        }
        if !down {
            s.snap_delta = None;
            s.snap_guides.clear();
            if !gesture.marquee && gesture.start.distance(gesture.now) <= 3.0 && resp.double_clicked() {
                s.clear();
                return false;
            }
            s.gesture = None;
            if let Some(fixed) = gesture.resize {
                let (a, b) = (xf.screen_to_user(info, page, fixed), xf.screen_to_user(info, page, gesture.now));
                let new = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
                if let Some(object) = s.selected.first().filter(|o| o.target.kind == ObjectKind::Path && s.selected.len() == 1)
                    && new[2] - new[0] > 1.0
                    && new[3] - new[1] > 1.0
                    && view.pending_edit.is_none()
                {
                    let change = pdfcraft_engine::PathChange::Transform(pdfcraft_engine::rect_to_rect(object.rect, new));
                    let edit = Edit::EditPageShape { page, index: object.target.index, change };
                    s.keep_through_edit(true);
                    view.pending_edit = Some(edit);
                }
            } else if gesture.marquee {
                let area = Rect::from_two_pos(gesture.start, gesture.now).intersect(xf.rect);
                if !gesture.additive {
                    s.selected.clear();
                }
                if area.width() > 3.0
                    && area.height() > 3.0
                    && let Ok(objects) = s.inventory(doc, page)
                {
                    // The page's background artwork joins only when the area encloses it.
                    let candidates: Vec<_> = objects
                        .into_iter()
                        .filter(|o| {
                            let r = screen(xf, info, page, o);
                            area.intersects(r)
                                && !(o.target.kind == ObjectKind::Image && crate::edit_text_ui::is_background(xf, r) && !area.contains_rect(r))
                        })
                        .collect();
                    let mut selected = s.selected.clone();
                    for object in candidates {
                        if !selected.iter().any(|o| o.target == object.target) {
                            selected.push(object);
                        }
                    }
                    if selected.len() <= MAX_MOVE_OBJECTS {
                        s.selected = selected;
                    } else {
                        s.notice = Some(tl!("Select at most 1000 objects at a time.").into());
                    }
                }
                if s.selected.is_empty() {
                    s.clear();
                }
            } else if gesture.start.distance(gesture.now) > 3.0 && view.pending_edit.is_none() {
                let view_delta = snapped_view_delta.unwrap_or_else(|| {
                    let (a, b) = (xf.screen_to_view(gesture.start), xf.screen_to_view(gesture.now));
                    [f64::from(b.0 - a.0), f64::from(b.1 - a.1)]
                });
                match doc.object_move_offset(page, view_delta) {
                    Ok(offset) => {
                        let mut expected = s.selected.clone();
                        for object in &mut expected {
                            object.rect =
                                [object.rect[0] + offset[0], object.rect[1] + offset[1], object.rect[2] + offset[0], object.rect[3] + offset[1]];
                        }
                        s.pending = Some(expected);
                        view.pending_edit = Some(Edit::MoveObjects { page, objects: s.selected.iter().map(|o| o.target).collect(), offset });
                    }
                    Err(_) => s.notice = Some(tl!("These objects could not be moved. Select them again and try a smaller move.").into()),
                }
            }
        } else {
            s.gesture = Some(gesture);
        }
        ui.ctx().set_cursor_icon(if gesture.marquee {
            egui::CursorIcon::Crosshair
        } else if gesture.resize.is_some() {
            egui::CursorIcon::ResizeNwSe
        } else {
            egui::CursorIcon::Grabbing
        });
        return true;
    }
    let Some(p) = pointer.filter(|p| xf.rect.contains(*p) && ui.clip_rect().contains(*p) && resp.rect.contains(*p)) else {
        return s.page == Some(page) && !s.selected.is_empty();
    };
    if !pressed {
        if let Some(corner) = shape_corner(s, xf, info, page, p) {
            ui.ctx().set_cursor_icon(if corner.0 { egui::CursorIcon::ResizeNwSe } else { egui::CursorIcon::ResizeNeSw });
            return true;
        }
        if s.page == Some(page) && !s.selected.is_empty() {
            let union = s.selected.iter().fold(Rect::NOTHING, |r, o| r.union(screen(xf, info, page, o)));
            if union.contains(p) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            return true;
        }
        return false;
    }
    let objects = match s.inventory(doc, page) {
        Ok(objects) => objects,
        Err(_) => {
            if modified(ui) {
                s.notice = Some(tl!("This page contains objects that cannot be selected together.").into());
                return true;
            }
            return false;
        }
    };
    let additive = modified(ui);
    if !additive && let Some((_, fixed)) = shape_corner(s, xf, info, page, p) {
        s.gesture = Some(Gesture { start: p, now: p, marquee: false, additive: false, resize: Some(fixed) });
        return true;
    }
    // A page-sized background image must not hide editable labels or added notes.
    // Within each kind, prefer the last object as the ordinary single-item tools do.
    // The page's background artwork is picked only with Alt (see `edit_text_ui::is_background`).
    // (Only on a page with text: a page that is only a picture is picked as before.)
    let protect = !crate::edit_text_ui::alt_press(ui) && objects.iter().any(|o| o.target.kind == ObjectKind::Text);
    let hit = [ObjectKind::Added, ObjectKind::Text, ObjectKind::Image].into_iter().find_map(|kind| {
        objects.iter().rev().find(|o| {
            let r = screen(xf, info, page, o);
            o.target.kind == kind && r.expand(2.0).contains(p) && !(kind == ObjectKind::Image && protect && crate::edit_text_ui::is_background(xf, r))
        })
    });
    // A shape is picked by what it paints (its fill, or within a few pixels of its line), and
    // only when nothing else is under the pointer; a shape as large as the page is its
    // background and does not take the click.
    let shape = if hit.is_none() { shape_at(s, doc, xf, page, p, &objects) } else { None };
    let hit = hit.or(shape.as_ref());
    if additive {
        if s.page != Some(page) {
            s.clear();
            s.page = Some(page);
            if let Some(target) = single(view, page)
                && let Some(object) = objects.iter().find(|o| o.target == target)
            {
                s.selected.push(object.clone());
            }
        }
        if let Some(object) = hit {
            if let Some(index) = s.selected.iter().position(|o| o.target == object.target) {
                s.selected.remove(index);
            } else if s.selected.len() < MAX_MOVE_OBJECTS {
                s.selected.push(object.clone());
            } else {
                s.notice = Some(tl!("Select at most 1000 objects at a time.").into());
            }
        } else {
            s.gesture = Some(Gesture { start: p, now: p, marquee: true, additive: true, resize: None });
        }
        leave_single(view);
        view.current = page;
        return true;
    }
    if s.page == Some(page) && !s.selected.is_empty() {
        let union = s.selected.iter().fold(Rect::NOTHING, |r, o| r.union(screen(xf, info, page, o)));
        let on_selected = hit.as_ref().is_none_or(|h| s.selected.iter().any(|o| o.target == h.target));
        if union.contains(p) && on_selected && !resp.double_clicked() {
            s.gesture = Some(Gesture { start: p, now: p, marquee: false, additive: false, resize: None });
            return true;
        }
    }
    s.clear();
    if let Some(object) = shape.as_ref() {
        leave_single(view);
        s.page = Some(page);
        s.selected = vec![object.clone()];
        s.gesture = Some(Gesture { start: p, now: p, marquee: false, additive: false, resize: None });
        view.current = page;
        return true;
    }
    if hit.is_some() {
        return false;
    }
    leave_single(view);
    s.page = Some(page);
    s.gesture = Some(Gesture { start: p, now: p, marquee: true, additive: false, resize: None });
    view.current = page;
    true
}

/// Whether `p` is on a corner handle of the one selected shape: (the corner slants like a
/// top-left/bottom-right pair, the opposite corner that stays put).
fn shape_corner(s: &ObjectSelection, xf: &PageXform, info: &DocInfo, page: usize, p: Pos2) -> Option<(bool, Pos2)> {
    if s.page != Some(page) || s.selected.len() != 1 {
        return None;
    }
    let object = s.selected.first().filter(|o| o.target.kind == ObjectKind::Path)?;
    let r = screen(xf, info, page, object);
    let corners = [r.left_top(), r.right_top(), r.left_bottom(), r.right_bottom()];
    let k = corners.iter().position(|c| c.distance(p) < 8.0)?;
    Some((matches!(k, 0 | 3), corners[3 - k]))
}

/// The topmost shape that paints at screen point `p`, as an inventory item.
fn shape_at(s: &mut ObjectSelection, doc: &Document, xf: &PageXform, page: usize, p: Pos2, objects: &[EditableObject]) -> Option<EditableObject> {
    let pg = doc.info.pages.get(page)?;
    let (x, y) = xf.screen_to_view(p);
    let user = pg.view_to_user(x, y).map(f64::from);
    let tolerance = 3.0 * f64::from(pg.width / xf.rect.width().max(1.0));
    let crop = pg.crop.map(f64::from);
    let page_area = (crop[2] - crop[0]) * (crop[3] - crop[1]);
    let shapes = s.shapes(doc, page);
    let shape = shapes.iter().rev().find(|shape| {
        let r = shape.visible_rect;
        shape.editable && (r[2] - r[0]) * (r[3] - r[1]) < 0.9 * page_area && shape.contains(user, tolerance)
    })?;
    objects.iter().find(|o| o.target == ObjectTarget { kind: ObjectKind::Path, index: shape.index }).cloned()
}

/// The edit that deletes these objects: shapes, images and added items, each from the highest
/// number down so the numbers still to be used stay valid. Text paragraphs are not deleted.
pub(crate) fn delete_edit(page: usize, selected: &[EditableObject]) -> Result<Edit, String> {
    if selected.iter().any(|o| o.target.kind == ObjectKind::Text) {
        return Err(tl!("Text cannot be deleted with the selection; select only shapes and images.").into());
    }
    let mut edits = Vec::new();
    let numbers = |kind: ObjectKind| {
        let mut v: Vec<usize> = selected.iter().filter(|o| o.target.kind == kind).map(|o| o.target.index).collect();
        v.sort_unstable_by(|a, b| b.cmp(a));
        v
    };
    for index in numbers(ObjectKind::Path) {
        edits.push(Edit::EditPageShape { page, index, change: pdfcraft_engine::PathChange::Delete });
    }
    for index in numbers(ObjectKind::Image) {
        edits.push(Edit::EditPageImage { page, index, change: pdfcraft_engine::ImageEdit::Delete });
    }
    for index in numbers(ObjectKind::Added) {
        edits.push(Edit::DeleteContent { page, index });
    }
    match edits.len() {
        0 => Err(tl!("Select an object to delete.").into()),
        1 => Ok(edits.remove(0)),
        _ => Ok(Edit::Batch { label: tl!("Delete objects").into(), edits }),
    }
}

pub(crate) fn paint(painter: &egui::Painter, xf: &PageXform, page: usize, info: &DocInfo, selection: &ObjectSelection) {
    if let Some(crop) = selection.crop.filter(|c| c.page == page)
        && let Some(preview) = selection.crop_preview
    {
        let _ = crop;
        let keep = xf.user_rect(info, page, preview.map(|v| v as f32));
        painter.rect_filled(keep, 0.0, BLUE.gamma_multiply(0.10));
        painter.rect_stroke(keep, 0.0, Stroke::new(1.5, Color32::from_rgb(0xE0, 0x3E, 0x3E)), egui::StrokeKind::Outside);
    }
    if selection.page != Some(page) {
        return;
    }
    let resize = selection.gesture.and_then(|g| g.resize.map(|fixed| (fixed, g.now)));
    let delta = selection
        .snap_delta
        .or_else(|| selection.gesture.filter(|g| !g.marquee && g.resize.is_none()).map(|g| g.now - g.start))
        .unwrap_or(egui::Vec2::ZERO);
    if !selection.snap_guides.is_empty() {
        crate::snap_guides::paint_guides(painter, &selection.snap_guides, |pt| xf.view_point_to_screen(pt), crate::snap_guides::DEFAULT_GUIDE_COLOR);
    }
    let mut union = Rect::NOTHING;
    for object in &selection.selected {
        let mut rect = screen(xf, info, page, object).translate(delta);
        if let Some((fixed, now)) = resize {
            rect = Rect::from_two_pos(fixed, now);
        }
        painter.rect_filled(rect, 0.0, BLUE.gamma_multiply(0.05));
        painter.rect_stroke(rect, 0.0, Stroke::new(1.5, BLUE), egui::StrokeKind::Outside);
        union = union.union(rect);
    }
    if selection.selected.len() == 1 && resize.is_none() && selection.selected.first().is_some_and(|o| o.target.kind == ObjectKind::Path) {
        for c in [union.left_top(), union.right_top(), union.left_bottom(), union.right_bottom()] {
            painter.rect(Rect::from_center_size(c, egui::vec2(8.0, 8.0)), 0.0, Color32::WHITE, Stroke::new(1.0, BLUE), egui::StrokeKind::Middle);
        }
    }
    if selection.selected.len() > 1 {
        painter.rect_stroke(union.expand(4.0), 0.0, Stroke::new(1.0, BLUE.gamma_multiply(0.7)), egui::StrokeKind::Outside);
    }
    if let Some(g) = selection.gesture.filter(|g| g.marquee) {
        let area = Rect::from_two_pos(g.start, g.now).intersect(xf.rect);
        painter.rect_filled(area, 0.0, BLUE.gamma_multiply(0.08));
        painter.rect_stroke(area, 0.0, Stroke::new(1.0, BLUE), egui::StrokeKind::Outside);
    }
}

/// Keep the UI refusal actionable and translated; headless callers retain the detailed error.
pub(crate) fn move_error(error: &pdfcraft_engine::EditError) -> String {
    let detail = error.to_string();
    match detail.as_str() {
        "vertical text cannot be moved in a group" => tl!("Vertical text cannot be moved with this selection.").into(),
        "text used as a clipping path cannot be moved in a group" => tl!("Text used as a clipping path cannot be moved with this selection.").into(),
        _ => tl!("These objects could not be moved. Select them again and try a smaller move.").into(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn selection_labels_and_refusals_are_translated_in_every_catalog() {
        for language in crate::i18n::LANGUAGES.iter().filter(|l| !l.source.is_empty()) {
            let lang = crate::i18n::Lang::from_code(language.code).unwrap();
            for label in [
                "Drag the selection to move it. Esc clears the selection.",
                "Shift-click to select several objects. Drag empty space to select an area.",
                "Select at most 1000 objects at a time.",
                "Finish or discard the text being edited before selecting several objects.",
                "Move object",
                "Move objects",
                "Vertical text cannot be moved with this selection.",
                "Text used as a clipping path cannot be moved with this selection.",
                "These objects could not be moved. Select them again and try a smaller move.",
                "This page contains objects that cannot be selected together.",
            ] {
                assert_ne!(crate::i18n::tr(lang, label), label, "{}: {label}", language.code);
            }
            assert_ne!(crate::i18n::trn(lang, 2, "{n} object selected", "{n} objects selected"), "2 objects selected", "{}", language.code);
        }
    }
}
