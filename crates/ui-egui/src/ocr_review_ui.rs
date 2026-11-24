//! Scan & OCR ▸ Correct recognized text: the words text recognition was unsure of (Acrobat's
//! suspects), listed worst first across the whole document, with an ABBYY-style 2.5× zoomed scan
//! crop directly above the editable text field.
//!
//! The panel is a floating window over the page. It lists the suspects under a confidence you
//! choose; selecting one scrolls and zooms the page to it and shows a crisp 2.5× raster crop of
//! the original scan right above the editable text box, along with a suspect progress bar
//! (`Suspect 3 of 12`). *Accept* keeps the word as it is (it is right, recognition just wasn't
//! sure), *Correct* writes the typed text into the invisible text layer in the word's place (the
//! picture already shows the right word), optionally painting it into the scan as well. Both are
//! one undo step, and both move on to the next suspect. `Enter` accepts or corrects & moves on,
//! `Tab` moves to the next suspect, and `Shift+Tab` moves to the previous suspect.
//!
//! "Show suspects" (Edit panel) underlines the same words on the page.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use egui::{Align, Align2, Color32, CornerRadius, Key, Layout, Rect, Sense, Stroke, pos2, vec2};
use pdfcraft_engine::{DocId, Document, Edit, RecognizedWord};

use crate::canvas::{PT, PageXform};
use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, icons, widgets};

/// Recognition's own threshold for a doubtful word (Scan & OCR counts these in its summary).
pub const DEFAULT_THRESHOLD: f32 = pdfcraft_engine::ocr::LOW_CONFIDENCE;

/// Target optical magnification of the ABBYY-style zoomed raster crop around the suspect word.
pub const SUSPECT_ZOOM: f32 = 2.5;

/// Pages read for suspects per frame while the list fills.
const PAGES_PER_FRAME: usize = 3;
/// The list shows at most this many rows at a time.
const LIST_ROWS: usize = 5;
const ROW_HEIGHT: f32 = 26.0;
const WIDTH: f32 = 348.0;
/// The zoomed scan strip directly above the editable text box.
const CROP_SIZE: egui::Vec2 = vec2(WIDTH, 104.0);

/// A page and a box on it (user space).
pub type Spot = (usize, [f64; 4]);

/// The mark under a suspected word.
const MARK: Color32 = Color32::from_rgb(0xE8, 0x7A, 0x00);

/// Computed view-space crop rectangle and raster render scale for the zoomed suspect strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CropGeometry {
    /// Clamped view-space area `[x0, y0, x1, y1]` (points, y down) rendered from the page.
    pub view_area: [f32; 4],
    /// Pixel render scale passed to `pdfcraft_render::PageRenderer`.
    pub render_scale: f32,
    /// Actual screen magnification achieved (normally [`SUSPECT_ZOOM`] = `2.5×`, gracefully
    /// reduced only when a very large word/heading needs wider context to fit inside the strip).
    pub effective_zoom: f32,
}

/// Compute a crisp `zoom`× view-space raster crop centred on `word_box` and clamped to `page_size`.
pub fn compute_zoomed_crop(word_box: [f32; 4], page_size: [f32; 2], strip_size: egui::Vec2, zoom: f32, pixels_per_point: f32) -> CropGeometry {
    let pw = page_size[0].max(1.0);
    let ph = page_size[1].max(1.0);
    let sw = strip_size.x.max(1.0);
    let sh = strip_size.y.max(1.0);
    let aspect = sw / sh;
    let target_zoom = if zoom.is_finite() && zoom > 0.1 { zoom } else { SUSPECT_ZOOM };
    let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.0 { pixels_per_point.max(1.0) } else { 1.0 };

    let x0 = word_box[0].min(word_box[2]);
    let y0 = word_box[1].min(word_box[3]);
    let x1 = word_box[0].max(word_box[2]);
    let y1 = word_box[1].max(word_box[3]);
    let ww = (x1 - x0).max(1.0);
    let wh = (y1 - y0).max(1.0);

    // At 1.0× screen zoom, 1 PDF point = PT logical pixels; at `target_zoom`× it is `target_zoom * PT`.
    let px_per_pt = target_zoom * PT;
    let base_w = sw / px_per_pt;

    // Ensure the full suspect word plus comfortable context around it stays inside the crop.
    let need_w = ww * 1.35 + 8.0;
    let need_h = wh * 1.9 + 6.0;
    let mut w = base_w.max(need_w).max(need_h * aspect);
    let mut h = w / aspect;
    if h < need_h {
        h = need_h;
        w = h * aspect;
    }
    w = w.min(pw);
    h = h.min(ph);

    // Centre on the suspect word and shift cleanly inside page boundaries without shrinking.
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let ax0 = (cx - w * 0.5).clamp(0.0, (pw - w).max(0.0));
    let ay0 = (cy - h * 0.5).clamp(0.0, (ph - h).max(0.0));
    let ax1 = (ax0 + w).min(pw);
    let ay1 = (ay0 + h).min(ph);

    let aw = (ax1 - ax0).max(1.0);
    let ah = (ay1 - ay0).max(1.0);
    let render_scale = ((sw * ppp) / aw).min((sh * ppp) / ah).clamp(0.25, 24.0);
    let effective_zoom = (render_scale / (ppp * PT)).max(0.1);

    CropGeometry { view_area: [ax0, ay0, ax1, ay1], render_scale, effective_zoom }
}

/// Progress snapshot displayed in the suspect strip header (`Suspect 3 of 12`).
#[derive(Clone, Debug, PartialEq)]
pub struct SuspectProgress {
    /// 1-based index of the active suspect (`0` when the list is empty).
    pub current: usize,
    /// Remaining suspects in the active list.
    pub total: usize,
    /// Number of suspects accepted or corrected during this review session.
    pub resolved: usize,
    /// Normalized fill fraction (`0.0..=1.0`) for the progress bar.
    pub fraction: f32,
    /// Primary readout text (e.g. `"Suspect 3 of 12"`).
    pub label: String,
}

/// Keyboard navigation intent inside the OCR suspect editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewKeyAction {
    AcceptOrCorrect,
    NextSuspect,
    PrevSuspect,
}

/// Classify `Enter`, `Tab`, and `Shift+Tab` inside the OCR review text field.
pub fn classify_review_key(enter: bool, tab: bool, shift: bool) -> Option<ReviewKeyAction> {
    if enter {
        Some(ReviewKeyAction::AcceptOrCorrect)
    } else if tab && shift {
        Some(ReviewKeyAction::PrevSuspect)
    } else if tab {
        Some(ReviewKeyAction::NextSuspect)
    } else {
        None
    }
}

/// The doubtful words of each page that has been read, valid for one state of the document.
/// Edit mode's underlines and the review window read the same cache.
#[derive(Default)]
pub struct SuspectCache {
    pages: HashMap<usize, (u64, Arc<Vec<RecognizedWord>>)>,
}

impl SuspectCache {
    /// Every recognised word of `page` that isn't sure (confidence under 1), worst first.
    pub fn page(&mut self, doc: &Document, page: usize) -> Arc<Vec<RecognizedWord>> {
        let generation = doc.edit_generation();
        if let Some((g, words)) = self.pages.get(&page)
            && *g == generation
        {
            return words.clone();
        }
        let words = Arc::new(doc.ocr_suspects(page, 1.0).unwrap_or_default());
        self.pages.insert(page, (generation, words.clone()));
        words
    }

    fn is_current(&self, doc: &Document, page: usize) -> bool {
        self.pages.get(&page).is_some_and(|(g, _)| *g == doc.edit_generation())
    }

    /// An edit of `changed` pages made the document go from `old` to `new`: the other pages'
    /// words are what they were.
    fn carry_over(&mut self, old: u64, new: u64, changed: &[usize]) {
        for (page, (g, _)) in &mut self.pages {
            if *g == old && !changed.contains(page) {
                *g = new;
            }
        }
        self.pages.retain(|page, _| !changed.contains(page));
    }
}

#[derive(Clone)]
struct Item {
    page: usize,
    word: RecognizedWord,
}

/// The zoomed scan crop of the selected word.
struct Crop {
    /// What it shows: page, word, and the document state it was drawn from.
    key: (usize, usize, u64),
    texture: egui::TextureHandle,
    /// The word's box inside the picture, in 0..1 of its width and height.
    word: Rect,
    /// Effective optical zoom shown on the badge (e.g. `2.5`).
    effective_zoom: f32,
}

/// The Correct recognized text window.
pub struct OcrReview {
    doc: DocId,
    /// The window is showing (it keeps the choices below while closed).
    open: bool,
    /// Words read with less confidence than this are listed.
    pub threshold: f32,
    generation: u64,
    /// Pages from the first up to this one have been read for suspects.
    scanned: usize,
    list: Vec<Item>,
    list_key: Option<(u64, usize, u32)>,
    /// Where in the list the selection last was, to land on the next word when it goes.
    cursor: usize,
    /// Number of suspects accepted or corrected in this review session.
    resolved_count: usize,
    /// The selected suspect: its page and its place among the page's recognised words.
    pub selected: Option<(usize, usize)>,
    /// The text field, and what it was filled with.
    pub text: String,
    original: String,
    /// Also paint a corrected word into the scan.
    pub repaint: bool,
    focus: bool,
    reveal: bool,
    crop: Option<Crop>,
}

impl OcrReview {
    fn new(doc: DocId, threshold: f32, repaint: bool) -> Self {
        OcrReview {
            doc,
            open: true,
            threshold,
            generation: u64::MAX,
            scanned: 0,
            list: Vec::new(),
            list_key: None,
            cursor: 0,
            resolved_count: 0,
            selected: None,
            text: String::new(),
            original: String::new(),
            repaint,
            focus: false,
            reveal: false,
            crop: None,
        }
    }

    /// Whether the window is showing.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The selected suspect's page and box (user space), to outline on the page.
    pub fn highlight(&self) -> Option<Spot> {
        let (page, index) = self.selected?;
        self.list.iter().find(|i| i.page == page && i.word.index == index).map(|i| (i.page, i.word.rect))
    }

    /// How many suspects are listed.
    pub fn count(&self) -> usize {
        self.list.len()
    }

    /// Current suspect index, total remaining, resolved count, and progress bar readout.
    pub fn progress(&self) -> SuspectProgress {
        let total = self.list.len();
        let current = if total == 0 { 0 } else { self.position().map_or(1, |p| p + 1) };
        let fraction = if total == 0 { 1.0 } else { (current as f32 / total as f32).clamp(0.0, 1.0) };
        let label = if total == 0 { "All suspects reviewed".to_owned() } else { format!("Suspect {current} of {total}") };
        SuspectProgress { current, total, resolved: self.resolved_count, fraction, label }
    }

    /// The listed suspects' texts, worst first (tests).
    pub fn listed(&self) -> Vec<String> {
        self.list.iter().map(|i| i.word.text.clone()).collect()
    }

    /// Whether every page has been read.
    pub fn done(&self, pages: usize) -> bool {
        self.scanned >= pages
    }

    fn position(&self) -> Option<usize> {
        let (page, index) = self.selected?;
        self.list.iter().position(|i| i.page == page && i.word.index == index)
    }

    /// Select the suspect at `pos` in the list: its text fills the field, the page scrolls to it.
    fn select(&mut self, pos: usize) {
        let Some(item) = self.list.get(pos) else {
            self.selected = None;
            return;
        };
        self.cursor = pos;
        self.selected = Some((item.page, item.word.index));
        self.text = item.word.text.clone();
        self.original = item.word.text.clone();
        self.focus = true;
        self.reveal = true;
    }

    /// Read more pages, and keep the list and the selection in step with the document.
    fn refresh(&mut self, doc: &Document, cache: &mut SuspectCache, ctx: &egui::Context) {
        let generation = doc.edit_generation();
        if generation != self.generation {
            self.generation = generation;
            self.scanned = 0;
            self.list_key = None;
        }
        let pages = doc.info.pages.len();
        let mut budget = PAGES_PER_FRAME;
        while self.scanned < pages && budget > 0 {
            if !cache.is_current(doc, self.scanned) {
                budget -= 1;
            }
            cache.page(doc, self.scanned);
            self.scanned += 1;
        }
        if self.scanned < pages {
            ctx.request_repaint();
        }
        let key = (generation, self.scanned, self.threshold.to_bits());
        if self.list_key == Some(key) {
            return;
        }
        self.list_key = Some(key);
        let mut list: Vec<Item> = Vec::new();
        for page in 0..self.scanned {
            list.extend(cache.page(doc, page).iter().filter(|w| w.confidence < self.threshold).map(|w| Item { page, word: w.clone() }));
        }
        // Worst first; equally unsure words in page order.
        list.sort_by(|a, b| a.word.confidence.total_cmp(&b.word.confidence).then(a.page.cmp(&b.page)).then(a.word.index.cmp(&b.word.index)));
        self.list = list;
        if self.position().is_some() {
            return;
        }
        // The selected word is gone (or nothing was selected yet). While the pages are being read
        // again the selection waits; then it lands where it was in the list.
        if self.list.is_empty() {
            if self.done(pages) {
                self.selected = None;
                self.text.clear();
                self.original.clear();
            }
        } else if self.selected.is_none() || self.done(pages) {
            self.select(self.cursor.min(self.list.len().saturating_sub(1)));
        }
    }

    fn step(&mut self, forward: bool) {
        let n = self.list.len();
        if n == 0 {
            return;
        }
        let at = self.position().unwrap_or(self.cursor.min(n - 1));
        let next = if forward { (at + 1) % n } else { (at + n - 1) % n };
        self.select(next);
    }

    /// The edit a button makes for the selected word: accepting it, or (once its text was
    /// changed) correcting it.
    fn edit(&self, accept: bool) -> Option<Edit> {
        let (page, index) = self.selected?;
        if accept {
            return Some(Edit::AcceptOcrWords { page, words: vec![index] });
        }
        if self.text.trim().is_empty() || self.text == self.original {
            return None;
        }
        Some(Edit::CorrectOcrWord { page, index, was: Some(self.original.clone()), text: self.text.clone(), repaint: self.repaint })
    }
}

/// What a frame of the window asks for.
enum Action {
    Select(usize),
    Accept,
    Correct,
    Step(bool),
    AcceptAll,
    Close,
}

/// The 2.5× zoomed scan around a suspect, rendered directly from the document's pixels.
fn crop_of(ctx: &egui::Context, doc: &Document, page: usize, word: &RecognizedWord) -> Option<Crop> {
    let info = doc.info.pages.get(page)?;
    let [x0, y0, x1, y1] = word.rect;
    let (u, v) = (info.user_to_view(x0 as f32, y0 as f32), info.user_to_view(x1 as f32, y1 as f32));
    let wb = [u[0].min(v[0]), u[1].min(v[1]), u[0].max(v[0]), u[1].max(v[1])];
    let geom = compute_zoomed_crop(wb, [info.width, info.height], CROP_SIZE, SUSPECT_ZOOM, ctx.pixels_per_point());
    let area = geom.view_area;
    let (aw, ah) = ((area[2] - area[0]).max(1.0), (area[3] - area[1]).max(1.0));
    let scale = geom.render_scale;
    let tile = pdfcraft_render::Tile {
        x: (area[0] * scale).floor().max(0.0) as u32,
        y: (area[1] * scale).floor().max(0.0) as u32,
        w: (aw * scale).ceil().max(1.0) as u32,
        h: (ah * scale).ceil().max(1.0) as u32,
    };
    if u64::from(tile.w) * u64::from(tile.h) > 16_000_000 {
        return None;
    }
    let config = pdfcraft_render::RenderConfig { password: doc.password.as_deref().map(std::sync::Arc::from), ..Default::default() };
    let mut r = pdfcraft_render::PageRenderer::new(doc.bytes.clone(), config);
    let out = r.render(pdfcraft_render::RenderRequest {
        page,
        kind: pdfcraft_render::RequestKind::Pixels,
        tile: Some(tile),
        scale,
        tag: 0,
        preview: false,
    });
    if out.error.is_some() || out.width == 0 || out.height == 0 {
        return None;
    }
    let img = egui::ColorImage::from_rgba_premultiplied([out.width as usize, out.height as usize], &out.rgba);
    let texture = ctx.load_texture("ocr-review-crop", img, egui::TextureOptions::LINEAR);
    // The picture is the tile; compute where the exact word sits inside it.
    let (tw, th) = (out.width as f32 / scale, out.height as f32 / scale);
    let (ox, oy) = (tile.x as f32 / scale, tile.y as f32 / scale);
    let word_in = Rect::from_min_max(
        pos2(((wb[0] - ox) / tw).clamp(0.0, 1.0), ((wb[1] - oy) / th).clamp(0.0, 1.0)),
        pos2(((wb[2] - ox) / tw).clamp(0.0, 1.0), ((wb[3] - oy) / th).clamp(0.0, 1.0)),
    );
    Some(Crop { key: (page, word.index, doc.edit_generation()), texture, word: word_in, effective_zoom: geom.effective_zoom })
}

impl PdfCraftApp {
    /// Edit ▸ Correct recognized text… (and the Scan & OCR tool): open the review window.
    pub fn open_ocr_review(&mut self) {
        let Some((_, id)) = self.active_ids() else { return };
        let (threshold, repaint) = self.ocr_review.as_ref().map_or((DEFAULT_THRESHOLD, false), |r| (r.threshold, r.repaint));
        self.ocr_review = Some(OcrReview::new(id, threshold, repaint));
    }

    /// Close the review window (its choices are kept for the next time).
    pub fn close_ocr_review(&mut self) {
        if let Some(r) = self.ocr_review.as_mut() {
            r.open = false;
        }
    }
}

/// The window, drawn over the page every frame it is open.
pub(crate) fn show(app: &mut PdfCraftApp, ctx: &egui::Context) {
    let Some(mut st) = app.ocr_review.take() else { return };
    let active = app.active_ids().filter(|_| st.open);
    let Some((vi, id)) = active else {
        // Closed, or no document to review.
        app.ocr_review = Some(st);
        return;
    };
    if st.doc != id {
        st = OcrReview::new(id, st.threshold, st.repaint);
    }
    let t = Tokens::get(ctx);
    let mut action: Option<Action> = None;
    {
        let Some(doc) = app.session.get(id) else { return };
        let Some(view) = app.views.get_mut(vi) else { return };
        st.refresh(doc, &mut view.suspects, ctx);
        let pages = doc.info.pages.len();
        if std::mem::take(&mut st.reveal)
            && let Some(item) = st.position().and_then(|p| st.list.get(p))
        {
            view.reveal_user_rect(item.page, item.word.rect, &doc.info);
        }
        // The 2.5× zoomed scan crop of the selected word.
        let wanted = st.position().and_then(|p| st.list.get(p)).map(|i| (i.page, i.word.index, doc.edit_generation()));
        if wanted != st.crop.as_ref().map(|c| c.key) {
            st.crop = st.position().and_then(|p| st.list.get(p)).and_then(|i| crop_of(ctx, doc, i.page, &i.word));
        }
        let frame = egui::Frame::new()
            .fill(t.card)
            .stroke(Stroke::new(1.0, t.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::symmetric(14, 12))
            .shadow(ctx.global_style().visuals.window_shadow);
        egui::Window::new(tl!("Correct recognized text"))
            .id(egui::Id::new("ocr-review-window"))
            .anchor(Align2::RIGHT_TOP, vec2(-64.0, 96.0))
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .frame(frame)
            .fixed_size(vec2(WIDTH, 0.0))
            .show(ctx, |ui| {
                widgets::begin_dialog(ui);
                ui.set_width(WIDTH);
                body(ui, &t, &mut st, doc, pages, &mut action);
            });
    }
    if matches!(action, Some(Action::Close)) {
        st.open = false;
    } else if let Some(a) = action {
        run(app, &mut st, vi, id, a);
    }
    app.ocr_review = Some(st);
}

fn body(ui: &mut egui::Ui, t: &Tokens, st: &mut OcrReview, doc: &Document, pages: usize, action: &mut Option<Action>) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(tl!("Correct recognized text")).font(theme::semibold(15.5)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if icons::button(ui, "x", 26.0, false, tl!("Close")).clicked() {
                *action = Some(Action::Close);
            }
        });
    });
    ui.add_space(6.0);
    // How doubtful a word has to be to be listed.
    let pct = (st.threshold * 100.0).round() as i32;
    let label = ui.label(egui::RichText::new(crate::i18n::fmt(tl!("Confidence below {pct}%"), &[("pct", &pct.to_string())])).color(t.text_muted));
    let mut value = pct as f32;
    let slider = ui
        .scope(|ui| {
            ui.spacing_mut().slider_width = WIDTH - 8.0;
            ui.add(egui::Slider::new(&mut value, 1.0..=100.0).show_value(false).step_by(1.0).trailing_fill(true))
        })
        .inner
        .labelled_by(label.id);
    if slider.changed() {
        st.threshold = value / 100.0;
    }
    ui.add_space(4.0);

    // Suspect progress bar & status header ("Suspect 3 of 12").
    let prog = st.progress();
    if st.done(pages) && prog.total > 0 {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(&prog.label).font(theme::semibold(12.5)).color(t.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(item) = st.position().and_then(|p| st.list.get(p)) {
                    let conf = (item.word.confidence * 100.0).round() as i32;
                    ui.label(egui::RichText::new(format!("{conf}% confidence")).font(theme::regular(11.5)).color(MARK));
                }
                if prog.resolved > 0 {
                    ui.label(egui::RichText::new(format!("{} reviewed ·", prog.resolved)).font(theme::regular(11.5)).color(t.text_muted));
                }
            });
        });
        let (bar_rect, _) = ui.allocate_exact_size(vec2(WIDTH, 6.0), Sense::hover());
        ui.painter().rect_filled(bar_rect, CornerRadius::same(3), t.hover);
        let fill_w = (bar_rect.width() * prog.fraction).max(6.0).min(bar_rect.width());
        let fill_rect = Rect::from_min_size(bar_rect.min, vec2(fill_w, bar_rect.height()));
        ui.painter().rect_filled(fill_rect, CornerRadius::same(3), t.accent);
    } else {
        let status = if st.done(pages) {
            crate::i18n::fmt(tl!("Suspects: {n}"), &[("n", &st.count().to_string())])
        } else {
            crate::i18n::fmt(tl!("Checking page {done} of {total}…"), &[("done", &(st.scanned + 1).to_string()), ("total", &pages.to_string())])
        };
        ui.label(egui::RichText::new(status).font(theme::semibold(12.5)));
    }

    ui.add_space(6.0);
    list(ui, t, st, doc, action);
    if st.selected.is_some() {
        ui.add_space(8.0);
        detail(ui, t, st, action);
    } else if st.done(pages) {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(tl!("No suspects below this confidence")).color(t.text_muted));
    }
}

fn list(ui: &mut egui::Ui, t: &Tokens, st: &OcrReview, doc: &Document, action: &mut Option<Action>) {
    if st.list.is_empty() {
        return;
    }
    let selected = st.position();
    egui::Frame::new().stroke(Stroke::new(1.0, t.divider)).corner_radius(CornerRadius::same(6)).show(ui, |ui| {
        ui.set_width(WIDTH - 2.0);
        egui::ScrollArea::vertical().max_height(ROW_HEIGHT * LIST_ROWS as f32).auto_shrink([false, true]).show_rows(
            ui,
            ROW_HEIGHT,
            st.list.len(),
            |ui, rows| {
                for k in rows {
                    let Some(item) = st.list.get(k) else { continue };
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
                    let word = item.word.text.as_str();
                    let on = selected == Some(k);
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, word));
                    let fill = if on {
                        t.selected
                    } else if resp.hovered() {
                        t.hover
                    } else {
                        Color32::TRANSPARENT
                    };
                    ui.painter().rect_filled(rect, CornerRadius::same(4), fill);
                    let page = doc.info.pages.get(item.page).map_or_else(|| (item.page + 1).to_string(), |p| p.label.clone());
                    let page = crate::i18n::fmt(tl!("Page {label}"), &[("label", &page)]);
                    let right = format!("{page}   {}%", (item.word.confidence * 100.0).round() as i32);
                    let font = theme::regular(12.0);
                    let right_w = widgets::text_width(ui, &right, &font);
                    ui.painter().text(rect.right_center() - vec2(8.0, 0.0), Align2::RIGHT_CENTER, &right, font, t.text_muted);
                    widgets::paint_left(
                        ui,
                        rect.left_center() + vec2(8.0, 0.0),
                        word,
                        theme::medium(13.0),
                        t.text,
                        (rect.width() - right_w - 24.0).max(20.0),
                    );
                    if theme::hand(resp).clicked() {
                        *action = Some(Action::Select(k));
                    }
                }
            },
        );
    });
}

fn detail(ui: &mut egui::Ui, t: &Tokens, st: &mut OcrReview, action: &mut Option<Action>) {
    // ABBYY-style crisp 2.5× zoomed raster crop directly above the editable text box.
    let (area, _) = ui.allocate_exact_size(CROP_SIZE, Sense::hover());
    ui.painter().rect(area, CornerRadius::same(6), Color32::WHITE, Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
    match &st.crop {
        Some(c) => {
            let inner = area.shrink(1.0);
            let s = c.texture.size_vec2();
            let k = (inner.width() / s.x).min(inner.height() / s.y);
            let fit = Rect::from_center_size(inner.center(), s * k);
            let clipped = ui.painter().with_clip_rect(inner);
            clipped.image(c.texture.id(), fit, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            let w = Rect::from_min_max(fit.min + c.word.min.to_vec2() * fit.size(), fit.min + c.word.max.to_vec2() * fit.size()).expand(2.5);
            clipped.rect_filled(w, CornerRadius::same(3), MARK.gamma_multiply(0.11));
            clipped.rect_stroke(w, CornerRadius::same(3), Stroke::new(1.75, MARK), egui::StrokeKind::Outside);

            // Subtle corner magnification badge ("2.5×").
            let badge_text = format!("{:.1}×", c.effective_zoom);
            let badge_font = theme::semibold(10.5);
            let bw = widgets::text_width(ui, &badge_text, &badge_font) + 12.0;
            let badge = Rect::from_min_size(pos2(area.right() - bw - 6.0, area.top() + 6.0), vec2(bw, 18.0));
            ui.painter().rect_filled(badge, CornerRadius::same(9), Color32::from_black_alpha(168));
            ui.painter().text(badge.center(), Align2::CENTER_CENTER, badge_text, badge_font, Color32::WHITE);
        }
        None => {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, tl!("No preview"), theme::regular(13.0), t.text_faint);
        }
    }

    // Editable text box positioned directly underneath the 2.5× scan strip for zero-eye-travel verification.
    ui.add_space(4.0);
    let field = egui::Id::new("ocr-review-field");
    let resp = ui.add(widgets::line(&mut st.text).id(field).desired_width(f32::INFINITY).lock_focus(true));
    if std::mem::take(&mut st.focus) {
        resp.request_focus();
        // Typing replaces the recognised text unless the caret is moved first.
        if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), field) {
            let n = st.text.chars().count();
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(n))));
            state.store(ui.ctx(), field);
        }
    }
    let typed = st.text != st.original && !st.text.trim().is_empty();
    // Enter accepts or corrects & moves on; Tab moves to the next suspect; Shift+Tab moves back.
    if resp.has_focus() || resp.lost_focus() {
        let (enter, tab, shift) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Tab), i.modifiers.shift));
        match classify_review_key(enter, tab, shift) {
            Some(ReviewKeyAction::AcceptOrCorrect) => {
                *action = Some(if typed { Action::Correct } else { Action::Accept });
                st.focus = true;
            }
            Some(ReviewKeyAction::NextSuspect) => {
                *action = Some(Action::Step(true));
                st.focus = true;
            }
            Some(ReviewKeyAction::PrevSuspect) => {
                *action = Some(Action::Step(false));
                st.focus = true;
            }
            None => {}
        }
    }

    ui.add_space(4.0);
    let tip = tl!("Draw the corrected word into the scan too. Leave this off when the picture already shows the right word.");
    ui.add(widgets::checkbox(&mut st.repaint, tl!("Also repaint the scan"))).on_hover_text(tip);
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if icons::button(ui, "chevron-left", 28.0, false, tl!("Previous suspect")).clicked() {
            *action = Some(Action::Step(false));
        }
        if icons::button(ui, "chevron-right", 28.0, false, tl!("Next suspect")).clicked() {
            *action = Some(Action::Step(true));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add_enabled_ui(typed, |ui| widgets::pill_button(ui, tl!("Correct"), typed)).inner.clicked() {
                *action = Some(Action::Correct);
            }
            if widgets::pill_button(ui, tl!("Accept"), !typed).clicked() {
                *action = Some(Action::Accept);
            }
            if widgets::pill_button(ui, tl!("Accept all"), false).clicked() {
                *action = Some(Action::AcceptAll);
            }
        });
    });
    ui.add_space(4.0);
    let enter_hint = if typed { "Enter: Correct & Next" } else { "Enter: Accept & Next" };
    ui.label(egui::RichText::new(format!("{enter_hint}  ·  Tab: Next  ·  Shift+Tab: Previous")).font(theme::regular(11.0)).color(t.text_faint));
}

/// Carry out what the window asked for.
fn run(app: &mut PdfCraftApp, st: &mut OcrReview, vi: usize, id: DocId, action: Action) {
    let resolved_delta = match action {
        Action::Accept | Action::Correct => 1,
        Action::AcceptAll => st.list.len(),
        _ => 0,
    };
    let edit = match action {
        Action::Select(pos) => {
            st.select(pos);
            return;
        }
        Action::Step(forward) => {
            st.step(forward);
            return;
        }
        Action::Close => return,
        Action::Accept => st.edit(true),
        Action::Correct => st.edit(false),
        Action::AcceptAll => {
            // Everything listed, page by page, as one step.
            let mut by_page: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
            for item in &st.list {
                by_page.entry(item.page).or_default().push(item.word.index);
            }
            let edits: Vec<Edit> = by_page.into_iter().map(|(page, words)| Edit::AcceptOcrWords { page, words }).collect();
            match edits.len() {
                0 => None,
                1 => edits.into_iter().next(),
                _ => Some(Edit::Batch { label: tl!("Accept recognized text").to_string(), edits }),
            }
        }
    };
    let Some(edit) = edit else { return };
    let changed: Vec<usize> = match &edit {
        Edit::AcceptOcrWords { page, .. } | Edit::CorrectOcrWord { page, .. } => vec![*page],
        Edit::Batch { edits, .. } => edits
            .iter()
            .filter_map(|e| match e {
                Edit::AcceptOcrWords { page, .. } => Some(*page),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let old = app.session.get(id).map_or(0, |d| d.edit_generation());
    if app.apply_edit(edit) {
        let new = app.session.get(id).map_or(0, |d| d.edit_generation());
        if let Some(view) = app.views.get_mut(vi) {
            view.suspects.carry_over(old, new, &changed);
        }
        // The other pages were not touched: only the edited ones are read again.
        if let (Some(view), Some(doc)) = (app.views.get_mut(vi), app.session.get(id)) {
            for p in &changed {
                view.suspects.page(doc, *p);
            }
        }
        st.resolved_count = st.resolved_count.saturating_add(resolved_delta);
        st.generation = new;
        st.list_key = None;
        st.crop = None;
        st.selected = None;
        st.focus = true;
    }
}

/// Underline the suspected words of `page` (and outline the selected one) on the page.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_marks(
    painter: &egui::Painter,
    xf: &PageXform,
    doc: &Document,
    page: usize,
    cache: &mut SuspectCache,
    below: f32,
    selected: Option<Spot>,
) {
    let info = &doc.info;
    if info.pages.get(page).is_none() {
        return;
    }
    let rect = |r: [f64; 4]| xf.user_rect(info, page, r.map(|v| v as f32));
    for w in cache.page(doc, page).iter().filter(|w| w.confidence < below) {
        let r = rect(w.rect);
        if !r.is_finite() {
            continue;
        }
        painter.rect_filled(r, CornerRadius::same(2), MARK.gamma_multiply(0.10));
        let y = r.bottom() - 0.5;
        painter.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(1.5, MARK));
    }
    if let Some((p, r)) = selected
        && p == page
    {
        let r = rect(r).expand(2.0);
        if r.is_finite() {
            painter.rect_stroke(r, CornerRadius::same(3), Stroke::new(2.0, MARK), egui::StrokeKind::Outside);
        }
    }
}

/// The Edit panel's "Show suspects" switch.
pub(crate) fn show_suspects_toggle(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) {
    let tip = tl!("Underline recognized words that text recognition was unsure of");
    ui.add(widgets::checkbox(&mut app.show_suspects, tl!("Show suspects"))).on_hover_text(tip);
    let _ = t;
}

/// The suspects to mark on `view`'s pages, if any are shown: the threshold and the selected word.
pub(crate) fn marks_for(app: &PdfCraftApp, editing: bool) -> Option<(f32, Option<Spot>)> {
    let review = app.ocr_review.as_ref().filter(|r| r.open);
    (review.is_some() || (app.show_suspects && editing))
        .then(|| (review.map_or(DEFAULT_THRESHOLD, |r| r.threshold), review.and_then(OcrReview::highlight)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoomed_crop_hits_2_5x_magnification_and_clamps_to_page_edges() {
        // Normal 12pt word near centre of a US Letter page.
        let g = compute_zoomed_crop([200.0, 300.0, 250.0, 312.0], [612.0, 792.0], CROP_SIZE, SUSPECT_ZOOM, 1.0);
        assert!((g.effective_zoom - 2.5).abs() < 0.05, "expected ~2.5x zoom, got {}", g.effective_zoom);
        assert!(g.view_area[0] <= 200.0 && g.view_area[2] >= 250.0);
        assert!(g.view_area[1] <= 300.0 && g.view_area[3] >= 312.0);

        // Word flush against the top-left corner still clamps cleanly inside [0..page].
        let corner = compute_zoomed_crop([2.0, 2.0, 36.0, 14.0], [612.0, 792.0], CROP_SIZE, SUSPECT_ZOOM, 2.0);
        assert!(corner.view_area[0] >= 0.0 && corner.view_area[1] >= 0.0);
        assert!(corner.view_area[2] <= 612.0 && corner.view_area[3] <= 792.0);
        assert!((corner.effective_zoom - 2.5).abs() < 0.05);

        // Very wide heading scales out smoothly so the entire word remains visible.
        let wide = compute_zoomed_crop([50.0, 100.0, 450.0, 130.0], [612.0, 792.0], CROP_SIZE, SUSPECT_ZOOM, 1.0);
        assert!(wide.view_area[0] <= 50.0 && wide.view_area[2] >= 450.0);
        assert!(wide.effective_zoom < 2.5 && wide.effective_zoom > 0.2);
    }

    #[test]
    fn keyboard_classification_maps_enter_tab_and_shift_tab() {
        assert_eq!(classify_review_key(true, false, false), Some(ReviewKeyAction::AcceptOrCorrect));
        assert_eq!(classify_review_key(false, true, false), Some(ReviewKeyAction::NextSuspect));
        assert_eq!(classify_review_key(false, true, true), Some(ReviewKeyAction::PrevSuspect));
        assert_eq!(classify_review_key(false, false, false), None);
    }

    #[test]
    fn suspect_progress_reports_index_fraction_and_label() {
        let mut r = OcrReview::new(DocId(1), DEFAULT_THRESHOLD, false);
        let mk = |idx: usize, text: &str| Item {
            page: 0,
            word: RecognizedWord { index: idx, text: text.into(), confidence: 0.4, rect: [10.0, 10.0, 40.0, 22.0] },
        };
        r.list = vec![mk(0, "a"), mk(1, "b"), mk(2, "c"), mk(3, "d")];
        r.select(2);

        let p = r.progress();
        assert_eq!(p.current, 3);
        assert_eq!(p.total, 4);
        assert_eq!(p.label, "Suspect 3 of 4");
        assert!((p.fraction - 0.75).abs() < 1e-4);

        r.step(true);
        assert_eq!(r.progress().label, "Suspect 4 of 4");
        r.step(false);
        assert_eq!(r.progress().label, "Suspect 3 of 4");
    }
}
