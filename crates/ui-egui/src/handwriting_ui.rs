//! Handwriting Studio UI:
//! 1. **Extract Handwriting** modal (`Dialog::ExtractHandwriting`, `ocr.handwriting`):
//!    offline hybrid PP-OCRv6 + TrOCR-small-handwritten extraction with ruled-line suppression,
//!    chromatic ink enhancement, searchable text layer, and 1-click export to Markdown, TXT,
//!    Transparent Foreground Ink PNG, or Smooth Cubic Bézier Vector Ink PDF.
//! 2. **Edit Handwriting & Direct Ink Studio** canvas tool (`QuickTool::HandwritingEdit`,
//!    `edit.handwriting` / `edit.handwriting_ink`): box/lasso selection, live writer style swatch,
//!    in-place style-matched handwriting editing (Match Writer / 7 OFL presets / Convert to Typed),
//!    direct ink manipulation (Recolor, Lift & Move/Scale/Rotate, Weight & Clean, Rule-Preserving
//!    Erase, Vectorize), and natural tapered Freehand Pen writing.

use std::sync::{Arc, Mutex};

use egui::{Align, Align2, Color32, CornerRadius, Layout, Pos2, Rect, Shape, Stroke, vec2};
use pdfcraft_engine::handwriting::{
    ExtractedHandwritingPage, HandwritingEditMode, HandwritingExtractSettings, HandwritingStyle, encode_ink_layer_png, export_vector_ink_pdf,
};
use pdfcraft_engine::{DocId, Edit, FreehandStroke, InkOp, InkSelection};
use pdfcraft_render::DocInfo;

use crate::canvas::{DocView, PageXform, ViewAction};
use crate::ocr_ui::OcrPages;
use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, icons, widgets};

const HW_ACCENT: Color32 = Color32::from_rgb(0x7C, 0x3A, 0xED);

/// Handwriting font preset names offered in the studio UI (matching `pdfcraft_fonts::HANDWRITING_FAMILIES`).
pub const HANDWRITING_PRESETS: &[&str] =
    &["Caveat", "Kalam", "Patrick Hand", "Architects Daughter", "Indie Flower", "Shadows Into Light Two", "Dancing Script"];

/// Dialog settings for Extract Handwriting.
#[derive(Clone, Debug, PartialEq)]
pub struct HandwritingExtractDraft {
    pub pages: OcrPages,
    pub from: usize,
    pub to: usize,
    pub dpi: u32,
    pub suppress_rules: bool,
    pub enhance_chromatic_ink: bool,
    pub use_trocr_fusion: bool,
    pub apply_searchable_layer: bool,
    pub extract_ink_and_vector: bool,
    pub preview_markdown: bool,
}

impl Default for HandwritingExtractDraft {
    fn default() -> Self {
        Self {
            pages: OcrPages::All,
            from: 1,
            to: 1,
            dpi: 240,
            suppress_rules: true,
            enhance_chromatic_ink: true,
            use_trocr_fusion: true,
            apply_searchable_layer: true,
            extract_ink_and_vector: false,
            preview_markdown: true,
        }
    }
}

impl HandwritingExtractDraft {
    pub fn settings(&self) -> HandwritingExtractSettings {
        let mut s = HandwritingExtractSettings { dpi: self.dpi as f32, apply_searchable_layer: self.apply_searchable_layer, ..Default::default() };
        s.options.suppress_rules = self.suppress_rules;
        s.options.enhance_chromatic_ink = self.enhance_chromatic_ink;
        s.options.use_trocr_fusion = self.use_trocr_fusion;
        s.options.extract_ink_layer = self.extract_ink_and_vector;
        s.options.vectorize_ink = self.extract_ink_and_vector;
        s
    }
}

/// Worker-thread progress for Extract Handwriting.
#[derive(Default)]
pub struct HandwritingProgress {
    pub done: usize,
    pub total: usize,
    pub result: Option<Result<Vec<ExtractedHandwritingPage>, String>>,
    pub cancel: bool,
}

/// Active background handwriting extraction run.
pub struct HandwritingRun {
    pub doc: DocId,
    pub apply_layer: bool,
    pub progress: Arc<Mutex<HandwritingProgress>>,
}

/// Stored extraction results ready for preview and export.
#[derive(Clone)]
pub struct HandwritingExtractResult {
    pub doc: DocId,
    pub pages: Vec<ExtractedHandwritingPage>,
    pub plain_text: String,
    pub markdown: String,
    pub total_lines: usize,
    pub handwritten_lines: usize,
    pub printed_lines: usize,
    pub rules_suppressed: usize,
    pub trocr_used: bool,
    pub mean_confidence: f32,
}

/// Active studio sub-tab in the floating canvas bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StudioTab {
    Replace,
    InkStudio,
    FreehandPen,
}

/// Selection interaction mode on the PDF canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasSelectMode {
    Box,
    Lasso,
    Pen,
}

/// Replace-mode choice in the floating Handwriting Studio bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaceModeChoice {
    MatchWriter,
    Preset,
    Typed,
}

/// Per-document interactive handwriting selection and drawing state.
#[derive(Clone, Debug)]
pub struct HandwritingCanvas {
    pub tab: StudioTab,
    pub select_mode: CanvasSelectMode,
    pub page: usize,
    /// Selected rectangle in PDF view coordinates `[x0, y0, x1, y1]` (points, y down).
    pub rect_view: Option<[f32; 4]>,
    /// Selected freeform lasso polygon in view coordinates.
    pub lasso_view: Vec<[f32; 2]>,
    /// Drag anchor for box drag.
    pub drag_origin: Option<[f32; 2]>,
    pub dragging: bool,
    /// Pending freehand pen strokes in view coordinates.
    pub pen_strokes: Vec<Vec<[f32; 2]>>,
    pub pen_width_pt: f64,
    pub pen_color: Option<[u8; 3]>,
    pub pen_bake_into_scan: bool,
    /// Analyzed writer style for the current selection.
    pub style: Option<HandwritingStyle>,
    /// Needs fresh style analysis from the session.
    pub needs_analyze: bool,
    /// Replace-text form fields.
    pub replacement_text: String,
    pub replace_mode: ReplaceModeChoice,
    pub preset_face: String,
    /// Ink transform controls.
    pub move_dx: f64,
    pub move_dy: f64,
    pub scale_pct: f64,
    pub rotate_deg: f64,
    pub duplicate: bool,
}

impl Default for HandwritingCanvas {
    fn default() -> Self {
        Self {
            tab: StudioTab::Replace,
            select_mode: CanvasSelectMode::Box,
            page: 0,
            rect_view: None,
            lasso_view: Vec::new(),
            drag_origin: None,
            dragging: false,
            pen_strokes: Vec::new(),
            pen_width_pt: 1.8,
            pen_color: None,
            pen_bake_into_scan: true,
            style: None,
            needs_analyze: false,
            replacement_text: String::new(),
            replace_mode: ReplaceModeChoice::MatchWriter,
            preset_face: "Caveat".to_string(),
            move_dx: 0.0,
            move_dy: 0.0,
            scale_pct: 100.0,
            rotate_deg: 0.0,
            duplicate: false,
        }
    }
}

impl HandwritingCanvas {
    pub fn has_selection(&self) -> bool {
        self.rect_view.is_some() || self.lasso_view.len() >= 3
    }

    pub fn bounding_view_rect(&self) -> Option<[f32; 4]> {
        if let Some(r) = self.rect_view {
            return Some(r);
        }
        if self.lasso_view.len() >= 3 {
            let mut x0 = f32::INFINITY;
            let mut y0 = f32::INFINITY;
            let mut x1 = f32::NEG_INFINITY;
            let mut y1 = f32::NEG_INFINITY;
            for &[x, y] in &self.lasso_view {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
            if x1 > x0 + 1.0 && y1 > y0 + 1.0 {
                return Some([x0, y0, x1, y1]);
            }
        }
        None
    }

    pub fn clear_selection(&mut self) {
        self.rect_view = None;
        self.lasso_view.clear();
        self.drag_origin = None;
        self.dragging = false;
        self.style = None;
        self.needs_analyze = false;
    }

    pub fn to_user_selection(&self, info: &pdfcraft_render::PageInfo) -> Option<InkSelection> {
        if self.lasso_view.len() >= 3 && self.rect_view.is_none() {
            let pts = self
                .lasso_view
                .iter()
                .map(|&[x, y]| {
                    let [u, v] = info.view_to_user(x, y);
                    [f64::from(u), f64::from(v)]
                })
                .collect();
            return Some(InkSelection::Lasso(pts));
        }
        let r = self.bounding_view_rect()?;
        let a = info.view_to_user(r[0], r[1]);
        let b = info.view_to_user(r[2], r[3]);
        Some(InkSelection::Rect([f64::from(a[0].min(b[0])), f64::from(a[1].min(b[1])), f64::from(a[0].max(b[0])), f64::from(a[1].max(b[1]))]))
    }

    pub fn to_user_rect(&self, info: &pdfcraft_render::PageInfo) -> Option<[f64; 4]> {
        let r = self.bounding_view_rect()?;
        let a = info.view_to_user(r[0], r[1]);
        let b = info.view_to_user(r[2], r[3]);
        Some([f64::from(a[0].min(b[0])), f64::from(a[1].min(b[1])), f64::from(a[0].max(b[0])), f64::from(a[1].max(b[1]))])
    }
}

/// Canvas pointer handling for `QuickTool::HandwritingEdit`.
pub(crate) fn page_input(ui: &egui::Ui, resp: &egui::Response, xf: &PageXform, page: usize, view: &mut DocView, allowed: bool) {
    let pointer = ui.input(|i| i.pointer.hover_pos().or(i.pointer.interact_pos()));
    if !allowed {
        if pointer.is_some_and(|p| xf.rect.contains(p)) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
        }
        return;
    }
    if pointer.is_some_and(|p| xf.rect.contains(p)) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }

    let mode = view.handwriting.select_mode;
    let origin = ui.input(|i| i.pointer.press_origin());

    if resp.drag_started()
        && let Some(o) = origin.filter(|o| xf.rect.contains(*o))
    {
        let (vx, vy) = xf.screen_to_view(o);
        let vx = vx.clamp(0.0, xf.pw);
        let vy = vy.clamp(0.0, xf.ph);
        view.handwriting.page = page;
        view.handwriting.dragging = true;
        match mode {
            CanvasSelectMode::Box => {
                view.handwriting.lasso_view.clear();
                view.handwriting.drag_origin = Some([vx, vy]);
                view.handwriting.rect_view = Some([vx, vy, vx, vy]);
                view.handwriting.style = None;
            }
            CanvasSelectMode::Lasso => {
                view.handwriting.rect_view = None;
                view.handwriting.lasso_view.clear();
                view.handwriting.lasso_view.push([vx, vy]);
                view.handwriting.style = None;
            }
            CanvasSelectMode::Pen => {
                view.handwriting.pen_strokes.push(vec![[vx, vy]]);
            }
        }
    }

    if view.handwriting.dragging && view.handwriting.page == page {
        if let Some(p) = pointer {
            let (vx, vy) = xf.screen_to_view(p);
            let vx = vx.clamp(0.0, xf.pw);
            let vy = vy.clamp(0.0, xf.ph);
            match mode {
                CanvasSelectMode::Box => {
                    if let Some([ox, oy]) = view.handwriting.drag_origin {
                        view.handwriting.rect_view = Some([ox.min(vx), oy.min(vy), ox.max(vx), oy.max(vy)]);
                    }
                }
                CanvasSelectMode::Lasso => {
                    let push = view.handwriting.lasso_view.last().is_none_or(|&[lx, ly]| (lx - vx).hypot(ly - vy) >= 2.5);
                    if push {
                        view.handwriting.lasso_view.push([vx, vy]);
                    }
                }
                CanvasSelectMode::Pen => {
                    if let Some(stroke) = view.handwriting.pen_strokes.last_mut() {
                        let push = stroke.last().is_none_or(|&[lx, ly]| (lx - vx).hypot(ly - vy) >= 1.5);
                        if push {
                            stroke.push([vx, vy]);
                        }
                    }
                }
            }
        }
        if resp.drag_stopped() {
            view.handwriting.dragging = false;
            view.handwriting.drag_origin = None;
            match mode {
                CanvasSelectMode::Box => {
                    if let Some(r) = view.handwriting.rect_view {
                        if (r[2] - r[0]) < 4.0 || (r[3] - r[1]) < 4.0 {
                            view.handwriting.rect_view = None;
                        } else {
                            view.handwriting.needs_analyze = true;
                        }
                    }
                }
                CanvasSelectMode::Lasso => {
                    if view.handwriting.lasso_view.len() < 3 {
                        view.handwriting.lasso_view.clear();
                    } else {
                        view.handwriting.needs_analyze = true;
                    }
                }
                CanvasSelectMode::Pen => {}
            }
        }
    }
}

fn view_to_screen(xf: &PageXform, p: [f32; 2]) -> Pos2 {
    xf.norm_to_screen(p[0] / xf.pw.max(1e-3), p[1] / xf.ph.max(1e-3))
}

/// Paint box selection, lasso polygon, and pending freehand strokes onto the page canvas.
pub(crate) fn paint(painter: &egui::Painter, xf: &PageXform, page: usize, view: &DocView) {
    let hw = &view.handwriting;
    if hw.page != page {
        return;
    }
    if let Some(r) = hw.rect_view {
        let a = view_to_screen(xf, [r[0], r[1]]);
        let b = view_to_screen(xf, [r[2], r[3]]);
        let sr = Rect::from_two_pos(a, b);
        painter.rect_filled(sr, CornerRadius::same(2), Color32::from_rgba_unmultiplied(0x7C, 0x3A, 0xED, 28));
        painter.rect_stroke(sr, CornerRadius::same(2), Stroke::new(1.8, HW_ACCENT), egui::StrokeKind::Outside);
    }
    if hw.lasso_view.len() >= 2 {
        let pts: Vec<Pos2> = hw.lasso_view.iter().map(|&p| view_to_screen(xf, p)).collect();
        if hw.dragging || pts.len() < 3 {
            painter.add(Shape::line(pts, Stroke::new(1.8, HW_ACCENT)));
        } else {
            painter.add(Shape::closed_line(pts, Stroke::new(1.8, HW_ACCENT)));
        }
    }
    if !hw.pen_strokes.is_empty() {
        let col = hw.pen_color.map_or(Color32::from_rgb(0x1B, 0x3D, 0x8F), |[r, g, b]| Color32::from_rgb(r, g, b));
        let width_px = (hw.pen_width_pt as f32 * (xf.rect.width() / xf.pw.max(1e-3))).clamp(1.2, 16.0);
        for stroke in &hw.pen_strokes {
            if stroke.len() >= 2 {
                let pts: Vec<Pos2> = stroke.iter().map(|&p| view_to_screen(xf, p)).collect();
                painter.add(Shape::line(pts, Stroke::new(width_px, col)));
            } else if let Some(&p) = stroke.first() {
                painter.circle_filled(view_to_screen(xf, p), width_px * 0.5, col);
            }
        }
    }
}

/// Floating Handwriting Studio action bar positioned top-right of the document viewport.
pub(crate) fn bar(ctx: &egui::Context, view: &mut DocView, info: &DocInfo, area: Rect, t: &Tokens, allowed: bool) {
    egui::Area::new(egui::Id::new("handwriting-studio-bar"))
        .order(egui::Order::Middle)
        .pivot(Align2::RIGHT_TOP)
        .fixed_pos(area.right_top() + vec2(-18.0, 12.0))
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(t.card)
                .stroke(Stroke::new(1.0, t.border))
                .corner_radius(CornerRadius::same(10))
                .shadow(egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(if t.dark() { 90 } else { 30 }) })
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_max_width(370.0);
                    ui.horizontal(|ui| {
                        ui.add(icons::image("pen-line", 16.0, HW_ACCENT));
                        ui.label(egui::RichText::new(tl!("Handwriting Studio")).font(theme::semibold(13.5)));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::pill_button(ui, tl!("Done"), false).clicked() {
                                view.pending_action = Some(ViewAction::CloseHandwriting);
                            }
                        });
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        for (tab, label, default_mode) in [
                            (StudioTab::Replace, tl!("Replace text"), CanvasSelectMode::Box),
                            (StudioTab::InkStudio, tl!("Ink tools"), CanvasSelectMode::Box),
                            (StudioTab::FreehandPen, tl!("Freehand pen"), CanvasSelectMode::Pen),
                        ] {
                            if ui.selectable_label(view.handwriting.tab == tab, label).clicked() {
                                view.handwriting.tab = tab;
                                if tab == StudioTab::FreehandPen {
                                    view.handwriting.select_mode = CanvasSelectMode::Pen;
                                } else if view.handwriting.select_mode == CanvasSelectMode::Pen {
                                    view.handwriting.select_mode = default_mode;
                                }
                            }
                        }
                    });
                    ui.separator();

                    let page = view.handwriting.page;
                    let page_info = info.pages.get(page);

                    match view.handwriting.tab {
                        StudioTab::Replace => {
                            view.handwriting.select_mode = CanvasSelectMode::Box;
                            if let Some(st) = &view.handwriting.style {
                                ui.horizontal_wrapped(|ui| {
                                    let sw = Color32::from_rgb(st.ink_rgb[0], st.ink_rgb[1], st.ink_rgb[2]);
                                    let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), egui::Sense::hover());
                                    ui.painter().rect_filled(rect, CornerRadius::same(3), sw);
                                    ui.painter().rect_stroke(rect, CornerRadius::same(3), Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "#{:02x}{:02x}{:02x} · {:.1}px · {:+.0}° · {} · {} rule(s)",
                                            st.ink_rgb[0],
                                            st.ink_rgb[1],
                                            st.ink_rgb[2],
                                            st.stroke_px,
                                            st.slant_deg,
                                            st.matched_face,
                                            st.rules_detected
                                        ))
                                        .small()
                                        .color(t.text_muted),
                                    );
                                });
                            } else {
                                ui.label(egui::RichText::new(tl!("Drag a box around handwritten text on the page.")).small().color(t.text_muted));
                            }
                            ui.add_space(4.0);
                            ui.add(
                                widgets::line(&mut view.handwriting.replacement_text)
                                    .hint_text(tl!("Replacement text (leave blank to erase)"))
                                    .desired_width(340.0),
                            );
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.selectable_value(&mut view.handwriting.replace_mode, ReplaceModeChoice::MatchWriter, tl!("Match writer"));
                                ui.selectable_value(&mut view.handwriting.replace_mode, ReplaceModeChoice::Preset, tl!("Handwriting font"));
                                ui.selectable_value(&mut view.handwriting.replace_mode, ReplaceModeChoice::Typed, tl!("Clean typed"));
                            });
                            if view.handwriting.replace_mode == ReplaceModeChoice::Preset {
                                egui::ComboBox::from_id_salt("hw-preset-face").selected_text(&view.handwriting.preset_face).width(220.0).show_ui(
                                    ui,
                                    |ui| {
                                        for &face in HANDWRITING_PRESETS {
                                            ui.selectable_value(&mut view.handwriting.preset_face, face.to_string(), face);
                                        }
                                    },
                                );
                            }
                            ui.add_space(6.0);
                            let ready = allowed && view.handwriting.has_selection() && page_info.is_some();
                            ui.horizontal(|ui| {
                                if ui.add_enabled_ui(ready, |ui| widgets::pill_button(ui, tl!("Apply edit"), true)).inner.clicked()
                                    && let Some(pi) = page_info
                                    && let Some(rect) = view.handwriting.to_user_rect(pi)
                                {
                                    let mode = match view.handwriting.replace_mode {
                                        ReplaceModeChoice::MatchWriter => HandwritingEditMode::MatchWriter,
                                        ReplaceModeChoice::Preset => HandwritingEditMode::StylePreset(view.handwriting.preset_face.clone()),
                                        ReplaceModeChoice::Typed => HandwritingEditMode::ConvertToTyped { family: None },
                                    };
                                    view.pending_edit =
                                        Some(Edit::EditHandwriting { page, rect, text: view.handwriting.replacement_text.clone(), mode });
                                }
                                if ui.add_enabled_ui(ready, |ui| widgets::pill_button(ui, tl!("Erase ink"), false)).inner.clicked()
                                    && let Some(pi) = page_info
                                    && let Some(sel) = view.handwriting.to_user_selection(pi)
                                {
                                    view.pending_edit = Some(Edit::HandwritingInkOp { page, op: InkOp::Erase { selection: sel } });
                                }
                            });
                        }
                        StudioTab::InkStudio => {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(tl!("Select:")).small().color(t.text_muted));
                                ui.selectable_value(&mut view.handwriting.select_mode, CanvasSelectMode::Box, tl!("Box"));
                                ui.selectable_value(&mut view.handwriting.select_mode, CanvasSelectMode::Lasso, tl!("Freeform lasso"));
                                if view.handwriting.has_selection() && ui.small_button(tl!("Clear")).clicked() {
                                    view.handwriting.clear_selection();
                                }
                            });
                            let ready = allowed && view.handwriting.has_selection() && page_info.is_some();
                            if !ready {
                                ui.label(egui::RichText::new(tl!("Drag a box or lasso around ink strokes.")).small().color(t.text_muted));
                            }
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(egui::RichText::new(tl!("Recolor:")).small().color(t.text_muted));
                                for (name, rgb) in [
                                    ("Black", [22u8, 24, 28]),
                                    ("Blue", [27, 61, 143]),
                                    ("Navy", [18, 35, 74]),
                                    ("Red", [168, 32, 32]),
                                    ("Green", [29, 107, 60]),
                                ] {
                                    let col = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                                    let btn = egui::Button::new(egui::RichText::new("●").color(col)).small();
                                    if ui.add_enabled(ready, btn).on_hover_text(name).clicked()
                                        && let Some(pi) = page_info
                                        && let Some(sel) = view.handwriting.to_user_selection(pi)
                                    {
                                        view.pending_edit =
                                            Some(Edit::HandwritingInkOp { page, op: InkOp::Recolor { selection: sel, target_rgb: rgb } });
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(tl!("Move (pt):")).small().color(t.text_muted));
                                ui.add(egui::DragValue::new(&mut view.handwriting.move_dx).speed(1.0).prefix("dx "));
                                ui.add(egui::DragValue::new(&mut view.handwriting.move_dy).speed(1.0).prefix("dy "));
                            });
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(tl!("Scale %:")).small().color(t.text_muted));
                                ui.add(egui::DragValue::new(&mut view.handwriting.scale_pct).range(30.0..=250.0).speed(1.0));
                                ui.label(egui::RichText::new(tl!("Rotate°:")).small().color(t.text_muted));
                                ui.add(egui::DragValue::new(&mut view.handwriting.rotate_deg).range(-180.0..=180.0).speed(1.0));
                                ui.add(widgets::checkbox(&mut view.handwriting.duplicate, tl!("Copy")));
                            });
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui.add_enabled(ready, egui::Button::new(tl!("Move / Transform")).small()).clicked()
                                    && let Some(pi) = page_info
                                    && let Some(sel) = view.handwriting.to_user_selection(pi)
                                {
                                    let o0 = pi.view_to_user(0.0, 0.0);
                                    let o1 = pi.view_to_user(view.handwriting.move_dx as f32, view.handwriting.move_dy as f32);
                                    let s = (view.handwriting.scale_pct / 100.0).clamp(0.3, 2.5);
                                    view.pending_edit = Some(Edit::HandwritingInkOp {
                                        page,
                                        op: InkOp::Transform {
                                            selection: sel,
                                            offset_pt: [f64::from(o1[0] - o0[0]), f64::from(o1[1] - o0[1])],
                                            scale: [s, s],
                                            rotate_deg: view.handwriting.rotate_deg,
                                            duplicate: view.handwriting.duplicate,
                                        },
                                    });
                                }
                                if ui.add_enabled(ready, egui::Button::new(tl!("Thicken")).small()).clicked()
                                    && let Some(pi) = page_info
                                    && let Some(sel) = view.handwriting.to_user_selection(pi)
                                {
                                    view.pending_edit = Some(Edit::HandwritingInkOp {
                                        page,
                                        op: InkOp::WeightAndClean { selection: sel, delta_px: 1.0, sharpen: 0.25, clean_smudges: true },
                                    });
                                }
                                if ui.add_enabled(ready, egui::Button::new(tl!("Thin")).small()).clicked()
                                    && let Some(pi) = page_info
                                    && let Some(sel) = view.handwriting.to_user_selection(pi)
                                {
                                    view.pending_edit = Some(Edit::HandwritingInkOp {
                                        page,
                                        op: InkOp::WeightAndClean { selection: sel, delta_px: -1.0, sharpen: 0.2, clean_smudges: true },
                                    });
                                }
                                if ui.add_enabled(ready, egui::Button::new(tl!("Clean smudges")).small()).clicked()
                                    && let Some(pi) = page_info
                                    && let Some(sel) = view.handwriting.to_user_selection(pi)
                                {
                                    view.pending_edit = Some(Edit::HandwritingInkOp {
                                        page,
                                        op: InkOp::WeightAndClean { selection: sel, delta_px: 0.0, sharpen: 0.35, clean_smudges: true },
                                    });
                                }
                                if ui.add_enabled(ready, egui::Button::new(tl!("Erase ink")).small()).clicked()
                                    && let Some(pi) = page_info
                                    && let Some(sel) = view.handwriting.to_user_selection(pi)
                                {
                                    view.pending_edit = Some(Edit::HandwritingInkOp { page, op: InkOp::Erase { selection: sel } });
                                }
                                if ui.add_enabled(ready, egui::Button::new(tl!("Vectorize")).small()).clicked()
                                    && let Some(pi) = page_info
                                    && let Some(sel) = view.handwriting.to_user_selection(pi)
                                {
                                    view.pending_edit =
                                        Some(Edit::HandwritingInkOp { page, op: InkOp::Vectorize { selection: sel, color_override: None } });
                                }
                            });
                        }
                        StudioTab::FreehandPen => {
                            view.handwriting.select_mode = CanvasSelectMode::Pen;
                            ui.label(egui::RichText::new(tl!("Draw directly on the page, then bake your strokes.")).small().color(t.text_muted));
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(egui::RichText::new(tl!("Ink:")).small().color(t.text_muted));
                                if ui.selectable_label(view.handwriting.pen_color.is_none(), tl!("Auto")).clicked() {
                                    view.handwriting.pen_color = None;
                                }
                                for (name, rgb) in [("Black", [22u8, 24, 28]), ("Blue", [27, 61, 143]), ("Red", [168, 32, 32])] {
                                    let active = view.handwriting.pen_color == Some(rgb);
                                    if ui
                                        .selectable_label(active, egui::RichText::new("●").color(Color32::from_rgb(rgb[0], rgb[1], rgb[2])))
                                        .on_hover_text(name)
                                        .clicked()
                                    {
                                        view.handwriting.pen_color = Some(rgb);
                                    }
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(tl!("Width (pt):")).small().color(t.text_muted));
                                ui.add(egui::Slider::new(&mut view.handwriting.pen_width_pt, 0.6..=6.0).fixed_decimals(1));
                            });
                            ui.add(widgets::checkbox(&mut view.handwriting.pen_bake_into_scan, tl!("Blend into scanned paper")));
                            ui.add_space(6.0);
                            let has_strokes = allowed && !view.handwriting.pen_strokes.is_empty() && page_info.is_some();
                            ui.horizontal(|ui| {
                                if ui.add_enabled_ui(has_strokes, |ui| widgets::pill_button(ui, tl!("Bake strokes"), true)).inner.clicked()
                                    && let Some(pi) = page_info
                                {
                                    let strokes = view
                                        .handwriting
                                        .pen_strokes
                                        .drain(..)
                                        .map(|pts| FreehandStroke {
                                            points: pts
                                                .into_iter()
                                                .map(|[x, y]| {
                                                    let [u, v] = pi.view_to_user(x, y);
                                                    [f64::from(u), f64::from(v), 1.0]
                                                })
                                                .collect(),
                                        })
                                        .collect();
                                    view.pending_edit = Some(Edit::HandwritingInkOp {
                                        page,
                                        op: InkOp::FreehandPen {
                                            strokes,
                                            width_pt: view.handwriting.pen_width_pt,
                                            color: view.handwriting.pen_color,
                                            bake_into_scan: view.handwriting.pen_bake_into_scan,
                                        },
                                    });
                                }
                                if ui.add_enabled_ui(has_strokes, |ui| widgets::pill_button(ui, tl!("Clear"), false)).inner.clicked() {
                                    view.handwriting.pen_strokes.clear();
                                }
                            });
                        }
                    }
                });
        });
}

/// Render the Extract Handwriting modal dialog body. Returns `(start_now, close)`.
pub(crate) fn extract_body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> (bool, bool) {
    let pages = app.active_ids().and_then(|(_, id)| app.session.get(id)).map_or(1, |d| d.info.pages.len().max(1));
    let models = pdfcraft_engine::ocr::Models::find();
    let available = models.is_some();
    let has_trocr = models.as_ref().is_some_and(pdfcraft_engine::ocr::Models::has_handwriting);
    let active_doc = app.active_ids().map(|(_, id)| id);
    let d = &mut app.handwriting_draft;
    d.to = d.to.clamp(1, pages);
    d.from = d.from.clamp(1, d.to);

    ui.horizontal(|ui| {
        ui.add(icons::image("pen-line", 20.0, HW_ACCENT));
        ui.label(egui::RichText::new(tl!("Extract Handwriting")).font(theme::semibold(18.0)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let badge = if has_trocr { tl!("Offline Hybrid TrOCR + PP-OCRv6") } else { tl!("PP-OCRv6 Only") };
            let col = if has_trocr { Color32::from_rgb(0x1E, 0x8E, 0x4E) } else { t.text_muted };
            ui.label(egui::RichText::new(badge).small().color(col));
        });
    });
    ui.add_space(6.0);

    egui::Frame::new().fill(t.hover).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            widgets::radio_value(ui, &mut d.pages, OcrPages::All, tl!("All pages"));
            widgets::radio_value(ui, &mut d.pages, OcrPages::Current, tl!("Current page"));
            widgets::radio_value(ui, &mut d.pages, OcrPages::Range, tl!("From"));
            let on = d.pages == OcrPages::Range;
            ui.add_enabled(on, egui::DragValue::new(&mut d.from).range(1..=pages));
            ui.label(tl!("to"));
            ui.add_enabled(on, egui::DragValue::new(&mut d.to).range(1..=pages));
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(tl!("Resolution"));
            egui::ComboBox::from_id_salt("hw-dpi").selected_text(format!("{} dpi", d.dpi)).width(120.0).show_ui(ui, |ui| {
                for v in [200u32, 240, 300] {
                    ui.selectable_value(&mut d.dpi, v, format!("{v} dpi"));
                }
            });
        });
        ui.add_space(4.0);
        ui.add(widgets::checkbox(&mut d.suppress_rules, tl!("Suppress ruled notebook and form lines")));
        ui.add(widgets::checkbox(&mut d.enhance_chromatic_ink, tl!("Enhance blue / coloured pen ink")));
        ui.add_enabled(has_trocr, widgets::checkbox(&mut d.use_trocr_fusion, tl!("Use hybrid TrOCR cursive fusion")));
        ui.add(widgets::checkbox(&mut d.apply_searchable_layer, tl!("Add invisible searchable text layer to PDF")));
        ui.add(widgets::checkbox(&mut d.extract_ink_and_vector, tl!("Also extract transparent ink PNG & vector ink paths")));
    });

    let mut export_action: Option<&'static str> = None;
    let mut review_suspects = false;
    if let Some(res) = app.handwriting_result.as_ref().filter(|r| Some(r.doc) == active_doc) {
        ui.add_space(8.0);
        egui::Frame::new()
            .fill(t.hover)
            .stroke(Stroke::new(1.0, t.border))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} lines · {} handwritten · {} printed · {} rules suppressed · {:.0}% conf",
                            res.total_lines,
                            res.handwritten_lines,
                            res.printed_lines,
                            res.rules_suppressed,
                            res.mean_confidence * 100.0
                        ))
                        .small()
                        .color(t.text_muted),
                    );
                });
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut app.handwriting_draft.preview_markdown, true, tl!("Markdown format"));
                    ui.selectable_value(&mut app.handwriting_draft.preview_markdown, false, tl!("Plain text"));
                    if ui.small_button(tl!("Copy")).clicked() {
                        let txt = if app.handwriting_draft.preview_markdown { &res.markdown } else { &res.plain_text };
                        ui.ctx().copy_text(txt.clone());
                    }
                    if ui.small_button(tl!("Save Markdown")).clicked() {
                        export_action = Some("md");
                    }
                    if ui.small_button(tl!("Save Text")).clicked() {
                        export_action = Some("txt");
                    }
                    if res.pages.iter().any(|p| p.ink_layer.is_some()) && ui.small_button(tl!("Export Ink PNG")).clicked() {
                        export_action = Some("ink");
                    }
                    if res.pages.iter().any(|p| !p.vector_contours.is_empty()) && ui.small_button(tl!("Export Vector PDF")).clicked() {
                        export_action = Some("vec");
                    }
                    if ui.small_button(tl!("Review suspects")).clicked() {
                        review_suspects = true;
                    }
                });
                ui.add_space(4.0);
                let mut preview = if app.handwriting_draft.preview_markdown { res.markdown.clone() } else { res.plain_text.clone() };
                egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                    ui.add(egui::TextEdit::multiline(&mut preview).desired_width(f32::INFINITY).desired_rows(8));
                });
            });
    }

    if let Some(kind) = export_action {
        app.export_handwriting_artifact(kind);
    }
    if review_suspects {
        app.execute("ocr.correct");
    }

    if !available {
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(tl!("Handwriting models are missing. Reinstall FerricPDF, or set PDFCRAFT_MODELS to the folder that holds them."))
                .small()
                .color(t.text_muted),
        );
    }

    let running = app.handwriting_run.is_some();
    ui.add_space(10.0);
    let (mut start_now, mut close) = (false, false);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = if running { tl!("Extracting…") } else { tl!("Extract handwriting") };
            if ui.add_enabled_ui(available && !running, |ui| widgets::pill_button(ui, label, true)).inner.clicked() {
                start_now = true;
            }
            if widgets::pill_button(ui, tl!("Close"), false).clicked() {
                close = true;
            }
        });
    });
    (start_now, close || review_suspects)
}

impl PdfCraftApp {
    /// Start background offline handwriting extraction for the active document.
    pub fn start_handwriting_extract(&mut self) {
        if self.handwriting_run.is_some() {
            self.notify_tr("Handwriting extraction is already running");
            return;
        }
        let Some((vi, id)) = self.active_ids() else { return };
        let d = &self.handwriting_draft;
        let pages: Vec<usize> = match d.pages {
            OcrPages::All => Vec::new(),
            OcrPages::Current => vec![self.views[vi].current],
            OcrPages::Range => (d.from.saturating_sub(1)..d.to).collect(),
        };
        let settings = d.settings();
        let apply_layer = settings.apply_searchable_layer;
        let Some(job) = self.session.handwriting_job(id, &pages, settings) else { return };
        let progress = Arc::new(Mutex::new(HandwritingProgress { total: job.pages.len(), ..Default::default() }));
        let p = progress.clone();
        let work = move || {
            let result = pdfcraft_engine::ocr::engine().map(|ocr| {
                job.run(&ocr, |done, total| {
                    let Ok(mut s) = p.lock() else { return false };
                    s.done = done;
                    s.total = total;
                    !s.cancel
                })
            });
            if let Ok(mut s) = p.lock() {
                s.result = Some(result);
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        if self.run_inline {
            work();
        } else {
            std::thread::Builder::new().name("ferricpdf-htr".into()).spawn(work).ok();
        }
        #[cfg(target_arch = "wasm32")]
        work();
        self.handwriting_run = Some(HandwritingRun { doc: id, apply_layer, progress });
        self.poll_handwriting();
    }

    /// Poll background handwriting extraction progress and apply searchable layer on completion.
    pub(crate) fn poll_handwriting(&mut self) {
        // Also analyze handwriting style on demand when the user finishes a canvas box/lasso drag.
        if let Some((vi, id)) = self.active_ids()
            && self.views[vi].handwriting.needs_analyze
        {
            self.views[vi].handwriting.needs_analyze = false;
            let page = self.views[vi].handwriting.page;
            if let Some(pi) = self.session.get(id).and_then(|d| d.info.pages.get(page)).cloned()
                && let Some(rect) = self.views[vi].handwriting.to_user_rect(&pi)
                && let Ok(style) = self.session.analyze_handwriting(id, page, rect)
            {
                self.views[vi].handwriting.preset_face = style.matched_face.clone();
                self.views[vi].handwriting.style = Some(style);
            }
        }

        let Some(run) = self.handwriting_run.as_ref() else { return };
        let (doc, apply_layer, progress) = (run.doc, run.apply_layer, run.progress.clone());
        let Ok(mut s) = progress.lock() else { return };
        let Some(result) = s.result.take() else {
            let msg = crate::i18n::fmt(
                tl!("Extracting handwriting… page {d} of {t}"),
                &[("d", &(s.done + 1).min(s.total.max(1)).to_string()), ("t", &s.total.max(1).to_string())],
            );
            drop(s);
            if self.toast.as_ref().is_none_or(|t| t.0 != msg) {
                self.notify(msg);
            }
            if let Some(ctx) = &self.ctx {
                ctx.request_repaint_after(std::time::Duration::from_millis(180));
            }
            return;
        };
        drop(s);
        self.handwriting_run = None;

        let extracted = match result {
            Ok(v) => v,
            Err(e) => {
                self.notify_error(e);
                return;
            }
        };

        if apply_layer {
            match self.session.apply_handwriting_layer(doc, &extracted) {
                Ok(_) => {
                    if let Some(info) = self.session.get(doc).map(|d| d.info.clone())
                        && let Some(view) = self.views.iter_mut().find(|v| v.id == doc)
                    {
                        view.document_changed(&info);
                    }
                }
                Err(e) => self.notify_error(e),
            }
        }

        let total_lines: usize = extracted.iter().map(|p| p.lines.len()).sum();
        let handwritten_lines: usize = extracted.iter().map(|p| p.handwritten_lines).sum();
        let printed_lines: usize = extracted.iter().map(|p| p.printed_lines).sum();
        let rules_suppressed: usize = extracted.iter().map(|p| p.rules_suppressed).sum();
        let trocr_used = extracted.iter().any(|p| p.trocr_used);
        let conf_sum: f32 = extracted.iter().map(|p| p.mean_confidence).sum();
        let mean_confidence = if extracted.is_empty() { 0.0 } else { conf_sum / extracted.len() as f32 };
        let plain_text = extracted.iter().map(ExtractedHandwritingPage::plain_text).collect::<Vec<_>>().join("\n\n");
        let markdown = extracted.iter().map(ExtractedHandwritingPage::markdown).collect::<Vec<_>>().join("\n\n---\n\n");

        self.handwriting_result = Some(HandwritingExtractResult {
            doc,
            pages: extracted,
            plain_text,
            markdown,
            total_lines,
            handwritten_lines,
            printed_lines,
            rules_suppressed,
            trocr_used,
            mean_confidence,
        });
        self.notify(format!("Extracted {total_lines} line(s) ({handwritten_lines} handwritten)"));
    }

    /// Save an extracted handwriting artifact (`md`, `txt`, `ink`, or `vec`) to disk.
    pub fn export_handwriting_artifact(&mut self, kind: &str) {
        let Some(res) = self.handwriting_result.clone() else { return };
        let stem = self
            .session
            .get(res.doc)
            .and_then(|d| std::path::Path::new(&d.name).file_stem().and_then(|s| s.to_str()).map(str::to_owned))
            .unwrap_or_else(|| "handwriting".to_string());

        let (suggested, ext, bytes): (String, &'static str, Vec<u8>) = match kind {
            "md" => (format!("{stem}_handwriting.md"), "md", res.markdown.into_bytes()),
            "txt" => (format!("{stem}_handwriting.txt"), "txt", res.plain_text.into_bytes()),
            "ink" => {
                let Some(layer) = res.pages.iter().find_map(|p| p.ink_layer.as_ref()) else {
                    self.notify_tr("No foreground ink layer was extracted");
                    return;
                };
                match encode_ink_layer_png(layer) {
                    Ok(png) => (format!("{stem}_ink.png"), "png", png),
                    Err(e) => {
                        self.notify_error(e);
                        return;
                    }
                }
            }
            "vec" => match export_vector_ink_pdf(&res.pages) {
                Ok(pdf) => (format!("{stem}_vector_ink.pdf"), "pdf", pdf),
                Err(e) => {
                    self.notify_error(e);
                    return;
                }
            },
            _ => return,
        };

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = self.export_dir_override.clone() {
            let target = std::path::PathBuf::from(dir).join(&suggested);
            match crate::editing::write_atomically(&target.to_string_lossy(), &bytes) {
                Ok(()) => self.notify(format!("Saved {suggested}")),
                Err(e) => self.notify_error(e),
            }
            return;
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let dialog = rfd::AsyncFileDialog::new()
                .set_title(tl!("Export handwriting").to_string())
                .set_file_name(&suggested)
                .add_filter(ext.to_uppercase(), &[ext]);
            self.ask_one(crate::pickers::Ask::Save(dialog), None, move |app, path| {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                match crate::editing::write_atomically(&path.to_string_lossy(), &bytes) {
                    Ok(()) => app.notify(format!("Saved {name}")),
                    Err(e) => app.notify_error(e),
                }
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = ext;
            match crate::editing::download(&suggested, &bytes) {
                Ok(()) => self.notify(format!("Downloaded {suggested}")),
                Err(e) => self.notify_error(e),
            }
        }
    }
}
