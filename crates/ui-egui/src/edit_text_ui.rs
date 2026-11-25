//! Edit a PDF ▸ Edit text & images: boxes around the paragraphs and images already on the page.
//! Click a paragraph to edit it in place (⌘Enter or clicking away applies and rewraps it to the
//! box, Esc cancels); drag it to move it, or drag the handle on its left or right edge to rewrap
//! it to a new width. Click an image to select it: drag to move, drag a corner to resize (keeping
//! its proportions), right-click for rotate, flip, replace, save and delete; Delete removes it.

use std::collections::BTreeMap;
use std::sync::Arc;

use egui::{Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Stroke};
use pdfcraft_engine::{Edit, ObjectKind, ObjectTarget};
use pdfcraft_render::DocInfo;

use crate::canvas::{DocView, PageXform};
use crate::edit_text_geom::{Edge, Quad, UserQuad, block_quad, line_quad, user_along, user_length};

const ACCENT: Color32 = Color32::from_rgb(0x14, 0x73, 0xE6);

/// A cached, read-only page background. The source glyphs are removed before rasterization;
/// colour, pictures and unselected text beneath the editor remain visible.
#[derive(Default)]
pub(crate) struct TextBackground {
    key: Option<(u64, usize, usize)>,
    renderer: Option<pdfcraft_render::RenderPool>,
    texture: Option<egui::TextureHandle>,
    tag: Option<u64>,
    received: Option<u64>,
    textless_tried: bool,
    /// The paragraph as Apply/Save will write it, drawn by the page renderer.
    pub(crate) drafts: crate::edit_text_draft::Drafts,
}

impl TextBackground {
    pub fn pending(&self) -> bool {
        self.renderer.is_some() && self.received != self.tag || self.drafts.pending()
    }

    /// The draft's bounds (user space) once the engine has laid it out.
    pub(crate) fn draft_rect(&self) -> Option<[f64; 4]> {
        self.drafts.shown.as_ref().and_then(|d| d.draft_rect)
    }

    /// Whether `ed` is shown through the engine's drafts (else through egui's own lettering over
    /// the textless page: a scan's word or line, or a draft the engine couldn't make).
    pub(crate) fn drafting(&self, ed: &LineEditor) -> bool {
        draft_mode(ed) && !self.drafts.failed_for(&(ed.text.clone(), ed.style()))
    }

    pub fn prepare(&mut self, ctx: &egui::Context, doc: &pdfcraft_engine::Document, editor: Option<&LineEditor>, scale: f32) {
        let key = editor.map(|ed| (doc.edit_generation(), ed.page, ed.block));
        if self.key != key {
            *self = Self { key, ..Default::default() };
        }
        if let Some(ed) = editor.filter(|ed| draft_mode(ed)) {
            let measure = ed.source.as_ref().is_some_and(|(b, _)| !b.rtl && !b.vertical);
            self.drafts.update(ctx, doc, ed.page, ed.block, (ed.text.clone(), ed.style()), scale, measure);
        }
        // The page without the paragraph's glyphs, under egui's own lettering: needed only when
        // the engine's drafts can't show the text (made once per paragraph).
        if let (Some((_, page, block)), Some(ed)) = (key, editor)
            && !self.textless_tried
            && !self.drafting(ed)
        {
            self.textless_tried = true;
            self.renderer = doc.text_edit_preview(page, block).ok().map(|p| p.renderer());
        }
        let (Some((_, page, _)), Some(renderer)) = (self.key, self.renderer.as_ref()) else { return };
        let Some(p) = doc.info.pages.get(page) else { return };
        let max_side = ctx.input(|i| i.max_texture_side) as f32;
        let scale = scale.min(crate::canvas::BASE_SIDE.min(max_side) / p.width.max(p.height).max(1.0));
        let tag = (scale * 1000.0) as u64;
        if self.tag != Some(tag) {
            renderer.set_queue(vec![pdfcraft_render::RenderRequest { page, scale, tag, ..Default::default() }]);
            self.tag = Some(tag);
        }
        if let Some(out) = renderer.try_recv() {
            if out.error.is_some() {
                self.renderer = None;
                self.texture = None;
                return;
            }
            if out.request.tag == tag {
                self.texture = Some(ctx.load_texture(
                    "text-editor-background",
                    crate::canvas::texture_image([out.width as usize, out.height as usize], out.rgba),
                    egui::TextureOptions::LINEAR,
                ));
                self.received = Some(tag);
            }
        }
        if self.received != Some(tag) {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }

    pub fn ready(&self, page: usize, block: usize) -> bool {
        self.key.is_some_and(|(_, p, b)| (p, b) == (page, block)) && self.texture.is_some()
    }

    pub fn paint(&self, painter: &egui::Painter, xf: &PageXform, page: usize, editor: Option<&LineEditor>) {
        // The engine's draft: the page around the paragraph as it will be saved.
        if let Some(ed) = editor.filter(|ed| ed.page == page && self.drafting(ed)) {
            let _ = ed;
            self.drafts.paint(painter, xf);
            return;
        }
        let Some(_) = editor.filter(|ed| ed.page == page && self.ready(page, ed.block)) else { return };
        let Some(tex) = &self.texture else { return };
        // Font metrics can underestimate the actual glyph ink. Paint the complete textless
        // page so overhanging glyphs cannot remain outside the estimated source rectangle.
        let painter = painter.with_clip_rect(painter.clip_rect().intersect(xf.rect));
        xf.paint_image(&painter, tex.id(), 0.0, 0.0, 1.0, 1.0);
    }
}

/// What the inline editor shows of the engine's drafts (for tests and the control channel).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EditorDraftStatus {
    /// The page shows the engine's rewrite of the paragraph (or the paragraph itself), not egui's lettering.
    pub drafting: bool,
    /// A rewrite of the current text is on screen.
    pub current: bool,
    /// The characters' places come from the drawn glyphs.
    pub mapped: bool,
    pub pending: bool,
    /// Fallback fonts the rewrite drew characters in (the document's font lacked them).
    pub substitutes: Vec<String>,
    /// Why the engine couldn't set the current text, when it couldn't.
    pub failed: Option<String>,
}

impl TextBackground {
    pub(crate) fn status(&self, ed: &LineEditor) -> EditorDraftStatus {
        let shown = self.drafts.shown.as_ref();
        EditorDraftStatus {
            drafting: self.drafting(ed),
            current: self.drafts.shown_text() == Some(ed.text.as_str()),
            mapped: shown.is_some_and(|d| d.map.is_some()),
            pending: self.drafts.pending(),
            substitutes: shown.map(|d| d.substitutes.clone()).unwrap_or_default(),
            failed: self.drafts.failed.as_ref().filter(|(k, _)| k.0 == ed.text).map(|(_, e)| e.clone()),
        }
    }
}

/// How many faint Edit-text outlines are drawn per page per frame. CAD plots can draw
/// ~1000 tiny images on one page; stroking all of them every frame (plus a hover query
/// per box) stalls the UI. Past this, only the selected and hovered boxes are outlined:
/// hit-testing still covers every image, so nothing becomes unselectable.
const MAX_OUTLINES: usize = 250;

/// Whether `ed` is a paragraph of real text, previewed through the engine's drafts.
fn draft_mode(ed: &LineEditor) -> bool {
    ed.target == EditTarget::Paragraph && !ed.scanned && ed.source.is_some()
}

/// A paragraph being edited.
#[derive(Clone, Debug, PartialEq)]
pub struct LineEditor {
    pub selection: Option<std::ops::Range<usize>>,
    pub font_resource: Option<String>,
    pub page: usize,
    pub block: usize,
    pub text: String,
    original: String,
    rect: Rect,
    /// The original PDF rectangle, in user space. It is converted again each frame so the editor
    /// stays attached while the page is zoomed, scrolled, or rotated.
    source_rect: [f32; 4],
    multiline: bool,
    source: Option<(pdfcraft_engine::TextBlock, Vec<pdfcraft_engine::TextLine>)>,
    pub(crate) fonts: BTreeMap<String, String>,
    /// The draft extends outside the source container; its frame follows the live draft bounds.
    pub overflow: bool,
    /// The initial source container width in screen pixels.
    max_width: f32,
    /// Current screen-space size. Recomputed from the current page transform before painting.
    size: f32,
    focus: bool,
    /// The Format text panel's values, and what the paragraph had (to send only changes).
    pub look: pdfcraft_engine::AddedText,
    look0: pdfcraft_engine::AddedText,
    /// Underline, line spacing (× size; 0 = the paragraph's own), character spacing (pt) and
    /// horizontal scale (%), and what they were.
    pub extras: Extras,
    extras0: Extras,
    /// The paragraph, or one line or word of a scan.
    pub target: EditTarget,
    /// The edited text's box along its own axes (user space), when it has one.
    quad: Option<UserQuad>,
    /// Recognised text over a scan: the scan shows under the editor, so it is covered.
    pub scanned: bool,
    /// Where the click that opened the paragraph landed (user space): the caret goes there.
    pub caret_at: Option<[f64; 2]>,
    /// That click was a double click: the word there is selected (typing replaces it).
    pub select_word: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Extras {
    pub underline: bool,
    pub line_spacing: f64,
    pub char_spacing: f64,
    pub scale: f64,
}

impl Default for Extras {
    fn default() -> Self {
        Extras { underline: false, line_spacing: 0.0, char_spacing: 0.0, scale: 100.0 }
    }
}

/// Underline, line spacing, character spacing and horizontal scale for the paragraph being
/// edited (under Format text). Returns `true` when something changed.
pub(crate) fn extras_panel(ui: &mut egui::Ui, e: &mut Extras) -> bool {
    let before = *e;
    ui.horizontal(|ui| {
        if crate::icons::button(ui, "underline", 26.0, e.underline, tl!("Underline")).clicked() {
            e.underline = !e.underline;
        }
        let zero = tl!("Line spacing").to_string();
        let label = |v: f64| if v == 0.0 { zero.clone() } else { format!("{v:.2}×") };
        egui::ComboBox::from_id_salt("line-spacing").selected_text(label(e.line_spacing)).width(110.0).show_ui(ui, |ui| {
            for v in [1.0, 1.15, 1.5, 2.0] {
                ui.selectable_value(&mut e.line_spacing, v, label(v));
            }
        });
    });
    ui.horizontal(|ui| {
        let l = ui.label(tl!("Character spacing"));
        ui.add(egui::DragValue::new(&mut e.char_spacing).range(-5.0..=50.0).speed(0.1).suffix(" pt")).labelled_by(l.id);
    });
    ui.horizontal(|ui| {
        let l = ui.label(tl!("Horizontal scale"));
        ui.add(egui::DragValue::new(&mut e.scale).range(10.0..=400.0).speed(1.0).suffix(" %")).labelled_by(l.id);
    });
    *e != before
}

impl LineEditor {
    pub(crate) fn has_changes(&self) -> bool {
        self.text != self.original || self.look != self.look0 || self.extras != self.extras0
    }

    /// Extra width permitted by the editor. Source containers now remain fixed.
    pub fn growth(&self) -> Option<f32> {
        (self.max_width > self.rect.width()).then_some(self.max_width)
    }

    /// The font the paragraph is set in (its `/BaseFont` without a subset tag), while its family,
    /// weight and slant are unchanged.
    pub(crate) fn source_face(&self) -> Option<String> {
        let unchanged = self.look.family == self.look0.family && self.look.bold == self.look0.bold && self.look.italic == self.look0.italic;
        let (block, _) = self.source.as_ref().filter(|_| unchanged)?;
        let name = block.base_font.as_str();
        let name = match name.split_once('+') {
            Some((tag, rest)) if tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()) => rest,
            _ => name,
        };
        (!name.is_empty()).then(|| name.to_owned())
    }

    /// Whether the edited text differs from the original (unsaved changes).
    pub fn has_unsaved_text(&self) -> bool {
        self.text != self.original
    }

    /// The formatting the panel changed.
    pub fn style(&self) -> pdfcraft_engine::BlockStyle {
        let (l, o) = (&self.look, &self.look0);
        let mut style = pdfcraft_engine::BlockStyle {
            resource: self.font_resource.clone(),
            family: (l.family != o.family || l.bold != o.bold || l.italic != o.italic).then_some((l.family, l.bold, l.italic)),
            size: (l.size != o.size).then_some(l.size),
            color: (l.color != o.color).then_some(l.color),
            align: (l.align != o.align).then_some(l.align),
            underline: (self.extras.underline != self.extras0.underline).then_some(self.extras.underline),
            line_spacing: (self.extras.line_spacing != self.extras0.line_spacing && self.extras.line_spacing > 0.0)
                .then_some(self.extras.line_spacing),
            char_spacing: (self.extras.char_spacing != self.extras0.char_spacing).then_some(self.extras.char_spacing),
            scale: (self.extras.scale != self.extras0.scale).then_some(self.extras.scale),
            ..Default::default()
        };
        if let Some(range) = &self.selection
            && (style.family.is_some()
                || style.resource.is_some()
                || style.size.is_some()
                || style.color.is_some()
                || style.underline.is_some()
                || style.char_spacing.is_some()
                || style.scale.is_some())
        {
            style.ranges.push(pdfcraft_engine::RangeStyle {
                range: range.clone(),
                family: style.family.take(),
                resource: style.resource.take(),
                size: style.size.take(),
                color: style.color.take(),
                underline: style.underline.take(),
                char_spacing: style.char_spacing.take(),
                scale: style.scale.take(),
            });
        }
        style
    }

    /// After applying formatting: the paragraph now has it.
    pub fn applied(&mut self) {
        self.selection = None;
        self.font_resource = None;
        self.look0 = self.look.clone();
        self.extras0 = self.extras;
        self.original = self.text.clone();
        self.focus = true;
    }

    /// Adopt the rewritten paragraph's current geometry before the next overlay frame.
    pub(crate) fn refresh_source(&mut self, block: &pdfcraft_engine::TextBlock, lines: Vec<pdfcraft_engine::TextLine>) {
        self.source_rect = block.rect.map(|v| v as f32);
        self.multiline = block.rows.len() > 1;
        self.quad = Some(block_quad(block, &lines));
        self.source = Some((block.clone(), lines));
        self.text = block.editor_text.clone();
        self.original = self.text.clone();
    }
}

/// The look shown for a paragraph: the family and weight guessed from its PDF font name.
fn source_look(base_font: &str, size: f64, color: [f64; 3], detected_bold: bool, detected_italic: bool) -> pdfcraft_engine::AddedText {
    use pdfcraft_engine::FontFamily as F;
    let name = base_font.to_ascii_lowercase();
    let family = if ["courier", "mono", "consolas", "menlo", "monaco", "lucida console"].iter().any(|s| name.contains(s)) {
        F::Courier
    } else if !name.contains("sans") && ["times", "serif", "roman", "cambria", "georgia", "palatino", "garamond"].iter().any(|s| name.contains(s)) {
        F::Times
    } else {
        F::Helvetica
    };
    pdfcraft_engine::AddedText {
        family,
        bold: detected_bold || ["bold", "black", "heavy", "semibold", "demi"].iter().any(|s| name.contains(s)),
        italic: detected_italic || ["italic", "oblique", "slanted"].iter().any(|s| name.contains(s)),
        size: (size * 10.0).round() / 10.0,
        color,
        ..Default::default()
    }
}

fn look_of(b: &pdfcraft_engine::TextBlock) -> pdfcraft_engine::AddedText {
    source_look(&b.base_font, b.size, b.color, b.bold, b.italic)
}

fn editor_font(look: &pdfcraft_engine::AddedText, size: f32) -> FontId {
    let family = match (look.family, look.bold) {
        (pdfcraft_engine::FontFamily::Courier, _) => FontFamily::Monospace,
        (_, true) => FontFamily::Name("semibold".into()),
        (_, false) => FontFamily::Proportional,
    };
    FontId::new(size, family)
}

fn color32(color: [f64; 3]) -> Color32 {
    Color32::from_rgb(
        (color[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (color[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (color[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

/// The dark box behind text too pale to read on white.
const DARK_EDITOR_FILL: Color32 = Color32::from_gray(0x26);

/// WCAG relative luminance of an sRGB colour.
fn luminance(c: Color32) -> f32 {
    let channel = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
}

/// WCAG contrast ratio between two colours (1 to 21).
fn contrast(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// The inline editor's background for text drawn in `text`: white, or a dark box when the text
/// reads better on that (white or pale text, which would vanish on white).
pub(crate) fn editor_fill(text: Color32) -> Color32 {
    if contrast(text, Color32::WHITE) >= contrast(text, DARK_EDITOR_FILL) { Color32::WHITE } else { DARK_EDITOR_FILL }
}

/// Active pointer gesture on a selected page image.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ImageDrag {
    Move { start: Pos2 },
    Resize { handle: crate::image_toolbar::ImageHandle, start: Pos2 },
    Rotate { start: Pos2 },
}

impl ImageDrag {
    fn start(self) -> Pos2 {
        match self {
            Self::Move { start } | Self::Resize { start, .. } | Self::Rotate { start } => start,
        }
    }
}

/// A selected page image, and what the pointer is doing to it.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageSelection {
    pub page: usize,
    pub index: usize,
    drag: Option<ImageDrag>,
}

impl ImageSelection {
    pub fn new(page: usize, index: usize) -> Self {
        Self { page, index, drag: None }
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }
}

/// Once a selected handle or rotation knob is grabbed, text under it cannot take over the gesture.
/// The same applies during interactive crop mode or after the pointer leaves the image/page while dragging.
pub(crate) fn image_owns_pointer(ui: &egui::Ui, xf: &PageXform, page: usize, info: &DocInfo, view: &DocView) -> bool {
    if view.image_crop.as_ref().is_some_and(|c| c.page == page) {
        return true;
    }
    let Some(selection) = view.image_selection.as_ref().filter(|s| s.page == page) else { return false };
    if selection.drag.is_some() {
        return true;
    }
    let Some(image) = view.edit_images.get(&page).and_then(|(_, images)| images.get(selection.index)) else { return false };
    let Some(rect) = image.visible_rect else { return false };
    let b = xf.user_rect(info, page, rect.map(|v| v as f32));
    let p = ui.input(|i| if i.pointer.primary_down() { i.pointer.press_origin() } else { i.pointer.hover_pos() });
    p.is_some_and(|p| crate::image_toolbar::hit_test_handle(b, p).is_some())
}

/// What a drag on a paragraph box takes hold of.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Grip {
    Move,
    /// The edge where the text starts or ends along its own baseline (whatever its angle on
    /// screen), dragged to rewrap the paragraph.
    Edge(Edge),
    /// A line of recognised text over a scan, picked by dragging along it.
    Line(usize),
}

/// A paragraph box being dragged: moved, or (from a handle on its start or end edge) resized.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockDrag {
    page: usize,
    block: usize,
    /// A paragraph index belongs to the document generation where the press was resolved.
    generation: u64,
    /// Where the drag started (screen).
    start: Pos2,
    grip: Grip,
}

/// How far an edge grip reaches either side of a box's edge (screen pixels).
const EDGE_REACH: f32 = 6.0;

/// The topmost box under `p` and what it grabs there.
fn grab_at(boxes: &[Quad], editable: &[bool], p: Pos2) -> Option<(usize, Grip)> {
    boxes.iter().enumerate().rev().filter(|(i, _)| editable.get(*i).copied().unwrap_or(true)).find_map(|(i, b)| match b.edge_at(p, EDGE_REACH) {
        Some(e) => Some((i, Grip::Edge(e))),
        None => b.contains(p).then_some((i, Grip::Move)),
    })
}

/// A box's outline: a rectangle when it is upright on screen (as before), else its turned shape;
/// dashed for recognised text over a scan.
fn outline(painter: &egui::Painter, q: &Quad, stroke: Stroke, scanned: bool) {
    if scanned {
        q.dashed(painter, stroke);
    } else if q.upright_on_screen() {
        painter.rect_stroke(q.bounding_rect(), CornerRadius::same(2), stroke, egui::StrokeKind::Outside);
    } else {
        q.stroke(painter, stroke);
    }
}

/// What part of the text an editor changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditTarget {
    /// The paragraph (rewrapped, with formatting).
    Paragraph,
    /// One line, by its index in the page's lines (a line of a scan).
    Line(usize),
    /// One word of a line, numbered as `replace_word` numbers them (a word of a scan).
    Word { line: usize, word: usize },
}

/// A click on recognised text waiting to see whether it becomes a double click.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ScanClick {
    page: usize,
    block: usize,
    generation: u64,
    time: f64,
}

/// "This page is a scan": offered where the Edit text tool clicked a page with no text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScanPrompt {
    pub page: usize,
    /// The clicked point (user space).
    pub at: [f64; 2],
    /// Recognition is running for it.
    pub running: bool,
}

/// Edit text state besides the open editor.
#[derive(Default)]
pub struct EditTextState {
    /// The page's lines (with the document generation they were read at).
    pub(crate) lines: std::collections::HashMap<usize, (u64, Arc<Vec<pdfcraft_engine::TextLine>>)>,
    scan_click: Option<ScanClick>,
    pub scan_prompt: Option<ScanPrompt>,
    /// Recognize text on this page, then edit the text at this user-space point.
    pub recognize: Option<(usize, [f64; 2])>,
    /// Open the paragraph at this user-space point once the page has text.
    pub open_at: Option<(usize, [f64; 2])>,
}

impl EditTextState {
    /// The lines of `page`, read again only after an edit.
    pub(crate) fn lines(&mut self, doc: &pdfcraft_engine::Document, page: usize) -> Arc<Vec<pdfcraft_engine::TextLine>> {
        let generation = doc.edit_generation();
        match self.lines.get(&page) {
            Some((g, l)) if *g == generation => l.clone(),
            _ => {
                let l = Arc::new(doc.text_lines(page));
                self.lines.insert(page, (generation, l.clone()));
                l
            }
        }
    }
}

/// What a right-click on a selected image asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ImageAction {
    Replace(usize, usize),
    Save(usize, usize),
}

/// Whether a picture or grouped artwork on screen at `b` is the page's background: it covers
/// nearly the whole page (a scanned form, a letterhead drawn as one Form XObject).
pub(crate) fn is_background(xf: &PageXform, b: Rect) -> bool {
    let page = xf.rect.area();
    page > 0.0 && b.intersect(xf.rect).area() >= 0.85 * page
}

/// Whether `image` at screen rect `b` should stay protected behind `Alt`-click so clicking gaps
/// between text never picks up full-page background artwork or a full-page OCR scan.
///
/// Embedded raster photos, logos, figures, and non-scan hero images (including Word/Canva/Figma/Chrome
/// single-image Form XObjects where `raster_object().is_some()`) select on the first click whenever
/// the click does not land directly on an editable text block.
pub(crate) fn is_protected_background(xf: &PageXform, b: Rect, image: &pdfcraft_engine::PageImage, has_text: bool, has_scanned_text: bool) -> bool {
    if !has_text || !is_background(xf, b) {
        return false;
    }
    if image.raster_object().is_none() {
        return true;
    }
    let page = xf.rect.area();
    has_scanned_text && page > 0.0 && b.intersect(xf.rect).area() >= 0.95 * page
}

/// Alt (Option) is held with the primary button's press or release this frame, or held now.
pub(crate) fn alt_press(ui: &egui::Ui) -> bool {
    ui.input(|i| {
        i.events
            .iter()
            .find_map(|e| match e {
                egui::Event::PointerButton { button: egui::PointerButton::Primary, modifiers, .. } => Some(modifiers.alt),
                _ => None,
            })
            .unwrap_or(i.modifiers.alt)
    })
}

fn user_box(xf: &PageXform, info: &DocInfo, page: usize, r: Rect) -> [f64; 4] {
    let p = &info.pages[page];
    let (a, b) = (xf.screen_to_view(r.min), xf.screen_to_view(r.max));
    let (u, v) = (p.view_to_user(a.0, a.1), p.view_to_user(b.0, b.1));
    [u[0].min(v[0]) as f64, u[1].min(v[1]) as f64, u[0].max(v[0]) as f64, u[1].max(v[1]) as f64]
}

/// Images on a page: select, 8-handle resize, rotation knob, live pixel texture preview, magnetic
/// snap guides, and right-click context menu. Returns `true` when the pointer was used.
#[allow(clippy::too_many_arguments)]
pub(crate) fn image_input(
    ui: &egui::Ui,
    resp: &egui::Response,
    xf: &PageXform,
    page: usize,
    doc: &pdfcraft_engine::Document,
    images: &[pdfcraft_engine::PageImage],
    view: &mut DocView,
    action: &mut Option<ImageAction>,
    allow_interaction: bool,
    has_text: bool,
    has_scanned_text: bool,
    units: crate::units::Unit,
) -> bool {
    let info = &doc.info;
    let boxes: Vec<Rect> = images.iter().map(|im| im.visible_rect.map_or(Rect::NOTHING, |r| xf.user_rect(info, page, r.map(|v| v as f32)))).collect();
    let painter = ui.painter();
    let hover_pos = ui.input(|i| i.pointer.hover_pos());
    let image_contains = |index: usize, point: Pos2| {
        let (x, y) = xf.screen_to_view(point);
        let Some(p) = info.pages.get(page) else { return false };
        let user = p.view_to_user(x, y);
        images.get(index).is_some_and(|im| im.contains(user.map(f64::from)))
    };
    let selected = view.image_selection.as_ref().filter(|s| s.page == page).map(|s| s.index).filter(|i| *i < boxes.len());
    let dragging = view.image_selection.as_ref().is_some_and(ImageSelection::is_dragging);
    let alt = alt_press(ui);
    let pickable = |i: usize| {
        Some(i) == selected
            || alt
            || boxes.get(i).zip(images.get(i)).is_some_and(|(b, im)| !is_protected_background(xf, *b, im, has_text, has_scanned_text))
    };
    // Few images: faint outlines for all of them, as before. Many: only the selected and
    // hovered boxes, so a ~1000-image CAD page stays interactive in Edit text & images.
    // Fully clipped placements (empty visible frames) get no outline.
    let faint_all = boxes.len() <= MAX_OUTLINES;
    if faint_all {
        for b in boxes.iter().filter(|b| b.is_positive() && !(has_text && is_background(xf, **b))) {
            painter.rect_stroke(*b, CornerRadius::ZERO, Stroke::new(0.75, ACCENT.gamma_multiply(0.35)), egui::StrokeKind::Outside);
        }
    }
    let hovered_box =
        hover_pos.and_then(|p| boxes.iter().enumerate().rposition(|(i, b)| b.is_positive() && b.contains(p) && pickable(i) && image_contains(i, p)));
    if !faint_all {
        for i in selected.into_iter().chain(hovered_box.filter(|h| Some(*h) != selected)) {
            if let Some(b) = boxes.get(i).filter(|b| b.is_positive()) {
                painter.rect_stroke(*b, CornerRadius::ZERO, Stroke::new(0.75, ACCENT.gamma_multiply(0.35)), egui::StrokeKind::Outside);
            }
        }
    }
    for i in selected.into_iter().chain(hovered_box).collect::<Vec<_>>() {
        let Some(b) = boxes.get(i).copied().filter(|b| b.is_positive()) else { continue };
        if selected == Some(i) {
            if !dragging {
                painter.rect_filled(b, CornerRadius::ZERO, ACCENT.gamma_multiply(0.04));
            }
        } else {
            painter.rect_stroke(b, CornerRadius::ZERO, Stroke::new(1.5, ACCENT.gamma_multiply(0.7)), egui::StrokeKind::Outside);
        }
    }
    // The selected image: 8 handles, top rotation knob, live pixel texture preview, magnetic snap.
    if let Some(i) = selected.filter(|i| boxes.get(*i).is_some_and(|b| b.is_positive())) {
        let crop_active_here =
            view.image_crop.as_ref().is_some_and(|c| c.page == page && c.target_key == crate::canvas::image_target_key(false, page, i));
        if crop_active_here {
            return true;
        }
        let b = boxes[i];
        let hit_handle = hover_pos.and_then(|p| crate::image_toolbar::hit_test_handle(b, p));
        if view.image_selection.as_ref().is_some_and(|s| s.drag.is_none()) {
            crate::image_toolbar::paint_image_selection(painter, b, ACCENT, hit_handle, None);
            if allow_interaction && let Some(h) = hit_handle {
                ui.ctx().set_cursor_icon(crate::image_toolbar::cursor_for_handle(h));
            }
        }
        let origin = ui.input(|i| i.pointer.press_origin());
        if allow_interaction
            && resp.drag_started()
            && let Some(o) = origin
        {
            if let Some(h) = crate::image_toolbar::hit_test_handle(b, o) {
                let drag = if h == crate::image_toolbar::ImageHandle::Rotate {
                    ImageDrag::Rotate { start: o }
                } else {
                    ImageDrag::Resize { handle: h, start: o }
                };
                if let Some(s) = view.image_selection.as_mut() {
                    s.drag = Some(drag);
                }
            } else if image_contains(i, o)
                && let Some(s) = view.image_selection.as_mut()
            {
                s.drag = Some(ImageDrag::Move { start: o });
            }
        }
        if let Some(drag) = view.image_selection.as_ref().and_then(|s| s.drag) {
            let p = hover_pos.or_else(|| ui.input(|inp| inp.pointer.interact_pos())).unwrap_or_else(|| drag.start());
            let preview_tex = view.ensure_image_preview(ui.ctx(), doc, false, page, i).map(|(_, _, tid)| tid);
            let clip_painter = painter.with_clip_rect(painter.clip_rect().intersect(xf.rect));
            let released = resp.drag_stopped() || !ui.input(|inp| inp.pointer.primary_down());
            match drag {
                ImageDrag::Move { start } => {
                    let raw_preview = b.translate(p - start);
                    let alt_held = ui.input(|inp| inp.modifiers.alt);
                    let page_rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(xf.pw, xf.ph));
                    let siblings: Vec<Rect> = boxes
                        .iter()
                        .enumerate()
                        .filter(|(k, r)| *k != i && r.is_positive() && !is_background(xf, **r))
                        .map(|(_, r)| xf.screen_to_view_rect(*r))
                        .collect();
                    let snap = crate::snap_guides::snap_rect(xf.screen_to_view_rect(raw_preview), page_rect, &siblings, alt_held);
                    let preview = xf.view_rect_to_screen(snap.snapped_rect);
                    crate::snap_guides::paint_guides(
                        painter,
                        &snap.guides,
                        |pt| xf.view_point_to_screen(pt),
                        crate::snap_guides::DEFAULT_GUIDE_COLOR,
                    );
                    if let Some(tid) = preview_tex {
                        crate::image_toolbar::paint_live_texture_preview(&clip_painter, tid, preview, 0.0, 0.85);
                    }
                    let visible = preview.intersect(xf.rect);
                    if visible.is_positive() {
                        if preview_tex.is_none() {
                            painter.rect_filled(visible, CornerRadius::ZERO, ACCENT.gamma_multiply(0.06));
                        }
                        let ubox = user_box(xf, info, page, preview);
                        let badge = image_live_badge(images.get(i), ubox, units);
                        crate::image_toolbar::paint_image_selection(painter, visible, ACCENT, None, Some(&badge));
                    }
                    if released {
                        if let Some(s) = view.image_selection.as_mut() {
                            s.drag = None;
                        }
                        if preview != b {
                            let target = map_visible_change_to_full(xf, info, page, images.get(i), b, preview);
                            view.pending_edit = Some(Edit::EditPageImage {
                                page,
                                index: i,
                                change: pdfcraft_engine::ImageEdit::Move(user_box(xf, info, page, target)),
                            });
                        }
                    }
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                }
                ImageDrag::Resize { handle, start } => {
                    let free_aspect = ui.input(|inp| inp.modifiers.shift);
                    let preview = crate::image_toolbar::compute_resized_rect(b, handle, start, p, free_aspect);
                    if let Some(tid) = preview_tex {
                        crate::image_toolbar::paint_live_texture_preview(&clip_painter, tid, preview, 0.0, 0.85);
                    }
                    let visible = preview.intersect(xf.rect);
                    if visible.is_positive() {
                        if preview_tex.is_none() {
                            painter.rect_filled(visible, CornerRadius::ZERO, ACCENT.gamma_multiply(0.06));
                        }
                        let ubox = user_box(xf, info, page, preview);
                        let badge = image_live_badge(images.get(i), ubox, units);
                        crate::image_toolbar::paint_image_selection(painter, visible, ACCENT, Some(handle), Some(&badge));
                    }
                    if released {
                        if let Some(s) = view.image_selection.as_mut() {
                            s.drag = None;
                        }
                        if preview != b {
                            let target = map_visible_change_to_full(xf, info, page, images.get(i), b, preview);
                            view.pending_edit = Some(Edit::EditPageImage {
                                page,
                                index: i,
                                change: pdfcraft_engine::ImageEdit::Move(user_box(xf, info, page, target)),
                            });
                        }
                    }
                    ui.ctx().set_cursor_icon(crate::image_toolbar::cursor_for_handle(handle));
                }
                ImageDrag::Rotate { start } => {
                    let snap_15 = ui.input(|inp| inp.modifiers.shift);
                    let deg = crate::image_toolbar::compute_rotation_degrees(b.center(), start, p, snap_15);
                    let rad = deg.to_radians();
                    if let Some(tid) = preview_tex {
                        crate::image_toolbar::paint_live_texture_preview(&clip_painter, tid, b, rad, 0.85);
                    }
                    paint_rotated_outline(&clip_painter, b, rad, ACCENT);
                    let badge = if (deg - deg.round()).abs() < 0.05 { format!("{deg:.0}°") } else { format!("{deg:.1}°") };
                    crate::image_toolbar::paint_image_selection(painter, b, ACCENT, Some(crate::image_toolbar::ImageHandle::Rotate), Some(&badge));
                    if released {
                        if let Some(s) = view.image_selection.as_mut() {
                            s.drag = None;
                        }
                        if deg.abs() > 0.1 {
                            view.pending_edit =
                                Some(Edit::EditPageImage { page, index: i, change: pdfcraft_engine::ImageEdit::RotateBy(f64::from(deg)) });
                        }
                    }
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                }
            }
            return true;
        }
        if allow_interaction
            && ui.input(|inp| inp.key_pressed(egui::Key::Delete) || inp.key_pressed(egui::Key::Backspace))
            && !ui.ctx().egui_wants_keyboard_input()
        {
            view.image_selection = None;
            view.image_crop = None;
            view.pending_edit = Some(Edit::EditPageImage { page, index: i, change: pdfcraft_engine::ImageEdit::Delete });
            return true;
        }
    }
    if !allow_interaction {
        return false;
    }
    let Some(p) = hover_pos.filter(|p| xf.rect.contains(*p)) else { return false };
    let Some(hit) = boxes.iter().enumerate().rposition(|(i, b)| b.contains(p) && pickable(i) && image_contains(i, p)) else { return false };
    if selected != Some(hit) {
        painter.rect_stroke(boxes[hit], CornerRadius::ZERO, Stroke::new(1.5, ACCENT.gamma_multiply(0.7)), egui::StrokeKind::Outside);
    }
    let Some(b) = boxes.get(hit).copied() else { return false };
    let handle = if selected == Some(hit) { crate::image_toolbar::hit_test_handle(b, p) } else { None };
    ui.ctx().set_cursor_icon(match (selected == Some(hit), handle) {
        (true, Some(h)) => crate::image_toolbar::cursor_for_handle(h),
        (true, None) => egui::CursorIcon::Move,
        _ => egui::CursorIcon::PointingHand,
    });
    if resp.clicked() || resp.secondary_clicked() {
        view.image_selection = Some(ImageSelection::new(page, hit));
        view.content.selected = None;
        view.image_crop = None;
    }
    if selected == Some(hit) {
        resp.context_menu(|ui| {
            use pdfcraft_engine::ImageEdit as E;
            let items: [(&str, Option<E>); 4] = [
                (tl!("Rotate Clockwise"), Some(E::Rotate(1))),
                (tl!("Rotate Counterclockwise"), Some(E::Rotate(3))),
                (tl!("Flip Horizontal"), Some(E::Flip { horizontal: true })),
                (tl!("Flip Vertical"), Some(E::Flip { horizontal: false })),
            ];
            for (label, change) in items {
                if ui.button(label).clicked() {
                    view.pending_edit = change.map(|c| Edit::EditPageImage { page, index: hit, change: c });
                    ui.close();
                }
            }
            let raster = images.get(hit).is_some_and(|image| image.raster_object().is_some());
            if ui.add_enabled(raster, egui::Button::new(tl!("Replace Image…"))).clicked() {
                *action = Some(ImageAction::Replace(page, hit));
                ui.close();
            }
            if ui.add_enabled(raster, egui::Button::new(tl!("Save Image As…"))).clicked() {
                *action = Some(ImageAction::Save(page, hit));
                ui.close();
            }
            ui.separator();
            if ui.button(tl!("Delete")).clicked() {
                view.image_selection = None;
                view.image_crop = None;
                view.pending_edit = Some(Edit::EditPageImage { page, index: hit, change: E::Delete });
                ui.close();
            }
        });
    }
    true
}

/// Map a visible-frame move/resize (`b -> preview`) onto the image's full unclipped placement so
/// exclusive crops transform cleanly together with their pixels.
fn map_visible_change_to_full(
    xf: &PageXform,
    info: &DocInfo,
    page: usize,
    image: Option<&pdfcraft_engine::PageImage>,
    b: Rect,
    preview: Rect,
) -> Rect {
    let raw = image.map_or(b, |im| xf.user_rect(info, page, im.rect.map(|v| v as f32)));
    let ratio = |new: f32, old: f32| if old.abs() > 1e-3 && (new / old).is_finite() { new / old } else { 1.0 };
    let factor = egui::vec2(ratio(preview.width(), b.width()), ratio(preview.height(), b.height()));
    Rect::from_min_max(preview.min + (raw.min - b.min) * factor, preview.min + (raw.max - b.min) * factor)
}

/// Format a live size + effective DPI badge for an existing page image during move/resize.
fn image_live_badge(image: Option<&pdfcraft_engine::PageImage>, user_rect: [f64; 4], units: crate::units::Unit) -> String {
    let (pixel_w, pixel_h) = image.map_or((0, 0), pdfcraft_engine::PageImage::pixel_dimensions);
    let is_raster = image.is_some_and(|im| im.raster_object().is_some());
    let summary = crate::image_studio_ui::ImageQualitySummary::from_meta(&crate::image_studio_ui::ImageMeta {
        pixel_w,
        pixel_h,
        width_pt: (user_rect[2] - user_rect[0]).abs(),
        height_pt: (user_rect[3] - user_rect[1]).abs(),
        is_raster,
        ..Default::default()
    });
    summary.format_live_badge(units)
}

/// Paint a crisp rotated wireframe outline around `rect` while dragging the top rotation knob.
pub(crate) fn paint_rotated_outline(painter: &egui::Painter, rect: Rect, angle_rad: f32, accent: Color32) {
    let c = rect.center();
    let (sin, cos) = angle_rad.sin_cos();
    let rot = |p: Pos2| {
        let d = p - c;
        egui::pos2(c.x + d.x * cos - d.y * sin, c.y + d.x * sin + d.y * cos)
    };
    let pts = vec![rot(rect.left_top()), rot(rect.right_top()), rot(rect.right_bottom()), rot(rect.left_bottom())];
    painter.add(egui::Shape::closed_line(pts, Stroke::new(1.5, accent)));
}

/// Paragraphs and their screen boxes for a page (turned with their text); hover outlines, click
/// opens the editor. On recognised text over a scan a double click edits one word and a drag
/// along a line edits that line. Returns `true` when the pointer was used.
#[allow(clippy::too_many_arguments)]
pub(crate) fn page_input(
    ui: &egui::Ui,
    resp: &egui::Response,
    xf: &PageXform,
    page: usize,
    doc: &pdfcraft_engine::Document,
    blocks: &[pdfcraft_engine::TextBlock],
    lines: &[pdfcraft_engine::TextLine],
    has_images: bool,
    view: &mut DocView,
    allow_interaction: bool,
) -> bool {
    let info = &doc.info;
    if view.block_drag.is_some_and(|d| d.generation != doc.edit_generation()) {
        view.block_drag = None;
        return true;
    }
    let user_quads: Vec<UserQuad> = blocks.iter().map(|b| block_quad(b, lines)).collect();
    let boxes: Vec<Quad> = user_quads.iter().map(|q| Quad::from_user(xf, info, page, q).expand(2.0)).collect();
    // Text painted over by a later filled shape (white-out) can't be edited: no box, no hit.
    let editable: Vec<bool> =
        blocks.iter().map(|b| b.scanned || !b.lines.iter().all(|i| lines.get(*i).is_some_and(|l| l.hidden() && !l.scanned))).collect();
    let painter = ui.painter();
    let active = view.line_editor.as_ref().filter(|e| e.page == page).map(|e| e.block);
    for (i, (b, block)) in boxes.iter().zip(blocks).enumerate() {
        if active != Some(i) && editable.get(i).copied().unwrap_or(true) {
            let alpha = if block.scanned { 0.6 } else { 0.35 };
            outline(painter, b, Stroke::new(0.75, ACCENT.gamma_multiply(alpha)), block.scanned);
        }
    }
    // Recognition finished: open the paragraph where the page was clicked (or the nearest).
    if let Some((_, at)) = view.edit_text.open_at.filter(|(p, _)| *p == page)
        && !blocks.is_empty()
    {
        view.edit_text.open_at = None;
        let p = xf.user_point(info, page, [at[0] as f32, at[1] as f32]);
        let hit = boxes.iter().rposition(|b| b.contains(p)).or_else(|| {
            let d = |b: &Quad| b.bounding_rect().distance_sq_to_pos(p);
            boxes.iter().enumerate().min_by(|a, b| d(a.1).total_cmp(&d(b.1))).map(|(i, _)| i)
        });
        if let Some(hit) = hit {
            open_paragraph(ui, xf, page, doc, blocks, lines, &user_quads, hit, view);
        }
        return true;
    }
    // A single click on a scan opens its paragraph once it can no longer become a double click.
    if let Some(c) = view.edit_text.scan_click.filter(|c| c.page == page) {
        let now = ui.input(|i| i.time);
        let delay = ui.ctx().options(|o| o.input_options.max_double_click_delay);
        if c.generation != doc.edit_generation() || c.block >= blocks.len() || view.line_editor.is_some() {
            view.edit_text.scan_click = None;
        } else if !resp.double_clicked() && now - c.time > delay {
            view.edit_text.scan_click = None;
            open_paragraph(ui, xf, page, doc, blocks, lines, &user_quads, c.block, view);
            return true;
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
        }
    }
    if !allow_interaction {
        return false;
    }
    let draw_handles = |b: &Quad| {
        for e in [Edge::Start, Edge::End] {
            b.edge_handle(e).fill(painter, Color32::WHITE, Stroke::new(1.0, ACCENT));
        }
    };
    // A drag in progress: the box follows the pointer (or the grabbed edge does); releasing applies it.
    if let Some(d) = view.block_drag.filter(|d| d.page == page)
        && let (Some(b), Some(l), Some(uq)) = (boxes.get(d.block).copied(), blocks.get(d.block), user_quads.get(d.block))
    {
        let p = ui.input(|i| i.pointer.interact_pos()).unwrap_or(d.start);
        // How far the pointer moved along the text's own baseline (screen pixels).
        let along = (p - d.start).dot(b.along_unit());
        let preview = match d.grip {
            Grip::Move => b.translate(p - d.start),
            Grip::Edge(e) => b.with_edge_moved(e, along, 12.0),
            Grip::Line(line) => lines.get(line).map_or(b, |l| Quad::from_user(xf, info, page, &line_quad(l)).expand(1.0)),
        };
        let resizing = matches!(d.grip, Grip::Edge(_));
        if let Grip::Line(_) = d.grip {
            preview.fill(painter, ACCENT.gamma_multiply(0.12), Stroke::new(1.5, ACCENT));
        } else {
            outline(painter, &preview, Stroke::new(1.5, ACCENT), false);
        }
        if resizing {
            draw_handles(&preview);
        }
        ui.ctx().set_cursor_icon(match d.grip {
            Grip::Edge(_) => b.resize_cursor(),
            Grip::Move => egui::CursorIcon::Grabbing,
            Grip::Line(_) => egui::CursorIcon::Text,
        });
        if resp.drag_stopped() || !ui.input(|i| i.pointer.any_down()) {
            view.block_drag = None;
            match d.grip {
                Grip::Line(line) => {
                    if let Some(source) = lines.get(line) {
                        open_part(page, d.block, source, EditTarget::Line(line), source.text.clone(), line_quad(source), view);
                    }
                }
                Grip::Edge(e) if preview != b => {
                    // The new width along the paragraph's own baseline (user space). A moved start
                    // edge moves the paragraph with it, along that baseline.
                    let k = (b.length() / user_length(uq).max(1e-6) as f32).max(1e-6);
                    let moved = f64::from((preview.length() - b.length()) / k);
                    let width = user_length(uq) + moved;
                    let a = user_along(uq);
                    let offset = (e == Edge::Start && moved != 0.0).then_some([-a[0] * moved, -a[1] * moved]);
                    let style = pdfcraft_engine::BlockStyle { width: Some(width), offset, ..Default::default() };
                    view.pending_edit = Some(Edit::EditTextBlock { page, block: d.block, text: l.text.clone(), style });
                }
                Grip::Move if preview != b => {
                    // Translation must keep the selected source operators. Rewriting unchanged text
                    // would also remove unrelated paragraphs that now overlap this one (#594).
                    let (from, to) = (xf.screen_to_user(info, page, d.start), xf.screen_to_user(info, page, p));
                    view.pending_edit = Some(Edit::MoveObjects {
                        page,
                        objects: vec![ObjectTarget { kind: ObjectKind::Text, index: d.block }],
                        offset: [to[0] - from[0], to[1] - from[1]],
                    });
                }
                _ => {}
            }
        }
        return true;
    }
    // Dragging a box (not while a paragraph is open for typing) moves it; from an edge, resizes it.
    // What it grabs comes from where the button went down, not where the pointer is now: egui
    // only calls it a drag once the pointer has moved a few pixels (or been held a moment), and a
    // quick flick has left the edge by then. On a scan the body picks the line under the press
    // (moving the recognised text would part it from the pixels it stands for).
    if resp.drag_started()
        && active.is_none()
        && let Some(o) = ui.input(|i| i.pointer.press_origin())
        && let Some((block, grip)) = grab_at(&boxes, &editable, o)
    {
        let grip = match (grip, blocks.get(block)) {
            (Grip::Move, Some(b)) if b.scanned => match line_at(xf, info, page, b, lines, o) {
                Some(line) => Grip::Line(line),
                None => return true,
            },
            (g, _) => g,
        };
        view.edit_text.scan_click = None;
        view.block_drag = Some(BlockDrag { page, block, generation: doc.edit_generation(), start: o, grip });
        return true;
    }
    let Some(p) = ui.input(|i| i.pointer.hover_pos()).filter(|p| xf.rect.contains(*p)) else { return false };
    let Some((hit, grip)) = grab_at(&boxes, &editable, p) else {
        // A page that is only pictures: offer to recognize its text.
        if blocks.is_empty() && has_images && resp.clicked() && active.is_none() {
            view.edit_text.scan_prompt = Some(ScanPrompt { page, at: xf.screen_to_user(info, page, p), running: false });
        }
        return false;
    };
    let (Some(block), Some(hit_box)) = (blocks.get(hit), boxes.get(hit).copied()) else { return false };
    if active != Some(hit) {
        outline(painter, &hit_box, Stroke::new(1.5, ACCENT), false);
    }
    // The word under the pointer on a scan (a double click edits just it).
    let word = block.scanned.then(|| word_at(xf, info, page, block, lines, p)).flatten();
    if let Some((_, _, _, q)) = &word
        && active.is_none()
    {
        Quad::from_user(xf, info, page, q).fill(painter, ACCENT.gamma_multiply(0.10), Stroke::NONE);
    }
    let on_edge = active.is_none() && matches!(grip, Grip::Edge(_));
    if active.is_none() {
        draw_handles(&hit_box);
    }
    ui.ctx().set_cursor_icon(if on_edge { hit_box.resize_cursor() } else { egui::CursorIcon::Text });
    let scan_line = || block.scanned.then(|| line_at(xf, info, page, block, lines, p)).flatten();
    if resp.double_clicked()
        && let Some((line, index, text, q)) = word
    {
        view.edit_text.scan_click = None;
        view.image_selection = None;
        if let Some(source) = lines.get(line) {
            open_part(page, hit, source, EditTarget::Word { line, word: index }, text, q, view);
        }
    } else if resp.double_clicked()
        && let Some(line) = scan_line()
        && let Some(source) = lines.get(line)
    {
        // Its words can't be told apart: the double click edits the line.
        view.image_selection = None;
        open_part(page, hit, source, EditTarget::Line(line), source.text.clone(), line_quad(source), view);
    } else if resp.double_clicked() && !block.scanned {
        // A double click selects the word under the pointer (the paragraph opens first if the
        // first click didn't already open it).
        view.image_selection = None;
        if active != Some(hit) {
            open_paragraph(ui, xf, page, doc, blocks, lines, &user_quads, hit, view);
        }
        if let Some(ed) = view.line_editor.as_mut() {
            ed.caret_at = Some(xf.screen_to_user(info, page, p));
            ed.select_word = true;
        }
    } else if resp.clicked() {
        view.image_selection = None;
        if block.scanned {
            let time = ui.input(|i| i.time);
            view.edit_text.scan_click = Some(ScanClick { page, block: hit, generation: doc.edit_generation(), time });
        } else {
            open_paragraph(ui, xf, page, doc, blocks, lines, &user_quads, hit, view);
        }
    }
    true
}

/// The line of paragraph `b` under the screen point `p`, by its index in the page's lines.
fn line_at(
    xf: &PageXform,
    info: &DocInfo,
    page: usize,
    b: &pdfcraft_engine::TextBlock,
    lines: &[pdfcraft_engine::TextLine],
    p: Pos2,
) -> Option<usize> {
    b.lines.iter().copied().find(|i| lines.get(*i).is_some_and(|l| Quad::from_user(xf, info, page, &line_quad(l)).expand(1.0).contains(p)))
}

/// The word of paragraph `b` under the screen point `p`: its line, its number in the line, its
/// text and its box.
fn word_at(
    xf: &PageXform,
    info: &DocInfo,
    page: usize,
    b: &pdfcraft_engine::TextBlock,
    lines: &[pdfcraft_engine::TextLine],
    p: Pos2,
) -> Option<(usize, usize, String, UserQuad)> {
    let line = line_at(xf, info, page, b, lines, p)?;
    let source = lines.get(line)?;
    let words = pdfcraft_engine::word_boxes(source);
    // A line drawn in one piece (some OCR layers) can't be repainted a word at a time.
    if words.len() != source.text.split_whitespace().count() {
        return None;
    }
    let screen: Vec<Quad> = words.iter().map(|w| Quad::from_user(xf, info, page, &w.quad)).collect();
    // On the word, or else the nearest one along the line (the gap between two words).
    let index = screen.iter().position(|q| q.expand(1.0).contains(p)).or_else(|| {
        let d = |q: &Quad| q.center().distance_sq(p);
        screen.iter().enumerate().min_by(|a, b| d(a.1).total_cmp(&d(b.1))).map(|(i, _)| i)
    })?;
    let w = words.into_iter().nth(index)?;
    Some((line, index, w.text, w.quad))
}

/// Open paragraph `hit` for editing.
#[allow(clippy::too_many_arguments)]
fn open_paragraph(
    ui: &egui::Ui,
    xf: &PageXform,
    page: usize,
    doc: &pdfcraft_engine::Document,
    blocks: &[pdfcraft_engine::TextBlock],
    lines: &[pdfcraft_engine::TextLine],
    user_quads: &[UserQuad],
    hit: usize,
    view: &mut DocView,
) {
    let (Some(l), Some(uq)) = (blocks.get(hit), user_quads.get(hit)) else { return };
    let info = &doc.info;
    let quad = Quad::from_user(xf, info, page, uq);
    let rect = xf.user_rect(info, page, l.rect.map(|v| v as f32)).expand(2.0);
    let text = l.editor_text.clone();
    // Screen pixels per point, along the paragraph's baseline.
    let scale = quad.length() / (user_length(uq).max(1.0) as f32);
    // How far the editor box may grow: a single-line upright paragraph's rewrite grows to the
    // page's right edge, a multi-line paragraph rewraps to its own width.
    let right = xf.rect.right().min(view.viewport_rect().right()) - 6.0;
    let max_width = if l.rows.len() == 1 && quad.upright_on_screen() { (right - rect.left()).max(rect.width()) } else { rect.width() };
    view.edit_text.scan_click = None;
    view.line_editor = Some(LineEditor {
        selection: None,
        font_resource: None,
        page,
        block: hit,
        text: text.clone(),
        original: text,
        rect,
        source_rect: l.rect.map(|v| v as f32),
        multiline: l.rows.len() > 1,
        source: Some((l.clone(), lines.to_vec())),
        fonts: install_source_fonts(ui.ctx(), doc, page),
        overflow: false,
        max_width,
        size: (l.size as f32 * scale).clamp(8.0, 72.0),
        focus: true,
        look: look_of(l),
        look0: look_of(l),
        extras: Extras::default(),
        extras0: Extras::default(),
        target: EditTarget::Paragraph,
        quad: Some(*uq),
        scanned: l.scanned,
        select_word: false,
        caret_at: ui.input(|i| i.pointer.interact_pos()).filter(|p| quad.expand(4.0).contains(*p)).map(|p| xf.screen_to_user(info, page, p)),
    });
}

/// Open one line or word (of a scan) for editing; `block` is the paragraph holding it.
#[allow(clippy::too_many_arguments)]
fn open_part(page: usize, block: usize, line: &pdfcraft_engine::TextLine, target: EditTarget, text: String, quad: UserQuad, view: &mut DocView) {
    let bounds = quad.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |r, p| [r[0].min(p[0]), r[1].min(p[1]), r[2].max(p[0]), r[3].max(p[1])]);
    let mut look = source_look(&line.base_font, line.size, line.color, line.bold, line.italic);
    // Recognised text is drawn invisibly: show the draft in ordinary ink.
    if line.scanned {
        look.color = [0.0, 0.0, 0.0];
    }
    view.edit_text.scan_click = None;
    view.line_editor = Some(LineEditor {
        selection: None,
        font_resource: None,
        page,
        block,
        text: text.clone(),
        original: text,
        rect: Rect::NOTHING,
        source_rect: bounds.map(|v| v as f32),
        multiline: false,
        source: None,
        fonts: BTreeMap::new(),
        overflow: false,
        max_width: 0.0,
        size: line.size as f32,
        focus: true,
        look: look.clone(),
        look0: look,
        extras: Extras::default(),
        extras0: Extras::default(),
        target,
        quad: Some(quad),
        scanned: line.scanned,
        caret_at: None,
        select_word: false,
    });
}

/// One TextEdit lays out all source runs; its caret and selection span the whole region.
pub(crate) fn install_source_fonts(ctx: &egui::Context, doc: &pdfcraft_engine::Document, page: usize) -> BTreeMap<String, String> {
    let programs = doc.text_editor_fonts(page);
    let mut definitions = ctx.fonts(|f| f.definitions().clone());
    // Only the current editor's document fonts live in the atlas. Never accumulate the
    // programs of previously opened files or add them to the interface's default families.
    definitions.font_data.retain(|name, _| !name.starts_with("pdf-source-"));
    definitions.families.retain(|family, _| !matches!(family, FontFamily::Name(name) if name.starts_with("pdf-source-")));
    let mut families = BTreeMap::new();
    for (index, program) in programs.iter().enumerate() {
        let name = format!("pdf-source-{index}");
        definitions.font_data.insert(name.clone(), Arc::new(egui::FontData::from_owned(program.bytes.clone())));
        families.insert(program.resource.clone(), name);
    }
    for program in &programs {
        let Some(name) = families.get(&program.resource) else { continue };
        // Word-created PDFs often split one face into several subsets. Use all of the
        // document's matching subsets before falling back for newly inserted characters.
        let mut stack = vec![name.clone()];
        stack.extend(
            programs
                .iter()
                .filter(|p| {
                    pdfcraft_fonts::embedding::face_key(&p.face) == pdfcraft_fonts::embedding::face_key(&program.face)
                        && p.resource != program.resource
                })
                .filter_map(|p| families.get(&p.resource).cloned()),
        );
        if let Some(fallback) = definitions.families.get(&FontFamily::Proportional) {
            stack.extend(fallback.iter().cloned());
        }
        definitions.families.insert(FontFamily::Name(name.clone().into()), stack);
    }
    if !families.is_empty() {
        ctx.set_fonts(definitions);
    }
    families
}

/// The draft laid out in its source runs' fonts and colours at `scale` screen pixels per point.
/// `fit` spaces each unchanged run to its source length (the in-page editor and preview); the
/// floating editor lays text out naturally.
fn editor_job(ctx: &egui::Context, ed: &LineEditor, text: &str, scale: f32, width: f32, fit: bool) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    // An unchanged PDF row already has an authoritative line break. Do not rewrap it
    // because font rounding or a fallback face measures a fraction of a pixel wider.
    job.wrap.max_width = if fit && text == ed.original && ed.look == ed.look0 && ed.extras == ed.extras0 { f32::INFINITY } else { width };
    if let Some((block, lines)) = &ed.source {
        let lefts: Vec<_> = block.rows.iter().filter_map(|r| r.first().and_then(|i| lines.get(*i)).map(|l| l.rect[0])).collect();
        let left_span = lefts.iter().copied().fold(f64::NEG_INFINITY, f64::max) - lefts.iter().copied().fold(f64::INFINITY, f64::min);
        let centered = block.rows.len() > 1
            && left_span > block.size * 0.5
            && block.rows.iter().all(|row| {
                let rect = row
                    .iter()
                    .filter_map(|i| lines.get(*i))
                    .map(|l| l.rect)
                    .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]);
                rect.is_some_and(|r| ((r[0] + r[2] - block.rect[0] - block.rect[2]) / 2.0).abs() < block.size)
            });
        if centered && fit {
            job.halign = egui::Align::Center;
        }
        for (range, index) in block.edited_spans(text) {
            let Some(line) = lines.get(index) else { continue };
            let mut look = source_look(&line.base_font, line.size, line.color, line.bold, line.italic);
            look.size = line.size;
            if ed.look.family != ed.look0.family {
                look.family = ed.look.family;
            }
            if ed.look.bold != ed.look0.bold {
                look.bold = ed.look.bold;
            }
            if ed.look.italic != ed.look0.italic {
                look.italic = ed.look.italic;
            }
            if ed.look.color != ed.look0.color {
                look.color = ed.look.color;
            }
            if ed.look.size != ed.look0.size {
                look.size = ed.look.size;
            }
            let mut font = editor_font(&look, (look.size as f32 * scale).clamp(1.0, 300.0));
            let original_face = ed.look.family == ed.look0.family && ed.look.bold == ed.look0.bold && ed.look.italic == ed.look0.italic;
            let embedded = original_face && ed.fonts.contains_key(&line.font);
            if embedded && let Some(name) = ed.fonts.get(&line.font) {
                font.family = FontFamily::Name(name.clone().into());
            }
            // The run's length along its own baseline (its box's width when it is upright).
            let length = if line.length.is_finite() && line.length > 0.0 { line.length } else { line.rect[2] - line.rect[0] };
            let spacing = if original_face && fit {
                let native_width = ctx.fonts_mut(|f| f.layout_no_wrap(line.text.clone(), font.clone(), Color32::BLACK).size().x);
                let target_width = (length * look.size / line.size.max(0.01)) as f32 * scale;
                (target_width - native_width) / line.text.chars().count().saturating_sub(1).max(1) as f32
            } else {
                0.0
            };
            job.append(
                text.get(range).unwrap_or_default(),
                0.0,
                egui::TextFormat {
                    font_id: font,
                    extra_letter_spacing: spacing + ed.extras.char_spacing as f32 * scale,
                    color: color32(look.color),
                    italics: look.italic && !embedded,
                    ..Default::default()
                },
            );
        }
    } else {
        job.append(
            text,
            0.0,
            egui::TextFormat {
                font_id: editor_font(&ed.look, (ed.look.size as f32 * scale).clamp(1.0, 300.0)),
                color: color32(ed.look.color),
                italics: ed.look.italic,
                ..Default::default()
            },
        );
    }
    job
}

/// Align the editable galley's baselines to the source rows instead of egui's interface
/// leading. Glyphs, meshes, caret and selection receive the same transform.
fn editor_galley(ui: &egui::Ui, ed: &LineEditor, text: &str, scale: f32, width: f32) -> Arc<egui::Galley> {
    let mut job = editor_job(ui.ctx(), ed, text, scale, width, true);
    let centered = job.halign == egui::Align::Center;
    job.halign = egui::Align::LEFT;
    let mut galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    let Some((block, lines)) = &ed.source else { return galley };
    let sources: Vec<_> = block
        .rows
        .iter()
        .filter_map(|row| {
            let first = row.first().and_then(|i| lines.get(*i))?;
            let rect = row
                .iter()
                .filter_map(|i| lines.get(*i))
                .map(|l| l.rect)
                .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])?;
            Some((first.baseline()[1], rect))
        })
        .collect();
    let Some((first_baseline, first_rect)) = sources.first().copied() else { return galley };
    let leading = if ed.extras.line_spacing > 0.0 {
        ed.extras.line_spacing * ed.look.size
    } else {
        let fallback = if block.lines.len() == 1 && !text.contains('\n') {
            block.lines.first().and_then(|i| lines.get(*i)).map_or(block.size * 1.2, |line| line.wrap_leading())
        } else {
            block.size * 1.5
        };
        sources.windows(2).map(|r| (r[0].0 - r[1].0).abs()).rfind(|v| *v > 0.0).unwrap_or(fallback)
    };
    let g = Arc::make_mut(&mut galley);
    let mut bounds = Rect::NOTHING;
    let mut meshes = Rect::NOTHING;
    for (index, placed) in g.rows.iter_mut().enumerate() {
        let (last_baseline, last_rect) = sources.last().copied().unwrap_or((first_baseline, first_rect));
        let (baseline, source_rect) = sources
            .get(index)
            .copied()
            .unwrap_or((last_baseline - index.saturating_add(1).saturating_sub(sources.len()) as f64 * leading, last_rect));
        let changed_size = ed.look.size != ed.look0.size;
        let ratio = if changed_size { ed.look.size / ed.look0.size.max(0.01) } else { 1.0 };
        let ascent = (source_rect[3] - sources.get(index).map_or(last_baseline, |s| s.0)) as f32 * scale * ratio as f32;
        let descent = (sources.get(index).map_or(last_baseline, |s| s.0) - source_rect[1]) as f32 * scale * ratio as f32;
        let base_y = (block.rect[3] - baseline) as f32 * scale;
        let row = Arc::make_mut(&mut placed.row);
        placed.pos.y = base_y - ascent;
        placed.pos.x = if centered { (width - row.size.x) / 2.0 } else { (source_rect[0] - block.rect[0]) as f32 * scale };
        for glyph in &mut row.glyphs {
            let dy = ascent - glyph.pos.y;
            glyph.pos.y = ascent;
            glyph.font_ascent = ascent;
            glyph.font_height = ascent + descent;
            glyph.line_height = ascent + descent;
            if !glyph.uv_rect.is_nothing() {
                for vertex in row.visuals.mesh.vertices.iter_mut().skip(glyph.first_vertex as usize).take(4) {
                    vertex.pos.y += dy;
                }
            }
        }
        row.size.y = (ascent + descent).max(1.0);
        row.visuals.mesh_bounds = row.visuals.mesh.vertices.iter().fold(Rect::NOTHING, |r, v| r.union(Rect::from_min_max(v.pos, v.pos)));
        bounds = bounds.union(Rect::from_min_size(placed.pos, row.size));
        meshes = meshes.union(row.visuals.mesh_bounds.translate(placed.pos.to_vec2()));
    }
    g.rect = Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(bounds.right().max(0.0), bounds.bottom().max(0.0)));
    g.mesh_bounds = meshes;
    galley
}

/// Whether the editor sits in the page as the text itself (upright text on an unturned page), or
/// floats beside turned text while the page shows a live, turned preview of the draft. egui edits
/// text only upright (its layer transforms translate and scale, they don't rotate), so a turned
/// line is typed upright next to where it stands and drawn turned in place as it changes.
fn inline_mode(ed: &LineEditor, xf: &PageXform, info: &DocInfo) -> bool {
    let Some(q) = ed.quad else { return true };
    let turned_view = !xf.rot.is_multiple_of(360) || info.pages.get(ed.page).is_some_and(|p| !p.rotation.is_multiple_of(360));
    !turned_view && Quad::from_user(xf, info, ed.page, &q).upright_on_screen()
}

/// Screen pixels per point along the edited text's baseline.
fn quad_scale(quad: &Quad, q: &UserQuad) -> f32 {
    (quad.length() / (user_length(q).max(1e-3) as f32)).max(0.01)
}

impl TextBackground {
    /// For text edited in the floating editor: the draft drawn turned where the text stands (over
    /// the textless page, or over the covered scan), framed by its box.
    pub fn paint_preview(&self, painter: &egui::Painter, xf: &PageXform, info: &DocInfo, page: usize, editor: Option<&LineEditor>) {
        let Some(ed) = editor.filter(|ed| ed.page == page) else { return };
        if inline_mode(ed, xf, info) {
            return;
        }
        let Some(uq) = ed.quad else { return };
        let quad = Quad::from_user(xf, info, page, &uq);
        let painter = painter.with_clip_rect(painter.clip_rect().intersect(xf.rect));
        // The engine's draft (or the paragraph itself) is the page: only the frame is drawn.
        if self.drafting(ed) {
            quad.expand(2.0).stroke(&painter, Stroke::new(1.5, ACCENT));
            return;
        }
        let scale = quad_scale(&quad, &uq);
        let color = color32(ed.look.color);
        // The source glyphs stay visible until the textless page arrives, and a scan's pixels
        // always do: cover them.
        if !self.ready(page, ed.block) || ed.scanned {
            quad.expand(1.0).fill(&painter, editor_fill(color), Stroke::NONE);
        }
        // Wrapped as the rewrite wraps: a paragraph of several rows at its own length.
        let wrap = if ed.multiline && ed.target == EditTarget::Paragraph { quad.length().max(1.0) } else { f32::INFINITY };
        let job = editor_job(painter.ctx(), ed, &ed.text, scale, wrap, true);
        let galley = painter.ctx().fonts_mut(|f| f.layout_job(job));
        let size = galley.size();
        let (origin, a) = (quad.text_origin(), quad.along_unit());
        painter.add(egui::epaint::TextShape::new(origin, galley, color).with_angle(quad.screen_angle()));
        quad.expand(2.0).stroke(&painter, Stroke::new(1.5, ACCENT));
        // A draft longer (or with more rows) than the source: its own frame along the text.
        if size.x > quad.length() + 1.5 || size.y > quad.height() + 1.5 {
            let down = egui::vec2(-a.y, a.x) * size.y.max(quad.height());
            let along = a * size.x.max(quad.length());
            Quad([origin + down, origin + down + along, origin + along, origin]).expand(2.0).dashed(&painter, Stroke::new(1.0, ACCENT));
        }
    }
}

/// The inline or floating editor; returns the edit once the text is applied.
pub(crate) fn overlay(ctx: &egui::Context, view: &mut DocView, info: &DocInfo) -> Option<Edit> {
    // Clicks outside the document (the Format text panel) keep the paragraph open.
    let viewport = view.viewport_rect();
    let outside = ctx.input(|i| i.pointer.latest_pos()).is_some_and(|p| !viewport.contains(p));
    let page = view.line_editor.as_ref()?.page;
    let xf = view.page_xform(page)?;
    let hold = view.objects.hold_editor;
    let background_ready = view.line_editor.as_ref().is_some_and(|ed| view.text_background.ready(ed.page, ed.block));
    // The engine's bounds of the draft on screen, once it is the current text's (until then the
    // frame follows the editor's own estimate).
    let draft_rect = view
        .line_editor
        .as_ref()
        .filter(|ed| view.text_background.drafts.shown_text() == Some(ed.text.as_str()))
        .and_then(|_| view.text_background.draft_rect())
        .map(|r| xf.user_rect(info, page, r.map(|v| v as f32)));
    let show = view.line_editor.as_ref().map(|ed| DraftShow::of(&view.text_background, ed)).unwrap_or_default();
    let ed = view.line_editor.as_mut()?;
    if hold {
        ed.focus = true;
    }
    // A font definition becomes active at the start of the next egui pass. Keep the source
    // raster visible until then instead of flashing an unrelated interface face.
    if !ctx.fonts(|f| ed.fonts.values().all(|name| f.definitions().families.contains_key(&FontFamily::Name(name.clone().into())))) {
        ctx.request_repaint();
        return None;
    }
    let bar_id = egui::Id::new(("inline-format-bar", view.id.0, ed.page, ed.block));
    let pointer = ctx.input(|i| i.pointer.press_origin().or(i.pointer.latest_pos()));
    let picker_open = ctx.data(|d| d.get_temp::<bool>(bar_id.with("color-picker-open"))).unwrap_or(false);
    let over_bar = pointer.is_some_and(|p| {
        ctx.memory(|m| {
            m.area_rect(bar_id).is_some_and(|r| r.expand(4.0).contains(p))
                || m.area_rect(bar_id.with("color-popover")).is_some_and(|r| r.expand(4.0).contains(p))
        })
    });
    let keys = Keys { outside, hold: hold || over_bar || picker_open };
    let mut done = if inline_mode(ed, &xf, info) {
        inline_editor(ctx, ed, &xf, info, background_ready, draft_rect, &show, keys)
    } else {
        floating_editor(ctx, ed, &xf, info, viewport, keys)
    };
    if done.is_none() && ed.target == EditTarget::Paragraph {
        let target_rect = draft_rect.unwrap_or_else(|| xf.user_rect(info, page, ed.source_rect));
        let canvas_rect = if viewport.is_positive() { viewport } else { ctx.content_rect() };
        let bar_state = crate::inline_format_bar::FormatBarState::from_added_text(
            &ed.look,
            ed.source_face().as_deref(),
            ed.look != ed.look0 || ed.extras != ed.extras0,
        );
        let tokens = crate::theme::Tokens::get(ctx);
        if let Some(action) = crate::inline_format_bar::show(ctx, bar_id, target_rect, canvas_rect, &bar_state, &tokens) {
            match action {
                crate::inline_format_bar::FormatBarAction::Done => done = Some(true),
                other => {
                    if matches!(other, crate::inline_format_bar::FormatBarAction::ResetStyle) {
                        ed.extras = ed.extras0;
                    }
                    if crate::inline_format_bar::apply_to_added_text(&other, &mut ed.look, &ed.look0) {
                        ctx.request_repaint();
                    }
                    ed.focus = true;
                }
            }
        }
    }
    let apply = done?;
    let ed = view.line_editor.take()?;
    if !apply {
        return None;
    }
    match ed.target {
        EditTarget::Paragraph => {
            let style = ed.style();
            (ed.text != ed.original || style != pdfcraft_engine::BlockStyle::default()).then_some(Edit::EditTextBlock {
                page: ed.page,
                block: ed.block,
                text: ed.text,
                style,
            })
        }
        EditTarget::Line(line) => (ed.text != ed.original).then_some(Edit::EditTextLine { page: ed.page, line, text: ed.text }),
        EditTarget::Word { line, word } => (ed.text != ed.original).then_some(Edit::EditTextWord { page: ed.page, line, word, text: ed.text }),
    }
}

/// What ends an edit besides the keys: a click outside the document doesn't, nor does holding the
/// editor open for the Format text panel.
#[derive(Clone, Copy)]
struct Keys {
    outside: bool,
    hold: bool,
}

/// After the text box: the selection (for formatting a range), focus, and Esc / ⌘Enter / click
/// away. `Some(true)` applies, `Some(false)` cancels.
fn after_text_box(ui: &egui::Ui, ed: &mut LineEditor, output: egui::text_edit::TextEditOutput, keys: Keys) -> Option<bool> {
    if let Some(cursor) = output.cursor_range {
        let selected = cursor.as_sorted_char_range();
        let byte = |index| ed.text.char_indices().nth(index).map_or(ed.text.len(), |(at, _)| at);
        ed.selection = (!selected.is_empty()).then(|| byte(selected.start.into())..byte(selected.end.into()));
    }
    let r = output.response;
    // A press inside the paragraph (the first frames after it opened, before the editor takes
    // the pointer, or the second click of a double click) never ends the edit.
    let inside = ui.input(|i| i.pointer.press_origin().or(i.pointer.latest_pos())).is_some_and(|p| ed.rect.union(r.rect).expand(2.0).contains(p));
    if r.lost_focus() && inside && !keys.outside {
        ed.focus = true;
    }
    if r.changed() {
        // The next pass measures the updated draft with the Apply/Save rewrite.
        ui.ctx().request_repaint();
    }
    if ed.focus {
        r.request_focus();
        ed.focus = false;
    }
    let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
    let apply = ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.command);
    if esc {
        Some(false)
    } else if apply || (r.lost_focus() && !inside && !keys.outside && !keys.hold) {
        Some(true)
    } else {
        None
    }
}

/// What the inline editor knows of the engine's drafts this frame.
#[derive(Clone, Default)]
struct DraftShow {
    /// The page shows the engine's draft (or the paragraph itself): egui's glyphs stay hidden.
    drafting: bool,
    /// Where the shown draft's characters stand.
    map: Option<crate::edit_text_draft::CharMap>,
    /// A draft has been shown (or measured) since the paragraph opened.
    arrived: bool,
    substitutes: Vec<String>,
    /// The engine couldn't set the current text in the document's fonts.
    failed: bool,
}

impl DraftShow {
    fn of(bg: &TextBackground, ed: &LineEditor) -> Self {
        let shown = bg.drafts.shown.as_ref();
        let drafting = bg.drafting(ed);
        DraftShow {
            drafting,
            map: shown.and_then(|d| d.map.clone()),
            arrived: shown.is_some(),
            substitutes: shown.map(|d| d.substitutes.clone()).unwrap_or_default(),
            failed: draft_mode(ed) && !drafting,
        }
    }
}

/// The galley the inline editor types into: each character where the engine's draft drew it
/// (estimated for characters typed since that draft), nothing painted; else egui's own layout of
/// the source runs, painted only when no draft can show the text.
fn inline_galley(ui: &egui::Ui, ed: &LineEditor, xf: &PageXform, text: &str, scale: f32, width: f32, show: &DraftShow) -> Arc<egui::Galley> {
    let approximate = editor_galley(ui, ed, text, scale, width);
    if !show.drafting {
        return approximate;
    }
    let origin = ed.rect.min;
    let (pw, ph) = (xf.pw.max(1e-3), xf.ph.max(1e-3));
    let to_screen = |x: f32, y: f32| xf.norm_to_screen(x / pw, y / ph) - origin.to_vec2();
    let mapped = show.map.as_ref().and_then(|map| {
        // Typed characters take their width in the editor's own layout (screen → points).
        let k = (xf.rect.width() / pw).max(1e-3);
        let widths: std::collections::HashMap<char, f32> =
            approximate.rows.iter().flat_map(|r| r.row.glyphs.iter().map(|g| (g.chr, g.advance_width / k))).collect();
        map.patched(text, |c| widths.get(&c).copied().unwrap_or(ed.look.size as f32 * 0.5))
    });
    match mapped {
        Some(map) => {
            // The source runs' sections (fonts, colours) stay in the job; only their places move.
            let job = editor_job(ui.ctx(), ed, text, scale, f32::INFINITY, false);
            let template = ui.fonts_mut(|f| f.layout_job(job));
            crate::edit_text_draft::mapped_galley(template, &map, to_screen)
        }
        None => crate::edit_text_draft::hide_glyphs(approximate),
    }
}

/// The word (letters, digits and joiners within it) around character `at` of `text`, as a
/// character range; the character itself when it isn't part of a word.
fn word_range(text: &str, at: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let in_word = |c: &char| c.is_alphanumeric() || matches!(c, '\'' | '\u{2019}' | '_' | '-' | '.' | ',' | '$' | '%' | '/' | '@');
    // A click just past a word's end still picks that word.
    let at = if chars.get(at).is_none_or(|c| !in_word(c)) && at > 0 && chars.get(at - 1).is_some_and(in_word) { at - 1 } else { at };
    if chars.get(at).is_none_or(|c| !in_word(c)) {
        return (at.min(chars.len()), (at + 1).min(chars.len()));
    }
    let start = chars.get(..at).map_or(at, |before| before.iter().rposition(|c| !in_word(c)).map_or(0, |i| i + 1));
    let mut end = chars.get(at..).map_or(at, |after| after.iter().position(|c| !in_word(c)).map_or(chars.len(), |i| at + i));
    // Punctuation that ends a sentence or a list item isn't part of the word.
    while end > start + 1 && end > at + 1 && chars.get(end - 1).is_some_and(|c| matches!(c, '.' | ',' | '-' | '/')) {
        end -= 1;
    }
    (start, end)
}

/// A small note under the editor's frame.
fn editor_note(ui: &egui::Ui, at: Pos2, text: &str) {
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("edit-text-note")));
    let ink = Color32::from_gray(0x30);
    let galley = painter.layout(text.to_owned(), FontId::proportional(11.0), ink, 420.0);
    let rect = Rect::from_min_size(at, galley.size()).expand(3.0);
    painter.rect_filled(rect, CornerRadius::same(3), Color32::from_rgba_unmultiplied(0xFF, 0xF8, 0xE1, 0xF0));
    painter.rect_stroke(rect, CornerRadius::same(3), Stroke::new(0.5, Color32::from_gray(0xB0)), egui::StrokeKind::Inside);
    painter.galley(at, galley, ink);
}

/// The editor in the page, over the text it replaces (upright text on an unturned page).
#[allow(clippy::too_many_arguments)]
fn inline_editor(
    ctx: &egui::Context,
    ed: &mut LineEditor,
    xf: &PageXform,
    info: &DocInfo,
    background_ready: bool,
    draft_rect: Option<Rect>,
    show: &DraftShow,
    keys: Keys,
) -> Option<bool> {
    // Reproject the source box every frame. The page may have been zoomed, scrolled or rotated
    // while the format panel was open.
    ed.rect = xf.user_rect(info, ed.page, ed.source_rect);
    ed.max_width = ed.rect.width();
    let scale = (ed.rect.width() / (ed.source_rect[2] - ed.source_rect[0]).abs().max(0.01)).max(0.01);
    ed.size = (ed.look.size as f32 * scale).clamp(1.0, 300.0);
    let font = editor_font(&ed.look, ed.size);
    let text_color = color32(ed.look.color);
    let part = ed.target != EditTarget::Paragraph;
    let mut done = None;
    egui::Area::new(egui::Id::new("edit-text-line")).order(egui::Order::Foreground).fixed_pos(Pos2::new(ed.rect.left(), ed.rect.top())).show(
        ctx,
        |ui| {
            // The editor opens at the source size. Once text changes, show the real draft
            // extent: single rows (and a word or line of a scan) grow toward the page edge,
            // paragraphs rewrap at their source width, and the visible frame grows/shrinks
            // vertically with their rows.
            let single_run = ed.source.as_ref().is_some_and(|(block, _)| block.lines.len() == 1);
            let grows = part || (!ed.multiline && single_run && !ed.text.contains('\n') && ed.has_changes());
            let width = if grows {
                let job = editor_job(ui.ctx(), ed, &ed.text, scale, f32::INFINITY, true);
                let natural = ui.fonts_mut(|f| f.layout_job(job)).size().x;
                natural
                    .max(ed.size * 0.4)
                    .max(if part { ed.rect.width() } else { 0.0 })
                    .min((xf.rect.right() - ed.rect.left() - 36.0 * scale).max(ed.rect.width()))
            } else {
                ed.rect.width().max(1.0)
            };
            ui.set_width(width);
            let measured = inline_galley(ui, ed, xf, &ed.text, scale, width, show);
            ed.overflow = ed.has_changes() && (measured.rect.width() > ed.rect.width() + 1.5 || measured.rect.height() > ed.rect.height() + 1.5);
            let visible = Rect::from_min_size(ed.rect.min + measured.rect.min.to_vec2(), measured.rect.size().max(egui::vec2(1.0, 1.0)));
            // Unsupported source programs use an interface fallback whose glyph advances
            // can differ from the PDF's. Keep every visible row inside the growing frame.
            let live = if part { visible.union(ed.rect) } else { draft_rect.map_or(visible, |bounds| bounds.union(visible)) };
            ui.painter().rect_stroke(live.expand(2.0), CornerRadius::ZERO, Stroke::new(1.5, ACCENT), egui::StrokeKind::Outside);
            if show.drafting && !show.substitutes.is_empty() {
                let fonts = show.substitutes.join(", ");
                let note = crate::i18n::fmt(tl!("Shown in {font}: the document's font doesn't have these characters."), &[("font", &fonts)]);
                editor_note(ui, live.left_bottom() + egui::vec2(0.0, 6.0), &note);
            } else if show.failed {
                editor_note(
                    ui,
                    live.left_bottom() + egui::vec2(0.0, 6.0),
                    tl!("Approximate preview: this text can't be set in the document's fonts."),
                );
            }
            // A scan's pixels show through a transparent editor: cover them, as the source glyphs
            // are until the textless page arrives. The engine's draft needs no cover: it is the page.
            let opaque = !show.drafting && (!background_ready || ed.scanned);
            // White, unless the text is too pale to read on white (white text from a coloured
            // banner, #913): then a dark box, with a caret that shows on it.
            let fill = if opaque { editor_fill(text_color) } else { Color32::TRANSPARENT };
            // Until the background worker finishes, cover the entire source box, including
            // lines the draft no longer occupies. Shrinking the text must never expose a copy.
            if opaque {
                ui.painter().rect_filled(ed.rect.expand(1.0), CornerRadius::ZERO, fill);
            }
            egui::Frame::NONE.fill(fill).show(ui, |ui| {
                // A textless PDF preview keeps its real page background through the transparent editor.
                // The temporary opaque cover uses the shared caret-contrast rule.
                ui.visuals_mut().text_cursor.stroke.color = if opaque {
                    caret_color_on(fill)
                } else if luminance(text_color) < 0.5 {
                    Color32::BLACK
                } else {
                    Color32::WHITE
                };
                if show.drafting {
                    // The selection is drawn over the document's own glyphs: keep them readable.
                    ui.visuals_mut().selection.bg_fill = ACCENT.gamma_multiply(0.28);
                    ui.visuals_mut().text_cursor.preview = false;
                }
                let id = egui::Id::new("edit-text-line-input");
                // The click that opened the paragraph puts the caret where it landed, once the
                // characters' places are known (a moment after opening) — unless the keyboard has
                // moved it or typed by then.
                let typed = ui.input(|i| {
                    i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. } | egui::Event::Text(_) | egui::Event::Paste(_)))
                });
                if typed && ed.caret_at.is_some() && show.drafting && show.map.is_none() && !show.arrived {
                    ed.caret_at = None;
                    ed.select_word = false;
                }
                if let Some(at) = ed.caret_at
                    && (show.map.is_some() || show.arrived || !show.drafting)
                {
                    ed.caret_at = None;
                    let p = xf.user_point(info, ed.page, [at[0] as f32, at[1] as f32]);
                    let cursor = measured.cursor_from_pos(p - ed.rect.min);
                    let range = if std::mem::take(&mut ed.select_word) {
                        let (a, b) = word_range(&ed.text, cursor.index.0);
                        egui::text::CCursorRange::two(egui::text::CCursor::new(a), egui::text::CCursor::new(b))
                    } else {
                        egui::text::CCursorRange::one(cursor)
                    };
                    let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                    state.cursor.set_char_range(Some(range));
                    state.store(ui.ctx(), id);
                }
                let snapshot = ed.clone();
                let show = show.clone();
                let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, wrap_width: f32| {
                    inline_galley(ui, &snapshot, xf, text.as_str(), scale, wrap_width, &show)
                };
                let output = egui::TextEdit::multiline(&mut ed.text)
                    .id(id)
                    .font(font.clone())
                    .margin(egui::Margin::ZERO)
                    .layouter(&mut layouter)
                    .text_color(text_color)
                    .frame(egui::Frame::NONE)
                    .desired_width(width)
                    .desired_rows(1)
                    .show(ui);
                done = after_text_box(ui, ed, output, keys);
            });
        },
    );
    done
}

/// The editor for turned text (and for text on a turned page): upright, in a panel next to the
/// text, while the page shows the draft turned in place (see [`TextBackground::paint_preview`]).
fn floating_editor(ctx: &egui::Context, ed: &mut LineEditor, xf: &PageXform, info: &DocInfo, viewport: Rect, keys: Keys) -> Option<bool> {
    let uq = ed.quad?;
    let quad = Quad::from_user(xf, info, ed.page, &uq);
    let bounds = quad.bounding_rect().expand(4.0);
    ed.rect = bounds;
    ed.max_width = bounds.width();
    // Typed at a readable size, whatever the text's size on screen.
    let size = (ed.look.size as f32 * quad_scale(&quad, &uq)).clamp(13.0, 26.0);
    ed.size = size;
    let scale = size / (ed.look.size.max(0.01) as f32);
    let text_color = color32(ed.look.color);
    let fill = editor_fill(text_color);
    let below = bounds.bottom() + 8.0;
    let (pos, pivot) = if below + 120.0 < viewport.bottom() {
        (Pos2::new(bounds.left(), below), egui::Align2::LEFT_TOP)
    } else {
        (Pos2::new(bounds.left(), bounds.top() - 8.0), egui::Align2::LEFT_BOTTOM)
    };
    let hint = match ed.target {
        EditTarget::Paragraph => tl!("Edit the turned text here; the page shows a live preview."),
        EditTarget::Line(_) => tl!("Edit this line of the scan here; only it is repainted."),
        EditTarget::Word { .. } => tl!("Edit this word of the scan here; only it is repainted."),
    };
    let shortcut = ctx.format_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Enter));
    let keys_hint = crate::i18n::fmt(tl!("{apply} or clicking away applies; Esc cancels."), &[("apply", &shortcut)]);
    let mut done = None;
    egui::Area::new(egui::Id::new("edit-text-line")).order(egui::Order::Foreground).pivot(pivot).fixed_pos(pos).constrain_to(viewport).show(
        ctx,
        |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(560.0);
                ui.label(egui::RichText::new(hint).small());
                ui.label(egui::RichText::new(keys_hint).small().weak());
                ui.add_space(4.0);
                let job = editor_job(ui.ctx(), ed, &ed.text, scale, f32::INFINITY, false);
                let natural = ui.fonts_mut(|f| f.layout_job(job)).size().x;
                let width = (natural + size).clamp(200.0, 540.0);
                egui::Frame::NONE.fill(fill).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
                    ui.visuals_mut().text_cursor.stroke.color = caret_color_on(fill);
                    let snapshot = ed.clone();
                    let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, wrap_width: f32| {
                        let job = editor_job(ui.ctx(), &snapshot, text.as_str(), scale, wrap_width, false);
                        ui.fonts_mut(|f| f.layout_job(job))
                    };
                    let output = egui::TextEdit::multiline(&mut ed.text)
                        .id(egui::Id::new("edit-text-line-input"))
                        .font(editor_font(&ed.look, size))
                        .margin(egui::Margin::ZERO)
                        .layouter(&mut layouter)
                        .text_color(text_color)
                        .frame(egui::Frame::NONE)
                        .desired_width(width)
                        .desired_rows(1)
                        .show(ui);
                    done = after_text_box(ui, ed, output, keys);
                });
            });
        },
    );
    done
}

/// "This page is a scan": offered where the Edit text tool clicked a page that has pictures but
/// no text. Recognize text asks the app to read that page ([`EditTextState::recognize`]); the
/// paragraph at the clicked spot opens once it is done.
pub(crate) fn scan_prompt(ctx: &egui::Context, view: &mut DocView, info: &DocInfo) {
    let Some(prompt) = view.edit_text.scan_prompt else { return };
    let Some(xf) = view.page_xform(prompt.page) else { return };
    let viewport = view.viewport_rect();
    let at = xf.user_point(info, prompt.page, [prompt.at[0] as f32, prompt.at[1] as f32]);
    if !viewport.contains(at) {
        return;
    }
    let available = !prompt.running && pdfcraft_engine::ocr::available();
    let (mut go, mut close) = (false, false);
    egui::Area::new(egui::Id::new("edit-text-scan-prompt"))
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::LEFT_TOP)
        .fixed_pos(at + egui::vec2(10.0, 10.0))
        .constrain_to(viewport)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(300.0);
                if prompt.running {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(tl!("Recognizing text…"));
                    });
                    return;
                }
                ui.label(tl!("This page is a scan. Recognize its text to edit it."));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let recognize = ui.add_enabled_ui(available, |ui| crate::widgets::pill_button(ui, tl!("Recognize text"), true)).inner;
                    go = recognize.on_disabled_hover_text(tl!(
                        "Text recognition isn't installed: its model files are missing. Reinstall PdfCraft, or set PDFCRAFT_MODELS to the folder that holds them."
                    )).clicked();
                    close = crate::widgets::pill_button(ui, tl!("Not now"), false).clicked();
                });
            });
        });
    if prompt.running {
        return;
    }
    if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        view.edit_text.scan_prompt = None;
    } else if go {
        view.edit_text.scan_prompt = Some(ScanPrompt { running: true, ..prompt });
        view.edit_text.recognize = Some((prompt.page, prompt.at));
    }
}

/// Caret colour that stays visible on a field filled with `fill`: black on light fills, white on dark ones.
pub(crate) fn caret_color_on(fill: Color32) -> Color32 {
    let luma = 299 * u32::from(fill.r()) + 587 * u32::from(fill.g()) + 114 * u32::from(fill.b());
    if luma > 127_500 { Color32::BLACK } else { Color32::WHITE }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_background_is_cached_without_editing_and_released_on_cancel() {
        let mut app = crate::PdfCraftApp::new();
        let bytes = app.session.create_from_text("Preview", "Preview text").unwrap();
        app.open_bytes("preview.pdf", None, bytes.as_ref().clone()).unwrap();
        let doc = app.session.get(app.views[0].id).unwrap();
        let block = doc.text_blocks(0).remove(0);
        let source = doc.bytes.clone();
        let generation = doc.edit_generation();
        let ed = LineEditor {
            selection: None,
            font_resource: None,
            page: 0,
            block: 0,
            text: block.text.clone(),
            original: block.text.clone(),
            rect: Rect::NOTHING,
            source_rect: block.rect.map(|v| v as f32),
            multiline: block.rows.len() > 1,
            source: None,
            fonts: BTreeMap::new(),
            overflow: false,
            max_width: 400.0,
            size: block.size as f32,
            focus: true,
            look: look_of(&block),
            look0: look_of(&block),
            extras: Extras::default(),
            extras0: Extras::default(),
            target: EditTarget::Paragraph,
            quad: None,
            scanned: false,
            caret_at: None,
            select_word: false,
        };
        let ctx = egui::Context::default();
        let mut background = TextBackground::default();
        for _ in 0..100 {
            background.prepare(&ctx, doc, Some(&ed), 1.0);
            if background.ready(0, 0) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(background.ready(0, 0));
        assert!(!background.pending());
        let texture = background.texture.as_ref().unwrap().id();
        background.prepare(&ctx, doc, Some(&ed), 1.0);
        assert_eq!(background.texture.as_ref().unwrap().id(), texture);
        assert_eq!(doc.bytes, source);
        assert_eq!(doc.edit_generation(), generation);
        assert!(!doc.dirty && doc.can_undo().is_none());
        background.prepare(&ctx, doc, None, 1.0);
        assert!(background.texture.is_none() && background.renderer.is_none());
    }

    #[test]
    fn pale_text_is_edited_on_a_dark_box() {
        // #913: white text from a coloured banner was typed onto a white box and vanished.
        for pale in [Color32::WHITE, Color32::from_rgb(0xFF, 0xFF, 0x00), Color32::from_gray(0xE0), Color32::from_rgb(0xFF, 0xA5, 0x00)] {
            assert_eq!(editor_fill(pale), DARK_EDITOR_FILL, "{pale:?}");
            assert!(contrast(pale, editor_fill(pale)) >= 4.5, "{pale:?} is readable");
        }
        // Ordinary dark or saturated text keeps the white box.
        for dark in [Color32::BLACK, Color32::from_rgb(0x1F, 0x2A, 0x6B), Color32::from_rgb(0xC0, 0x00, 0x00), Color32::from_gray(0x60)] {
            assert_eq!(editor_fill(dark), Color32::WHITE, "{dark:?}");
        }
    }

    #[test]
    fn caret_contrasts_with_its_fill() {
        assert_eq!(caret_color_on(Color32::WHITE), Color32::BLACK);
        assert_eq!(caret_color_on(Color32::from_rgb(0xFF, 0xFF, 0xF4)), Color32::BLACK);
        assert_eq!(caret_color_on(Color32::BLACK), Color32::WHITE);
        assert_eq!(caret_color_on(DARK_EDITOR_FILL), Color32::WHITE);
    }
}
