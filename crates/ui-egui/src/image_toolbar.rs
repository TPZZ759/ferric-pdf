//! Interactive canvas UX for selected images: 8-handle resize, top rotation knob, live rotated
//! texture preview, floating contextual action bar, and interactive visual on-canvas crop mode.
//!
//! Pure geometry and egui painting/interaction helpers designed to be wired cleanly into
//! `canvas.rs`, `edit_text_ui.rs`, and `content_ui.rs`.

use std::f32::consts::TAU;

use egui::epaint::{Mesh, Vertex};
use egui::{
    Align2, Color32, CornerRadius, CursorIcon, Id, Margin, Order, Pos2, Rect, Sense, Shadow, Shape, Stroke, StrokeKind, TextureId, Vec2, pos2, vec2,
};

use crate::theme::{self, Tokens};
use crate::{icons, widgets};

/// Vertical distance (in logical pixels) from the top-center of an image selection box to the
/// centre of its circular rotation knob.
pub const ROTATE_STEM_OFFSET: f32 = 24.0;
/// Pointer hit radius (in logical pixels) around each resize handle and the rotation knob.
pub const HANDLE_HIT_RADIUS: f32 = 9.0;
/// Minimum allowed width or height (in logical pixels) while resizing an image.
pub const MIN_RESIZE_DIM: f32 = 12.0;
/// Gap (in logical pixels) between the target rectangle and a floating contextual toolbar.
pub const BAR_GAP: f32 = 10.0;
/// Minimum clearance from the canvas edges when clamping floating bars.
pub const BAR_MARGIN: f32 = 8.0;
/// Minimum normalized width or height span (`0.0..=1.0`) for an interactive crop region.
pub const CROP_MIN_SPAN: f32 = 0.04;

const ROTATE_KNOB_RADIUS: f32 = 8.5;
const CORNER_HANDLE_HALF: f32 = 4.25;
const EDGE_PILL_LONG: f32 = 14.0;
const EDGE_PILL_SHORT: f32 = 5.0;
const DEFAULT_TOOLBAR_SIZE: Vec2 = vec2(430.0, 36.0);
const DEFAULT_CROP_BAR_SIZE: Vec2 = vec2(450.0, 36.0);

/// Interactive handles around a selected image (8 resize handles + top rotation knob).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Rotate,
}

impl ImageHandle {
    /// All nine handles, with [`ImageHandle::Rotate`] first so it wins any tight hit-test.
    pub const ALL: [Self; 9] =
        [Self::Rotate, Self::TopLeft, Self::TopRight, Self::BottomRight, Self::BottomLeft, Self::Top, Self::Right, Self::Bottom, Self::Left];

    /// The eight resize handles (corners first, then edge midpoints).
    pub const RESIZE_HANDLES: [Self; 8] =
        [Self::TopLeft, Self::TopRight, Self::BottomRight, Self::BottomLeft, Self::Top, Self::Right, Self::Bottom, Self::Left];

    /// Whether this handle sits on one of the four corners.
    pub fn is_corner(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopRight | Self::BottomRight | Self::BottomLeft)
    }

    /// Whether this handle sits on the midpoint of one of the four edges.
    pub fn is_edge(self) -> bool {
        matches!(self, Self::Top | Self::Right | Self::Bottom | Self::Left)
    }

    /// Screen-space centre of this handle on `rect`.
    pub fn position(self, rect: Rect) -> Pos2 {
        match self {
            Self::TopLeft => rect.left_top(),
            Self::Top => pos2(rect.center().x, rect.top()),
            Self::TopRight => rect.right_top(),
            Self::Right => pos2(rect.right(), rect.center().y),
            Self::BottomRight => rect.right_bottom(),
            Self::Bottom => pos2(rect.center().x, rect.bottom()),
            Self::BottomLeft => rect.left_bottom(),
            Self::Left => pos2(rect.left(), rect.center().y),
            Self::Rotate => pos2(rect.center().x, rect.top() - ROTATE_STEM_OFFSET),
        }
    }
}

/// Hit-test all 8 resize handles plus the top rotation knob with a generous [`HANDLE_HIT_RADIUS`].
///
/// Returns the closest handle within [`HANDLE_HIT_RADIUS`] of `pointer` (preferring `Rotate`, then
/// corners, then edges on exact distance ties).
pub fn hit_test_handle(rect: Rect, pointer: Pos2) -> Option<ImageHandle> {
    if !rect.is_finite() || !pointer.x.is_finite() || !pointer.y.is_finite() {
        return None;
    }
    let mut best: Option<(ImageHandle, f32)> = None;
    for handle in ImageHandle::ALL {
        let dist = handle.position(rect).distance(pointer);
        if dist <= HANDLE_HIT_RADIUS && best.is_none_or(|(_, d)| dist < d - 1e-4) {
            best = Some((handle, dist));
        }
    }
    best.map(|(h, _)| h)
}

/// Hit-test only the 8 resize handles (used during on-canvas visual crop mode).
fn hit_test_crop_handle(rect: Rect, pointer: Pos2) -> Option<ImageHandle> {
    if !rect.is_finite() || !pointer.x.is_finite() || !pointer.y.is_finite() {
        return None;
    }
    let mut best: Option<(ImageHandle, f32)> = None;
    for handle in ImageHandle::RESIZE_HANDLES {
        let dist = handle.position(rect).distance(pointer);
        if dist <= HANDLE_HIT_RADIUS && best.is_none_or(|(_, d)| dist < d - 1e-4) {
            best = Some((handle, dist));
        }
    }
    best.map(|(h, _)| h)
}

/// Pointer cursor icon matching `handle`.
pub fn cursor_for_handle(handle: ImageHandle) -> CursorIcon {
    match handle {
        ImageHandle::TopLeft | ImageHandle::BottomRight => CursorIcon::ResizeNwSe,
        ImageHandle::TopRight | ImageHandle::BottomLeft => CursorIcon::ResizeNeSw,
        ImageHandle::Top | ImageHandle::Bottom => CursorIcon::ResizeVertical,
        ImageHandle::Left | ImageHandle::Right => CursorIcon::ResizeHorizontal,
        ImageHandle::Rotate => CursorIcon::Grab,
    }
}

/// Compute the resized rectangle while dragging `handle` from `start` to `now`.
///
/// - Corner handles preserve `orig`'s exact aspect ratio by default; pass `free_aspect = true`
///   (e.g. while holding `Shift`) to unlock free stretching.
/// - Edge midpoint handles resize cleanly along one axis only.
/// - Every resize clamps width and height to at least [`MIN_RESIZE_DIM`] (`12.0 px`).
pub fn compute_resized_rect(orig: Rect, handle: ImageHandle, start: Pos2, now: Pos2, free_aspect: bool) -> Rect {
    if handle == ImageHandle::Rotate || !orig.is_finite() || !start.x.is_finite() || !start.y.is_finite() || !now.x.is_finite() || !now.y.is_finite()
    {
        return orig;
    }
    let d = now - start;
    match handle {
        ImageHandle::Left => {
            let left = (orig.left() + d.x).min(orig.right() - MIN_RESIZE_DIM);
            Rect::from_min_max(pos2(left, orig.top()), orig.right_bottom())
        }
        ImageHandle::Right => {
            let right = (orig.right() + d.x).max(orig.left() + MIN_RESIZE_DIM);
            Rect::from_min_max(orig.left_top(), pos2(right, orig.bottom()))
        }
        ImageHandle::Top => {
            let top = (orig.top() + d.y).min(orig.bottom() - MIN_RESIZE_DIM);
            Rect::from_min_max(pos2(orig.left(), top), orig.right_bottom())
        }
        ImageHandle::Bottom => {
            let bottom = (orig.bottom() + d.y).max(orig.top() + MIN_RESIZE_DIM);
            Rect::from_min_max(orig.left_top(), pos2(orig.right(), bottom))
        }
        ImageHandle::TopLeft | ImageHandle::TopRight | ImageHandle::BottomRight | ImageHandle::BottomLeft => {
            let left = matches!(handle, ImageHandle::TopLeft | ImageHandle::BottomLeft);
            let top = matches!(handle, ImageHandle::TopLeft | ImageHandle::TopRight);
            let anchor = pos2(if left { orig.right() } else { orig.left() }, if top { orig.bottom() } else { orig.top() });
            let orig_w = orig.width().max(MIN_RESIZE_DIM);
            let orig_h = orig.height().max(MIN_RESIZE_DIM);
            let raw_w = if left { orig_w - d.x } else { orig_w + d.x };
            let raw_h = if top { orig_h - d.y } else { orig_h + d.y };
            let (w, h) = if free_aspect {
                (raw_w.max(MIN_RESIZE_DIM), raw_h.max(MIN_RESIZE_DIM))
            } else {
                let min_scale = (MIN_RESIZE_DIM / orig_w).max(MIN_RESIZE_DIM / orig_h);
                let kx = raw_w / orig_w;
                let ky = raw_h / orig_h;
                let dominant = if (kx - 1.0).abs() >= (ky - 1.0).abs() { kx } else { ky };
                let scale = dominant.max(min_scale);
                (orig_w * scale, orig_h * scale)
            };
            let min_x = if left { anchor.x - w } else { anchor.x };
            let max_x = if left { anchor.x } else { anchor.x + w };
            let min_y = if top { anchor.y - h } else { anchor.y };
            let max_y = if top { anchor.y } else { anchor.y + h };
            Rect::from_min_max(pos2(min_x, min_y), pos2(max_x, max_y))
        }
        ImageHandle::Rotate => orig,
    }
}

/// Compute clockwise rotation delta in degrees around `center` from pointer `start` to `now`.
///
/// Output is normalized to `(-180.0, 180.0]`. When `snap_15` is `true` (e.g. `Shift` held),
/// the angle snaps to exact `15°` increments.
pub fn compute_rotation_degrees(center: Pos2, start: Pos2, now: Pos2, snap_15: bool) -> f32 {
    if !center.x.is_finite() || !center.y.is_finite() || !start.x.is_finite() || !start.y.is_finite() || !now.x.is_finite() || !now.y.is_finite() {
        return 0.0;
    }
    let v0 = start - center;
    let v1 = now - center;
    if v0.length_sq() < 1e-6 || v1.length_sq() < 1e-6 {
        return 0.0;
    }
    let a0 = v0.y.atan2(v0.x);
    let a1 = v1.y.atan2(v1.x);
    let mut deg = ((a1 - a0).to_degrees() + 180.0).rem_euclid(360.0) - 180.0;
    if (deg + 180.0).abs() < 1e-4 {
        deg = 180.0;
    }
    if snap_15 {
        deg = (deg / 15.0).round() * 15.0;
    }
    if deg.abs() < 1e-4 { 0.0 } else { deg }
}

/// Paint a crisp selection frame, 4 corner squares, 4 edge pill handles, top rotation stem +
/// circular knob with rotate glyph, and an optional live floating badge (e.g. `"124 × 82 mm · 248 DPI"`
/// or `"15°"`).
pub fn paint_image_selection(painter: &egui::Painter, rect: Rect, accent: Color32, active_handle: Option<ImageHandle>, live_badge: Option<&str>) {
    if !rect.is_finite() || !rect.is_positive() {
        return;
    }
    let shadow_col = Color32::from_black_alpha(48);

    // Subtle white halo behind the accent frame so selection edges read clearly over dark images.
    painter.rect_stroke(rect, CornerRadius::ZERO, Stroke::new(3.0, Color32::from_white_alpha(150)), StrokeKind::Middle);
    painter.rect_stroke(rect, CornerRadius::ZERO, Stroke::new(1.5, accent), StrokeKind::Middle);

    // Top rotation stem + circular knob.
    let top_mid = pos2(rect.center().x, rect.top());
    let knob_center = ImageHandle::Rotate.position(rect);
    let rotate_active = active_handle == Some(ImageHandle::Rotate);
    let knob_r = if rotate_active { ROTATE_KNOB_RADIUS + 1.0 } else { ROTATE_KNOB_RADIUS };
    let stem_top = pos2(knob_center.x, knob_center.y + knob_r);
    painter.line_segment([top_mid, stem_top], Stroke::new(2.5, Color32::from_white_alpha(150)));
    painter.line_segment([top_mid, stem_top], Stroke::new(1.5, accent));

    painter.circle_filled(knob_center + vec2(0.0, 1.0), knob_r + 0.5, shadow_col);
    let (knob_fill, knob_stroke, glyph_col) =
        if rotate_active { (accent, Stroke::new(1.5, Color32::WHITE), Color32::WHITE) } else { (Color32::WHITE, Stroke::new(1.5, accent), accent) };
    painter.circle(knob_center, knob_r, knob_fill, knob_stroke);
    paint_rotate_glyph(painter, knob_center, knob_r * 0.48, glyph_col);

    // 4 edge midpoint pill handles.
    for handle in [ImageHandle::Top, ImageHandle::Right, ImageHandle::Bottom, ImageHandle::Left] {
        let active = active_handle == Some(handle);
        let horizontal = matches!(handle, ImageHandle::Top | ImageHandle::Bottom);
        let boost = if active { 1.5 } else { 0.0 };
        let size = if horizontal {
            vec2(EDGE_PILL_LONG + boost * 2.0, EDGE_PILL_SHORT + boost)
        } else {
            vec2(EDGE_PILL_SHORT + boost, EDGE_PILL_LONG + boost * 2.0)
        };
        let r = Rect::from_center_size(handle.position(rect), size);
        let radius = CornerRadius::same(((size.x.min(size.y)) * 0.5).ceil() as u8);
        painter.rect_filled(r.translate(vec2(0.0, 1.0)), radius, shadow_col);
        let (fill, stroke) = if active { (accent, Stroke::new(1.5, Color32::WHITE)) } else { (Color32::WHITE, Stroke::new(1.5, accent)) };
        painter.rect(r, radius, fill, stroke, StrokeKind::Outside);
    }

    // 4 corner square handles.
    for handle in [ImageHandle::TopLeft, ImageHandle::TopRight, ImageHandle::BottomRight, ImageHandle::BottomLeft] {
        let active = active_handle == Some(handle);
        let half = if active { CORNER_HANDLE_HALF + 1.0 } else { CORNER_HANDLE_HALF };
        let r = Rect::from_center_size(handle.position(rect), Vec2::splat(half * 2.0));
        painter.rect_filled(r.translate(vec2(0.0, 1.0)), CornerRadius::same(2), shadow_col);
        let (fill, stroke) = if active { (accent, Stroke::new(1.5, Color32::WHITE)) } else { (Color32::WHITE, Stroke::new(1.5, accent)) };
        painter.rect(r, CornerRadius::same(2), fill, stroke, StrokeKind::Outside);
    }

    // Optional live floating dimension / DPI / angle badge below the selection.
    if let Some(badge) = live_badge.filter(|s| !s.trim().is_empty()) {
        let font = theme::semibold(11.5);
        let galley = painter.layout_no_wrap(badge.to_owned(), font, Color32::WHITE);
        let pad = vec2(9.0, 4.0);
        let badge_size = galley.size() + pad * 2.0;
        let anchor = pos2(rect.center().x, rect.bottom() + 12.0 + badge_size.y * 0.5);
        let badge_rect = Rect::from_center_size(anchor, badge_size);
        painter.rect_filled(badge_rect.translate(vec2(0.0, 1.5)), CornerRadius::same(10), Color32::from_black_alpha(64));
        painter.rect(
            badge_rect,
            CornerRadius::same(10),
            Color32::from_rgba_unmultiplied(22, 26, 34, 235),
            Stroke::new(1.0, Color32::from_white_alpha(28)),
            StrokeKind::Inside,
        );
        painter.galley(badge_rect.min + pad, galley, Color32::WHITE);
    }
}

/// Draw a crisp circular clockwise rotation arrow glyph inside the rotation knob.
fn paint_rotate_glyph(painter: &egui::Painter, center: Pos2, radius: f32, color: Color32) {
    const SEGMENTS: usize = 12;
    let start_angle = -TAU * 0.35;
    let sweep = TAU * 0.72;
    let mut pts = Vec::with_capacity(SEGMENTS + 1);
    for i in 0..=SEGMENTS {
        let t = i as f32 / SEGMENTS as f32;
        let a = start_angle + sweep * t;
        pts.push(pos2(center.x + radius * a.cos(), center.y + radius * a.sin()));
    }
    let stroke = Stroke::new(1.4, color);
    painter.add(Shape::line(pts.clone(), stroke));
    if let Some(&tip) = pts.last() {
        let end_a = start_angle + sweep;
        // Tangent pointing clockwise along the arc, plus two arrowhead barbs.
        let tangent = vec2(-end_a.sin(), end_a.cos());
        let radial = vec2(end_a.cos(), end_a.sin());
        let barb_len = (radius * 0.62).max(2.2);
        let p1 = tip - tangent * barb_len + radial * (barb_len * 0.55);
        let p2 = tip - tangent * barb_len - radial * (barb_len * 0.65);
        painter.line_segment([tip, p1], stroke);
        painter.line_segment([tip, p2], stroke);
    }
}

/// Paint a real rotated/resized textured mesh of the selected image while dragging, resizing, or
/// rotating, replacing hollow wireframe boxes with live pixel feedback.
pub fn paint_live_texture_preview(painter: &egui::Painter, tex_id: TextureId, rect: Rect, angle_rad: f32, opacity: f32) {
    if !rect.is_finite() || !rect.is_positive() || !angle_rad.is_finite() || !opacity.is_finite() {
        return;
    }
    let alpha = opacity.clamp(0.0, 1.0);
    if alpha <= 0.001 {
        return;
    }
    let center = rect.center();
    let (sin, cos) = angle_rad.sin_cos();
    let rotate = |p: Pos2| -> Pos2 {
        let d = p - center;
        pos2(center.x + d.x * cos - d.y * sin, center.y + d.x * sin + d.y * cos)
    };
    let tint = Color32::WHITE.gamma_multiply(alpha);
    let mut mesh = Mesh::with_texture(tex_id);
    mesh.vertices = vec![
        Vertex { pos: rotate(rect.left_top()), uv: pos2(0.0, 0.0), color: tint },
        Vertex { pos: rotate(rect.right_top()), uv: pos2(1.0, 0.0), color: tint },
        Vertex { pos: rotate(rect.right_bottom()), uv: pos2(1.0, 1.0), color: tint },
        Vertex { pos: rotate(rect.left_bottom()), uv: pos2(0.0, 1.0), color: tint },
    ];
    mesh.indices = vec![0, 1, 2, 0, 2, 3];
    painter.add(Shape::mesh(mesh));
}

/// Structured user actions emitted by [`show_floating_toolbar`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageToolbarAction {
    ToggleCrop,
    RotateCw,
    RotateCcw,
    FlipH,
    FlipV,
    QuickRemoveBg,
    OpenAdjust,
    Replace,
    Duplicate,
    CopyImage,
    BringForward,
    SendBackward,
    SaveAs,
    Delete,
}

/// Computed screen placement for a floating contextual bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToolbarPlacement {
    /// Top-left screen position of the floating pill.
    pub pos: Pos2,
    /// `true` when placed above `target_rect`; `false` when placed below.
    pub placed_above: bool,
}

/// Compute the top-left position for a floating bar anchored to `target_rect` inside `canvas_rect`.
///
/// Prefers hovering [`BAR_GAP`] above `target_rect` when `prefer_above` is `true` (flipping below
/// near the top edge), or [`BAR_GAP`] below when `prefer_above` is `false` (flipping above near the
/// bottom edge). Always clamps within `canvas_rect` inset by [`BAR_MARGIN`].
pub fn compute_toolbar_placement(target_rect: Rect, bar_size: Vec2, canvas_rect: Rect, prefer_above: bool) -> ToolbarPlacement {
    let bw = bar_size.x.max(1.0);
    let bh = bar_size.y.max(1.0);

    let min_x = canvas_rect.left() + BAR_MARGIN;
    let max_x = (canvas_rect.right() - BAR_MARGIN - bw).max(min_x);
    let x = (target_rect.center().x - bw * 0.5).clamp(min_x, max_x);

    let min_y = canvas_rect.top() + BAR_MARGIN;
    let max_y = (canvas_rect.bottom() - BAR_MARGIN - bh).max(min_y);

    let above_y = target_rect.top() - BAR_GAP - bh;
    let below_y = target_rect.bottom() + BAR_GAP;

    let (raw_y, placed_above) = if prefer_above {
        if above_y >= min_y || below_y > max_y { (above_y, true) } else { (below_y, false) }
    } else if below_y <= max_y || above_y < min_y {
        (below_y, false)
    } else {
        (above_y, true)
    };

    ToolbarPlacement { pos: pos2(x, raw_y.clamp(min_y, max_y)), placed_above }
}

fn vertical_rule(ui: &mut egui::Ui, t: &Tokens) {
    let (rect, _) = ui.allocate_exact_size(vec2(5.0, 18.0), Sense::hover());
    let x = rect.center().x;
    ui.painter().line_segment([pos2(x, rect.top() + 1.0), pos2(x, rect.bottom() - 1.0)], Stroke::new(1.0, t.divider));
}

/// Elevated pill toolbar hovering above the selected image with 1-click crop, rotate, flip,
/// remove-background, adjust, arrange, copy, replace, save, and delete controls.
pub fn show_floating_toolbar(
    ctx: &egui::Context,
    id: Id,
    image_rect: Rect,
    canvas_rect: Rect,
    is_raster: bool,
    crop_active: bool,
    t: &Tokens,
) -> Option<ImageToolbarAction> {
    let size_key = id.with("measured-size");
    let bar_size = ctx.data(|d| d.get_temp::<Vec2>(size_key)).unwrap_or(DEFAULT_TOOLBAR_SIZE);
    // Clear the rotation knob when not cropping so the pill never sits over the knob.
    let anchor_rect = if crop_active {
        image_rect
    } else {
        Rect::from_min_max(pos2(image_rect.left(), image_rect.top() - ROTATE_STEM_OFFSET - ROTATE_KNOB_RADIUS), image_rect.max)
    };
    let placement = compute_toolbar_placement(anchor_rect, bar_size, canvas_rect, true);

    let mut action: Option<ImageToolbarAction> = None;
    let frame = egui::Frame::new()
        .fill(t.card)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(CornerRadius::same(18))
        .inner_margin(Margin::symmetric(8, 4))
        .shadow(Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(46) });

    let area_resp = egui::Area::new(id).order(Order::Foreground).fixed_pos(placement.pos).constrain_to(canvas_rect).show(ctx, |ui| {
        frame.show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
            ui.horizontal(|ui| {
                // Group 1: Crop, Adjust, Quick Remove White BG.
                if ui.add_enabled_ui(is_raster, |ui| icons::button(ui, "crop", 26.0, crop_active, "Crop image")).inner.clicked() {
                    action = Some(ImageToolbarAction::ToggleCrop);
                }
                if ui.add_enabled_ui(is_raster, |ui| icons::button(ui, "sliders-horizontal", 26.0, false, "Adjust image")).inner.clicked() {
                    action = Some(ImageToolbarAction::OpenAdjust);
                }
                if ui.add_enabled_ui(is_raster, |ui| icons::button(ui, "eraser", 26.0, false, "Remove white background")).inner.clicked() {
                    action = Some(ImageToolbarAction::QuickRemoveBg);
                }

                vertical_rule(ui, t);

                // Group 2: Rotate & Flip.
                if icons::button(ui, "rotate-ccw", 26.0, false, "Rotate counterclockwise").clicked() {
                    action = Some(ImageToolbarAction::RotateCcw);
                }
                if icons::button(ui, "rotate-cw", 26.0, false, "Rotate clockwise").clicked() {
                    action = Some(ImageToolbarAction::RotateCw);
                }
                if icons::button(ui, "flip-horizontal-2", 26.0, false, "Flip horizontal").clicked() {
                    action = Some(ImageToolbarAction::FlipH);
                }
                if icons::button(ui, "flip-vertical-2", 26.0, false, "Flip vertical").clicked() {
                    action = Some(ImageToolbarAction::FlipV);
                }

                vertical_rule(ui, t);

                // Group 3: Layer order & object operations.
                if icons::button(ui, "chevron-up", 26.0, false, "Bring forward").clicked() {
                    action = Some(ImageToolbarAction::BringForward);
                }
                if icons::button(ui, "chevron-down", 26.0, false, "Send backward").clicked() {
                    action = Some(ImageToolbarAction::SendBackward);
                }
                if icons::button(ui, "copy-plus", 26.0, false, "Duplicate image").clicked() {
                    action = Some(ImageToolbarAction::Duplicate);
                }
                if ui.add_enabled_ui(is_raster, |ui| icons::button(ui, "copy", 26.0, false, "Copy image")).inner.clicked() {
                    action = Some(ImageToolbarAction::CopyImage);
                }
                if icons::button(ui, "replace", 26.0, false, "Replace image").clicked() {
                    action = Some(ImageToolbarAction::Replace);
                }
                if ui.add_enabled_ui(is_raster, |ui| icons::button(ui, "save", 26.0, false, "Save image as…")).inner.clicked() {
                    action = Some(ImageToolbarAction::SaveAs);
                }

                vertical_rule(ui, t);

                // Group 4: Delete.
                if icons::button(ui, "trash-2", 26.0, false, "Delete image").clicked() {
                    action = Some(ImageToolbarAction::Delete);
                }
            });
        });
    });

    let measured = area_resp.response.rect.size();
    if measured.x > 10.0 && measured.y > 10.0 {
        ctx.data_mut(|d| d.insert_temp(size_key, measured));
    }
    action
}

/// Aspect-ratio presets for interactive on-canvas visual crop mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CropAspectPreset {
    #[default]
    Free,
    Original,
    Square1x1,
    Photo4x3,
    Wide16x9,
}

impl CropAspectPreset {
    pub const ALL: [Self; 5] = [Self::Free, Self::Original, Self::Square1x1, Self::Photo4x3, Self::Wide16x9];

    pub fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Original => "Original",
            Self::Square1x1 => "1:1",
            Self::Photo4x3 => "4:3",
            Self::Wide16x9 => "16:9",
        }
    }

    /// Target visual `width / height` ratio given the source image's dimensions, or `None` for freeform.
    pub fn ratio(self, img_w: f32, img_h: f32) -> Option<f32> {
        match self {
            Self::Free => None,
            Self::Original => (img_w > 0.0 && img_h > 0.0).then_some(img_w / img_h),
            Self::Square1x1 => Some(1.0),
            Self::Photo4x3 => Some(4.0 / 3.0),
            Self::Wide16x9 => Some(16.0 / 9.0),
        }
    }
}

/// Live state for interactive on-canvas visual cropping of a single image.
#[derive(Clone, Debug, PartialEq)]
pub struct InteractiveCropState {
    pub page: usize,
    pub target_key: u64,
    pub image_rect_view: Rect,
    /// Normalized `[left, top, right, bottom]` inside `0.0..=1.0`.
    pub crop_norm: [f32; 4],
    pub aspect: CropAspectPreset,
    pub active_handle: Option<ImageHandle>,
    pub drag_start: Option<(Pos2, [f32; 4])>,
}

impl InteractiveCropState {
    /// Start an interactive crop session covering the full image (`[0, 0, 1, 1]`).
    pub fn new(page: usize, target_key: u64, image_rect_view: Rect) -> Self {
        Self {
            page,
            target_key,
            image_rect_view,
            crop_norm: [0.0, 0.0, 1.0, 1.0],
            aspect: CropAspectPreset::Free,
            active_handle: None,
            drag_start: None,
        }
    }

    /// Reset the crop box back to the full image and freeform aspect ratio.
    pub fn reset(&mut self) {
        self.crop_norm = [0.0, 0.0, 1.0, 1.0];
        self.aspect = CropAspectPreset::Free;
        self.active_handle = None;
        self.drag_start = None;
    }

    /// Whether the user has trimmed at least one side of the image.
    pub fn is_cropped(&self) -> bool {
        self.crop_norm[0] > 1e-4 || self.crop_norm[1] > 1e-4 || self.crop_norm[2] < 1.0 - 1e-4 || self.crop_norm[3] < 1.0 - 1e-4
    }

    /// Map [`Self::crop_norm`] into `image_rect` (screen space or page-view space).
    pub fn crop_rect_in(&self, image_rect: Rect) -> Rect {
        let [l, t, r, b] = self.crop_norm;
        let w = image_rect.width();
        let h = image_rect.height();
        Rect::from_min_max(pos2(image_rect.left() + l * w, image_rect.top() + t * h), pos2(image_rect.left() + r * w, image_rect.top() + b * h))
    }

    /// Active crop rectangle in view-space coordinates.
    pub fn crop_rect_view(&self) -> Rect {
        self.crop_rect_in(self.image_rect_view)
    }

    /// Switch the aspect preset and fit the current crop rectangle (centred) to match it.
    pub fn set_aspect(&mut self, preset: CropAspectPreset) {
        self.aspect = preset;
        let Some(target_ratio) = preset.ratio(self.image_rect_view.width().max(1.0), self.image_rect_view.height().max(1.0)) else {
            return;
        };
        let img_w = self.image_rect_view.width().max(1.0);
        let img_h = self.image_rect_view.height().max(1.0);
        // Normalized ratio: (span_x * img_w) / (span_y * img_h) = target_ratio.
        let norm_ratio = target_ratio * (img_h / img_w);
        let [l, t, r, b] = self.crop_norm;
        let cx = (l + r) * 0.5;
        let cy = (t + b) * 0.5;
        let cur_w = (r - l).max(CROP_MIN_SPAN);
        let cur_h = (b - t).max(CROP_MIN_SPAN);

        let (mut new_w, mut new_h) = if cur_w / cur_h > norm_ratio { (cur_h * norm_ratio, cur_h) } else { (cur_w, cur_w / norm_ratio) };
        // Ensure both spans meet CROP_MIN_SPAN and fit within [0, 1].
        if new_w < CROP_MIN_SPAN {
            new_w = CROP_MIN_SPAN;
            new_h = new_w / norm_ratio;
        }
        if new_h < CROP_MIN_SPAN {
            new_h = CROP_MIN_SPAN;
            new_w = new_h * norm_ratio;
        }
        if new_w > 1.0 {
            new_w = 1.0;
            new_h = (new_w / norm_ratio).clamp(CROP_MIN_SPAN, 1.0);
        }
        if new_h > 1.0 {
            new_h = 1.0;
            new_w = (new_h * norm_ratio).clamp(CROP_MIN_SPAN, 1.0);
        }
        let nl = (cx - new_w * 0.5).clamp(0.0, (1.0 - new_w).max(0.0));
        let nt = (cy - new_h * 0.5).clamp(0.0, (1.0 - new_h).max(0.0));
        self.crop_norm = [nl, nt, (nl + new_w).min(1.0), (nt + new_h).min(1.0)];
    }

    /// Process pointer state for interactive crop handle dragging and interior panning.
    ///
    /// Returns the suggested [`CursorIcon`] when hovering or dragging a crop handle or region.
    pub fn handle_pointer(
        &mut self,
        image_screen_rect: Rect,
        pointer: Option<Pos2>,
        primary_pressed: bool,
        primary_down: bool,
    ) -> Option<CursorIcon> {
        let img_w = image_screen_rect.width();
        let img_h = image_screen_rect.height();
        if !image_screen_rect.is_finite() || img_w <= 1.0 || img_h <= 1.0 {
            self.active_handle = None;
            self.drag_start = None;
            return None;
        }
        let crop_screen = self.crop_rect_in(image_screen_rect);

        if !primary_down {
            self.active_handle = None;
            self.drag_start = None;
            if let Some(p) = pointer {
                if let Some(h) = hit_test_crop_handle(crop_screen, p) {
                    return Some(cursor_for_handle(h));
                }
                if crop_screen.contains(p) && self.is_cropped() {
                    return Some(CursorIcon::Grab);
                }
            }
            return None;
        }

        if primary_pressed && let Some(p) = pointer {
            if let Some(h) = hit_test_crop_handle(crop_screen, p) {
                self.active_handle = Some(h);
                self.drag_start = Some((p, self.crop_norm));
                return Some(cursor_for_handle(h));
            }
            if crop_screen.contains(p) {
                self.active_handle = None;
                self.drag_start = Some((p, self.crop_norm));
                return Some(CursorIcon::Grabbing);
            }
        }

        if let (Some(p), Some((start_pos, start_norm))) = (pointer, self.drag_start) {
            let dx = (p.x - start_pos.x) / img_w;
            let dy = (p.y - start_pos.y) / img_h;
            if let Some(handle) = self.active_handle {
                self.crop_norm = apply_crop_handle_drag(start_norm, handle, dx, dy, self.aspect, img_w, img_h);
                return Some(cursor_for_handle(handle));
            }
            let span_x = (start_norm[2] - start_norm[0]).clamp(CROP_MIN_SPAN, 1.0);
            let span_y = (start_norm[3] - start_norm[1]).clamp(CROP_MIN_SPAN, 1.0);
            let nl = (start_norm[0] + dx).clamp(0.0, (1.0 - span_x).max(0.0));
            let nt = (start_norm[1] + dy).clamp(0.0, (1.0 - span_y).max(0.0));
            self.crop_norm = [nl, nt, (nl + span_x).min(1.0), (nt + span_y).min(1.0)];
            return Some(CursorIcon::Grabbing);
        }
        None
    }

    /// Paint the visual crop mask (`from_black_alpha(135)`), crisp white crop frame, rule-of-thirds
    /// guides, and thick white L-bracket corner handles + edge bars.
    pub fn paint_overlay(&self, painter: &egui::Painter, image_screen_rect: Rect, accent: Color32) {
        if !image_screen_rect.is_finite() || !image_screen_rect.is_positive() {
            return;
        }
        let keep = self.crop_rect_in(image_screen_rect);
        let mask = Color32::from_black_alpha(135);

        // Dark outer mask in 4 non-overlapping bands around the kept region.
        let bands = [
            Rect::from_min_max(image_screen_rect.left_top(), pos2(image_screen_rect.right(), keep.top())),
            Rect::from_min_max(pos2(image_screen_rect.left(), keep.bottom()), image_screen_rect.right_bottom()),
            Rect::from_min_max(pos2(image_screen_rect.left(), keep.top()), pos2(keep.left(), keep.bottom())),
            Rect::from_min_max(pos2(keep.right(), keep.top()), pos2(image_screen_rect.right(), keep.bottom())),
        ];
        for band in bands {
            if band.width() > 0.0 && band.height() > 0.0 {
                painter.rect_filled(band, CornerRadius::ZERO, mask);
            }
        }

        // Rule-of-thirds interior guides.
        let grid_stroke = Stroke::new(1.0, Color32::from_white_alpha(115));
        for frac in [1.0 / 3.0, 2.0 / 3.0] {
            let x = keep.left() + keep.width() * frac;
            let y = keep.top() + keep.height() * frac;
            painter.line_segment([pos2(x, keep.top()), pos2(x, keep.bottom())], grid_stroke);
            painter.line_segment([pos2(keep.left(), y), pos2(keep.right(), y)], grid_stroke);
        }

        // Crisp white crop border with dark contrast shadow.
        painter.rect_stroke(keep, CornerRadius::ZERO, Stroke::new(2.5, Color32::from_black_alpha(90)), StrokeKind::Middle);
        painter.rect_stroke(keep, CornerRadius::ZERO, Stroke::new(1.5, Color32::WHITE), StrokeKind::Middle);

        // Thick L-bracket corner handles.
        let arm = 16.0_f32.min(keep.width() * 0.35).min(keep.height() * 0.35).max(5.0);
        let corners = [
            (ImageHandle::TopLeft, keep.left_top(), 1.0_f32, 1.0_f32),
            (ImageHandle::TopRight, keep.right_top(), -1.0_f32, 1.0_f32),
            (ImageHandle::BottomRight, keep.right_bottom(), -1.0_f32, -1.0_f32),
            (ImageHandle::BottomLeft, keep.left_bottom(), 1.0_f32, -1.0_f32),
        ];
        for (handle, corner, sx, sy) in corners {
            let color = if self.active_handle == Some(handle) { accent } else { Color32::WHITE };
            let pts = [pos2(corner.x + sx * arm, corner.y), corner, pos2(corner.x, corner.y + sy * arm)];
            painter.add(Shape::line(pts.to_vec(), Stroke::new(5.0, Color32::from_black_alpha(110))));
            painter.add(Shape::line(pts.to_vec(), Stroke::new(3.0, color)));
        }

        // Thick midpoint edge bars.
        let bar_h = 18.0_f32.min(keep.width() * 0.35).max(6.0);
        let bar_v = 18.0_f32.min(keep.height() * 0.35).max(6.0);
        let edges = [
            (ImageHandle::Top, pos2(keep.center().x - bar_h * 0.5, keep.top()), pos2(keep.center().x + bar_h * 0.5, keep.top())),
            (ImageHandle::Bottom, pos2(keep.center().x - bar_h * 0.5, keep.bottom()), pos2(keep.center().x + bar_h * 0.5, keep.bottom())),
            (ImageHandle::Left, pos2(keep.left(), keep.center().y - bar_v * 0.5), pos2(keep.left(), keep.center().y + bar_v * 0.5)),
            (ImageHandle::Right, pos2(keep.right(), keep.center().y - bar_v * 0.5), pos2(keep.right(), keep.center().y + bar_v * 0.5)),
        ];
        for (handle, a, b) in edges {
            let color = if self.active_handle == Some(handle) { accent } else { Color32::WHITE };
            painter.line_segment([a, b], Stroke::new(5.0, Color32::from_black_alpha(110)));
            painter.line_segment([a, b], Stroke::new(3.0, color));
        }
    }
}

/// Apply one normalized crop-handle drag step with `CROP_MIN_SPAN` clamping and aspect enforcement.
fn apply_crop_handle_drag(start: [f32; 4], handle: ImageHandle, dx: f32, dy: f32, aspect: CropAspectPreset, img_w: f32, img_h: f32) -> [f32; 4] {
    let [mut l, mut t, mut r, mut b] = start;
    let dx = if dx.is_finite() { dx } else { 0.0 };
    let dy = if dy.is_finite() { dy } else { 0.0 };

    if let Some(target_ratio) = aspect.ratio(img_w.max(1.0), img_h.max(1.0)) {
        let norm_ratio = target_ratio * (img_h.max(1.0) / img_w.max(1.0));
        return apply_locked_crop_drag(start, handle, dx, dy, norm_ratio);
    }

    match handle {
        ImageHandle::Left => l = (l + dx).clamp(0.0, r - CROP_MIN_SPAN),
        ImageHandle::Right => r = (r + dx).clamp(l + CROP_MIN_SPAN, 1.0),
        ImageHandle::Top => t = (t + dy).clamp(0.0, b - CROP_MIN_SPAN),
        ImageHandle::Bottom => b = (b + dy).clamp(t + CROP_MIN_SPAN, 1.0),
        ImageHandle::TopLeft => {
            l = (l + dx).clamp(0.0, r - CROP_MIN_SPAN);
            t = (t + dy).clamp(0.0, b - CROP_MIN_SPAN);
        }
        ImageHandle::TopRight => {
            r = (r + dx).clamp(l + CROP_MIN_SPAN, 1.0);
            t = (t + dy).clamp(0.0, b - CROP_MIN_SPAN);
        }
        ImageHandle::BottomRight => {
            r = (r + dx).clamp(l + CROP_MIN_SPAN, 1.0);
            b = (b + dy).clamp(t + CROP_MIN_SPAN, 1.0);
        }
        ImageHandle::BottomLeft => {
            l = (l + dx).clamp(0.0, r - CROP_MIN_SPAN);
            b = (b + dy).clamp(t + CROP_MIN_SPAN, 1.0);
        }
        ImageHandle::Rotate => {}
    }
    [l, t, r, b]
}

fn apply_locked_crop_drag(start: [f32; 4], handle: ImageHandle, dx: f32, dy: f32, norm_ratio: f32) -> [f32; 4] {
    let [l0, t0, r0, b0] = start;
    let w0 = (r0 - l0).max(CROP_MIN_SPAN);
    let h0 = (b0 - t0).max(CROP_MIN_SPAN);
    let min_w = CROP_MIN_SPAN.max(CROP_MIN_SPAN * norm_ratio);

    match handle {
        ImageHandle::TopLeft | ImageHandle::TopRight | ImageHandle::BottomRight | ImageHandle::BottomLeft => {
            let left = matches!(handle, ImageHandle::TopLeft | ImageHandle::BottomLeft);
            let top = matches!(handle, ImageHandle::TopLeft | ImageHandle::TopRight);
            let ax = if left { r0 } else { l0 };
            let ay = if top { b0 } else { t0 };
            let max_w_avail = if left { ax } else { 1.0 - ax };
            let max_h_avail = if top { ay } else { 1.0 - ay };
            let max_w = max_w_avail.min(max_h_avail * norm_ratio).max(min_w);

            let raw_w = if left { w0 - dx } else { w0 + dx };
            let raw_h = if top { h0 - dy } else { h0 + dy };
            let cand_w = if (raw_w - w0).abs() >= (raw_h * norm_ratio - w0).abs() { raw_w } else { raw_h * norm_ratio };
            let w = cand_w.clamp(min_w.min(max_w), max_w);
            let h = (w / norm_ratio).clamp(CROP_MIN_SPAN, max_h_avail.max(CROP_MIN_SPAN));
            let (l, r) = if left { ((ax - w).max(0.0), ax) } else { (ax, (ax + w).min(1.0)) };
            let (t, b) = if top { ((ay - h).max(0.0), ay) } else { (ay, (ay + h).min(1.0)) };
            [l, t, r, b]
        }
        ImageHandle::Left | ImageHandle::Right => {
            let left = handle == ImageHandle::Left;
            let ax = if left { r0 } else { l0 };
            let cy = (t0 + b0) * 0.5;
            let max_w_avail = if left { ax } else { 1.0 - ax };
            let max_h_avail = 2.0 * cy.min(1.0 - cy);
            let max_w = max_w_avail.min(max_h_avail * norm_ratio).max(min_w);
            let raw_w = if left { w0 - dx } else { w0 + dx };
            let w = raw_w.clamp(min_w.min(max_w), max_w);
            let h = (w / norm_ratio).clamp(CROP_MIN_SPAN, 1.0);
            let (l, r) = if left { ((ax - w).max(0.0), ax) } else { (ax, (ax + w).min(1.0)) };
            let nt = (cy - h * 0.5).clamp(0.0, (1.0 - h).max(0.0));
            [l, nt, r, (nt + h).min(1.0)]
        }
        ImageHandle::Top | ImageHandle::Bottom => {
            let top = handle == ImageHandle::Top;
            let ay = if top { b0 } else { t0 };
            let cx = (l0 + r0) * 0.5;
            let max_h_avail = if top { ay } else { 1.0 - ay };
            let max_w_avail = 2.0 * cx.min(1.0 - cx);
            let min_h = CROP_MIN_SPAN.max(CROP_MIN_SPAN / norm_ratio);
            let max_h = max_h_avail.min(max_w_avail / norm_ratio).max(min_h);
            let raw_h = if top { h0 - dy } else { h0 + dy };
            let h = raw_h.clamp(min_h.min(max_h), max_h);
            let w = (h * norm_ratio).clamp(CROP_MIN_SPAN, 1.0);
            let (t, b) = if top { ((ay - h).max(0.0), ay) } else { (ay, (ay + h).min(1.0)) };
            let nl = (cx - w * 0.5).clamp(0.0, (1.0 - w).max(0.0));
            [nl, t, (nl + w).min(1.0), b]
        }
        ImageHandle::Rotate => start,
    }
}

/// Actions emitted by [`show_crop_controls_bar`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CropBarAction {
    /// Non-destructive PDF clip crop (hidden pixels stay in the file).
    ApplyClip,
    /// Destructive pixel crop (discards cropped-out pixels to shrink file size).
    ApplyDiscardPixels,
    /// Reset crop margins back to full image.
    Reset,
    /// Leave crop mode without applying changes.
    Cancel,
}

fn preset_chip(ui: &mut egui::Ui, label: &str, selected: bool, t: &Tokens) -> egui::Response {
    let font = if selected { theme::semibold(11.5) } else { theme::medium(11.5) };
    let w = widgets::text_width(ui, label, &font);
    let (rect, resp) = ui.allocate_exact_size(vec2(w + 14.0, 24.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, label));
    let press = theme::Press::track(ui, &resp);
    let fill = press.wash_color(t, selected);
    if fill.a() > 0 {
        ui.painter().rect_filled(rect, CornerRadius::same(12), fill);
    }
    if selected {
        ui.painter().rect_stroke(rect.shrink(0.5), CornerRadius::same(12), Stroke::new(1.0, t.accent.gamma_multiply(0.45)), StrokeKind::Inside);
    }
    ui.painter().text(rect.translate(press.offset()).center(), Align2::CENTER_CENTER, label, font, if selected { t.accent_text } else { t.text });
    theme::hand(resp)
}

fn compact_action_pill(ui: &mut egui::Ui, icon: &str, label: &str, primary: bool, t: &Tokens) -> egui::Response {
    let font = theme::semibold(11.5);
    let w = widgets::text_width(ui, label, &font);
    let (rect, resp) = ui.allocate_exact_size(vec2(w + 28.0, 24.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label));
    let press = theme::Press::track(ui, &resp);
    let (fill, stroke, fg) = if primary {
        (press.fill(t.accent, t.accent_text, t.accent.lerp_to_gamma(Color32::BLACK, 0.2)), Stroke::NONE, Color32::WHITE)
    } else {
        (press.fill(t.card, t.hover, t.pressed), Stroke::new(1.0, t.border), t.text)
    };
    ui.painter().rect(rect, CornerRadius::same(12), fill, stroke, StrokeKind::Inside);
    let body = rect.translate(press.offset());
    icons::paint(ui, Rect::from_min_size(pos2(body.left() + 7.0, body.center().y - 6.0), vec2(12.0, 12.0)), icon, 12.0, fg);
    ui.painter().text(pos2(body.left() + 22.0, body.center().y), Align2::LEFT_CENTER, label, font, fg);
    theme::hand(resp)
}

/// Floating crop controls bar anchored below `crop_screen_rect` (auto-flipping above near the bottom
/// edge) with aspect-ratio preset pills and Apply / Discard Pixels / Reset / Cancel actions.
pub fn show_crop_controls_bar(
    ctx: &egui::Context,
    id: Id,
    crop_screen_rect: Rect,
    canvas_rect: Rect,
    state: &mut InteractiveCropState,
    t: &Tokens,
) -> Option<CropBarAction> {
    let size_key = id.with("measured-size");
    let bar_size = ctx.data(|d| d.get_temp::<Vec2>(size_key)).unwrap_or(DEFAULT_CROP_BAR_SIZE);
    let placement = compute_toolbar_placement(crop_screen_rect, bar_size, canvas_rect, false);

    let mut action: Option<CropBarAction> = None;
    let frame = egui::Frame::new()
        .fill(t.card)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(CornerRadius::same(18))
        .inner_margin(Margin::symmetric(8, 4))
        .shadow(Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(52) });

    let area_resp = egui::Area::new(id).order(Order::Foreground).fixed_pos(placement.pos).constrain_to(canvas_rect).show(ctx, |ui| {
        frame.show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
            ui.horizontal(|ui| {
                for preset in CropAspectPreset::ALL {
                    if preset_chip(ui, preset.label(), state.aspect == preset, t).clicked() {
                        state.set_aspect(preset);
                    }
                }

                vertical_rule(ui, t);

                if ui.add_enabled_ui(state.is_cropped(), |ui| icons::button(ui, "rotate-ccw", 24.0, false, "Reset crop")).inner.clicked() {
                    action = Some(CropBarAction::Reset);
                }
                if icons::button(ui, "x", 24.0, false, "Cancel crop").clicked() {
                    action = Some(CropBarAction::Cancel);
                }
                if compact_action_pill(ui, "scissors", "Discard", false, t).on_hover_text("Crop and discard hidden pixels").clicked() {
                    action = Some(CropBarAction::ApplyDiscardPixels);
                }
                if compact_action_pill(ui, "check", "Apply", true, t).on_hover_text("Apply clip crop").clicked() {
                    action = Some(CropBarAction::ApplyClip);
                }
            });
        });
    });

    let measured = area_resp.response.rect.size();
    if measured.x > 10.0 && measured.y > 10.0 {
        ctx.data_mut(|d| d.insert_temp(size_key, measured));
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    #[test]
    fn all_toolbar_and_crop_icons_exist() {
        for name in [
            "crop",
            "sliders-horizontal",
            "eraser",
            "rotate-ccw",
            "rotate-cw",
            "flip-horizontal-2",
            "flip-vertical-2",
            "chevron-up",
            "chevron-down",
            "copy-plus",
            "copy",
            "replace",
            "save",
            "trash-2",
            "x",
            "scissors",
            "check",
        ] {
            assert!(crate::icons::exists(name), "missing icon {name:?}");
        }
    }

    #[test]
    fn hit_testing_covers_all_eight_handles_and_rotation_knob() {
        let rect = Rect::from_min_max(pos2(100.0, 200.0), pos2(300.0, 360.0));
        for handle in ImageHandle::ALL {
            let p = handle.position(rect);
            assert_eq!(hit_test_handle(rect, p), Some(handle), "exact hit for {handle:?}");
            // Within generous 9 px hit radius.
            assert_eq!(hit_test_handle(rect, p + vec2(6.0, -5.0)), Some(handle), "nearby hit for {handle:?}");
        }
        // Centre of a large rect hits nothing.
        assert_eq!(hit_test_handle(rect, rect.center()), None);
        // Far outside hits nothing.
        assert_eq!(hit_test_handle(rect, pos2(10.0, 10.0)), None);
        // Cursor mappings cover every handle.
        assert_eq!(cursor_for_handle(ImageHandle::TopLeft), CursorIcon::ResizeNwSe);
        assert_eq!(cursor_for_handle(ImageHandle::TopRight), CursorIcon::ResizeNeSw);
        assert_eq!(cursor_for_handle(ImageHandle::Top), CursorIcon::ResizeVertical);
        assert_eq!(cursor_for_handle(ImageHandle::Left), CursorIcon::ResizeHorizontal);
        assert_eq!(cursor_for_handle(ImageHandle::Rotate), CursorIcon::Grab);
    }

    #[test]
    fn resize_preserves_aspect_on_corners_unlocks_with_free_aspect_and_clamps_edges() {
        let orig = Rect::from_min_max(pos2(100.0, 100.0), pos2(300.0, 200.0)); // 200 x 100 (2:1)

        // Corner drag with aspect lock preserves exact 2:1 ratio and anchors opposite corner.
        let r_locked = compute_resized_rect(orig, ImageHandle::BottomRight, orig.right_bottom(), orig.right_bottom() + vec2(100.0, 10.0), false);
        assert_eq!(r_locked.left_top(), orig.left_top());
        assert!((r_locked.width() - 300.0).abs() < 1e-3);
        assert!((r_locked.height() - 150.0).abs() < 1e-3);

        // Corner drag with free_aspect unlocks independent axes.
        let r_free = compute_resized_rect(orig, ImageHandle::BottomRight, orig.right_bottom(), orig.right_bottom() + vec2(100.0, 10.0), true);
        assert!((r_free.width() - 300.0).abs() < 1e-3);
        assert!((r_free.height() - 110.0).abs() < 1e-3);

        // Extreme inward drag clamps to >= MIN_RESIZE_DIM while preserving aspect.
        let r_tiny = compute_resized_rect(orig, ImageHandle::TopLeft, orig.left_top(), orig.left_top() + vec2(500.0, 500.0), false);
        assert!(r_tiny.width() >= MIN_RESIZE_DIM - 1e-3);
        assert!(r_tiny.height() >= MIN_RESIZE_DIM - 1e-3);
        assert!(((r_tiny.width() / r_tiny.height()) - 2.0).abs() < 1e-3);

        // Edge handles move one axis only and clamp at MIN_RESIZE_DIM.
        let r_right = compute_resized_rect(orig, ImageHandle::Right, pos2(300.0, 150.0), pos2(50.0, 150.0), false);
        assert!((r_right.width() - MIN_RESIZE_DIM).abs() < 1e-3);
        assert!((r_right.height() - 100.0).abs() < 1e-3);
        assert_eq!(r_right.left(), orig.left());

        let r_top = compute_resized_rect(orig, ImageHandle::Top, pos2(200.0, 100.0), pos2(200.0, 140.0), false);
        assert!((r_top.width() - 200.0).abs() < 1e-3);
        assert!((r_top.height() - 60.0).abs() < 1e-3);
        assert_eq!(r_top.bottom(), orig.bottom());
    }

    #[test]
    fn rotation_angle_and_15_degree_snapping() {
        let center = pos2(200.0, 200.0);
        let top = pos2(200.0, 100.0);
        let right = pos2(300.0, 200.0);
        let left = pos2(100.0, 200.0);

        assert!((compute_rotation_degrees(center, top, right, false) - 90.0).abs() < 1e-3);
        assert!((compute_rotation_degrees(center, top, left, false) + 90.0).abs() < 1e-3);

        // ~14 degrees clockwise snaps to 15° when Shift is held.
        let rad_14 = 14.0_f32.to_radians();
        let near_15 = pos2(center.x + 100.0 * rad_14.sin(), center.y - 100.0 * rad_14.cos());
        assert!((compute_rotation_degrees(center, top, near_15, false) - 14.0).abs() < 0.05);
        assert_eq!(compute_rotation_degrees(center, top, near_15, true), 15.0);

        // ~6 degrees snaps back to 0°.
        let rad_6 = 6.0_f32.to_radians();
        let near_0 = pos2(center.x + 100.0 * rad_6.sin(), center.y - 100.0 * rad_6.cos());
        assert_eq!(compute_rotation_degrees(center, top, near_0, true), 0.0);
    }

    #[test]
    fn live_texture_preview_and_selection_painter_emit_shapes() {
        let ctx = egui::Context::default();
        ctx.set_fonts(theme::font_definitions());
        let tex = ctx.load_texture("preview-test", egui::ColorImage::filled([4, 4], Color32::RED), egui::TextureOptions::LINEAR);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let rect = Rect::from_min_max(pos2(80.0, 80.0), pos2(240.0, 180.0));
            paint_live_texture_preview(ui.painter(), tex.id(), rect, 0.25, 0.85);
            paint_image_selection(ui.painter(), rect, Color32::from_rgb(0x14, 0x73, 0xE6), Some(ImageHandle::Rotate), Some("15°"));
        });
        assert!(output.shapes.iter().any(|s| matches!(s.shape, Shape::Mesh(_))), "expected textured preview mesh");
        assert!(output.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.job.text == "15°")), "expected live angle badge");
        output.drop_without_applying_deltas();
    }

    #[test]
    fn toolbar_placement_flips_and_clamps_within_canvas() {
        let canvas = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0));
        let bar = vec2(400.0, 36.0);

        let mid = Rect::from_min_max(pos2(250.0, 220.0), pos2(550.0, 420.0));
        let p_mid = compute_toolbar_placement(mid, bar, canvas, true);
        assert!(p_mid.placed_above);
        assert!((p_mid.pos.y - (220.0 - BAR_GAP - 36.0)).abs() < 1e-3);

        let near_top = Rect::from_min_max(pos2(250.0, 20.0), pos2(550.0, 120.0));
        let p_top = compute_toolbar_placement(near_top, bar, canvas, true);
        assert!(!p_top.placed_above);
        assert!((p_top.pos.y - (120.0 + BAR_GAP)).abs() < 1e-3);

        let far_right = Rect::from_min_max(pos2(720.0, 250.0), pos2(790.0, 350.0));
        let p_right = compute_toolbar_placement(far_right, bar, canvas, true);
        assert!((p_right.pos.x + bar.x - (800.0 - BAR_MARGIN)).abs() < 1e-3);
    }

    #[test]
    fn interactive_crop_handles_aspect_presets_clamping_and_panning() {
        let img = Rect::from_min_max(pos2(100.0, 100.0), pos2(500.0, 300.0)); // 400 x 200
        let mut crop = InteractiveCropState::new(0, 42, img);
        assert!(!crop.is_cropped());

        // Drag left edge inward by 80 px (= 0.2 normalized).
        let left_mid = pos2(100.0, 200.0);
        assert_eq!(crop.handle_pointer(img, Some(left_mid), true, true), Some(CursorIcon::ResizeHorizontal));
        crop.handle_pointer(img, Some(pos2(180.0, 200.0)), false, true);
        crop.handle_pointer(img, Some(pos2(180.0, 200.0)), false, false);
        assert!((crop.crop_norm[0] - 0.2).abs() < 1e-3);
        assert!(crop.is_cropped());

        // Switch to 1:1 square preset -> visual width == visual height.
        crop.set_aspect(CropAspectPreset::Square1x1);
        let r_sq = crop.crop_rect_in(img);
        assert!((r_sq.width() - r_sq.height()).abs() < 0.5, "expected square crop, got {r_sq:?}");

        // Pan interior crop box to the right by 40 px while preserving crop dimensions.
        let before_span_x = crop.crop_norm[2] - crop.crop_norm[0];
        let before_span_y = crop.crop_norm[3] - crop.crop_norm[1];
        let c = r_sq.center();
        assert_eq!(crop.handle_pointer(img, Some(c), true, true), Some(CursorIcon::Grabbing));
        crop.handle_pointer(img, Some(c + vec2(40.0, 0.0)), false, true);
        crop.handle_pointer(img, Some(c + vec2(40.0, 0.0)), false, false);
        assert!(((crop.crop_norm[2] - crop.crop_norm[0]) - before_span_x).abs() < 1e-4);
        assert!(((crop.crop_norm[3] - crop.crop_norm[1]) - before_span_y).abs() < 1e-4);

        // Dragging bottom-right while locked to 1:1 keeps square aspect and >= CROP_MIN_SPAN.
        let r_after_pan = crop.crop_rect_in(img);
        let br = r_after_pan.right_bottom();
        crop.handle_pointer(img, Some(br), true, true);
        crop.handle_pointer(img, Some(pos2(r_after_pan.left(), r_after_pan.top())), false, true);
        crop.handle_pointer(img, Some(pos2(r_after_pan.left(), r_after_pan.top())), false, false);
        assert!(crop.crop_norm[2] - crop.crop_norm[0] >= CROP_MIN_SPAN - 1e-4);
        assert!(crop.crop_norm[3] - crop.crop_norm[1] >= CROP_MIN_SPAN - 1e-4);

        // Reset restores full [0, 0, 1, 1].
        crop.reset();
        assert_eq!(crop.crop_norm, [0.0, 0.0, 1.0, 1.0]);
        assert!(!crop.is_cropped());
    }

    #[test]
    fn floating_toolbar_and_crop_bar_emit_expected_actions() {
        struct State {
            ready: bool,
            crop: InteractiveCropState,
            toolbar_actions: Vec<ImageToolbarAction>,
            crop_actions: Vec<CropBarAction>,
        }
        let img = Rect::from_min_max(pos2(160.0, 140.0), pos2(540.0, 340.0));
        let initial = State { ready: false, crop: InteractiveCropState::new(0, 7, img), toolbar_actions: Vec::new(), crop_actions: Vec::new() };
        let mut h = Harness::builder().with_size(vec2(760.0, 520.0)).build_ui_state(
            |ui, st: &mut State| {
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
                st.crop.paint_overlay(ui.painter(), img, t.accent);
                if let Some(a) = show_floating_toolbar(&ctx, Id::new("test-img-bar"), img, canvas, true, false, &t) {
                    st.toolbar_actions.push(a);
                }
                if let Some(a) = show_crop_controls_bar(&ctx, Id::new("test-crop-bar"), st.crop.crop_rect_in(img), canvas, &mut st.crop, &t) {
                    st.crop_actions.push(a);
                }
            },
            initial,
        );
        h.run_steps(3);

        h.get_by_label("Crop image").click();
        h.run_steps(1);
        assert_eq!(h.state().toolbar_actions.last(), Some(&ImageToolbarAction::ToggleCrop));

        h.get_by_label("Remove white background").click();
        h.run_steps(1);
        assert_eq!(h.state().toolbar_actions.last(), Some(&ImageToolbarAction::QuickRemoveBg));

        h.get_by_label("Rotate clockwise").click();
        h.run_steps(1);
        assert_eq!(h.state().toolbar_actions.last(), Some(&ImageToolbarAction::RotateCw));

        h.get_by_label("1:1").click();
        h.run_steps(1);
        assert_eq!(h.state().crop.aspect, CropAspectPreset::Square1x1);

        h.get_by_label("Apply").click();
        h.run_steps(1);
        assert_eq!(h.state().crop_actions.last(), Some(&CropBarAction::ApplyClip));

        h.get_by_label("Discard").click();
        h.run_steps(1);
        assert_eq!(h.state().crop_actions.last(), Some(&CropBarAction::ApplyDiscardPixels));
    }
}
