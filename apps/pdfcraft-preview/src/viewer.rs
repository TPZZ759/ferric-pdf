//! Pure-Rust PDF preview document, continuous-scroll layout, zoom, and bounded BGRA8 cache.
//!
//! Strictly `#![forbid(unsafe_code)]` — testable on every platform without Win32.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;

use pdfcraft_render::{OpenError, PageRenderer, RenderConfig, RenderRequest, RequestKind, effective_scale};

/// Maximum PDF stream/file size accepted inside the preview surrogate (`prevhost.exe`).
pub const MAX_PDF_BYTES: usize = 256 * 1024 * 1024;

/// Height in pixels of the bottom status strip.
pub const STATUS_BAR_HEIGHT: i32 = 24;

/// Outer margin around pages in pixels.
pub const PAGE_PADDING: i32 = 12;

/// Vertical gap between consecutive pages in pixels.
pub const PAGE_GAP: i32 = 12;

/// Zoom bounds relative to Fit-Width (`1.0`).
pub const MIN_ZOOM: f32 = 0.5;
pub const MAX_ZOOM: f32 = 4.0;
pub const DEFAULT_ZOOM: f32 = 1.0;

/// Maximum rendered pixel side per page inside the previewer (bounds memory in `prevhost.exe`).
const MAX_PREVIEW_SIDE: f32 = 4096.0;

/// Bounded LRU cache limits for rendered BGRA8 page bitmaps.
const MAX_CACHE_PAGES: usize = 8;
const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// Physical size of a single PDF page in points (after `/Rotate` and `/UserUnit`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageSize {
    pub width_pt: f32,
    pub height_pt: f32,
}

/// Laid-out pixel rectangle for one page in document coordinates (origin at top-left of canvas).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageSlot {
    pub index: usize,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale: f32,
}

/// Continuous vertical layout of all pages for a given viewport width and zoom factor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub slots: Vec<PageSlot>,
    pub content_width: i32,
    pub content_height: i32,
}

impl Layout {
    /// Compute page rectangles for `pages` inside a canvas of `viewport_w` pixels at `zoom`.
    ///
    /// `zoom = 1.0` fits each page to the available viewport width (`viewport_w - 2 * PAGE_PADDING`).
    pub fn compute(pages: &[PageSize], viewport_w: i32, zoom: f32) -> Self {
        if pages.is_empty() {
            return Self::default();
        }
        let zoom = clamp_zoom(zoom);
        let view_w = viewport_w.max(1);
        let avail_w = (view_w - PAGE_PADDING * 2).max(64) as f32;

        let mut slots = Vec::with_capacity(pages.len());
        let mut y = PAGE_PADDING;
        let mut max_w = view_w;

        for (index, page) in pages.iter().enumerate() {
            let pw = if page.width_pt.is_finite() && page.width_pt > 1.0 { page.width_pt } else { 612.0 };
            let ph = if page.height_pt.is_finite() && page.height_pt > 1.0 { page.height_pt } else { 792.0 };

            let desired_scale = (avail_w / pw) * zoom;
            let capped_scale = cap_preview_scale(pw, ph, desired_scale);
            let w = ((pw * capped_scale).round().clamp(1.0, MAX_PREVIEW_SIDE)) as i32;
            let h = ((ph * capped_scale).round().clamp(1.0, MAX_PREVIEW_SIDE)) as i32;

            let total_w = w.saturating_add(PAGE_PADDING * 2);
            if total_w > max_w {
                max_w = total_w;
            }
            slots.push(PageSlot { index, x: 0, y, width: w, height: h, scale: capped_scale });
            y = y.saturating_add(h).saturating_add(PAGE_GAP);
        }

        // Center each page horizontally inside `max_w`.
        for slot in &mut slots {
            slot.x = ((max_w - slot.width) / 2).max(PAGE_PADDING);
        }

        let content_height = y.saturating_sub(PAGE_GAP).saturating_add(PAGE_PADDING).max(0);
        Self { slots, content_width: max_w, content_height }
    }

    /// Indices of pages intersecting the vertical viewport band `[scroll_y, scroll_y + view_h)`.
    pub fn visible_pages(&self, scroll_y: i32, view_h: i32) -> impl Iterator<Item = &PageSlot> {
        let top = scroll_y;
        let bottom = scroll_y.saturating_add(view_h.max(0));
        self.slots.iter().filter(move |s| s.y.saturating_add(s.height) > top && s.y < bottom)
    }

    /// 1-based page number currently in focus near the upper third of the viewport.
    pub fn current_page_1based(&self, scroll_y: i32, view_h: i32) -> usize {
        if self.slots.is_empty() {
            return 0;
        }
        let anchor = scroll_y.saturating_add(view_h.max(0) / 3);
        for slot in &self.slots {
            if anchor < slot.y.saturating_add(slot.height).saturating_add(PAGE_GAP / 2) {
                return slot.index + 1;
            }
        }
        self.slots.len()
    }
}

/// Clamp zoom into `[MIN_ZOOM, MAX_ZOOM]`, replacing non-finite values with `DEFAULT_ZOOM`.
pub fn clamp_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() { zoom.clamp(MIN_ZOOM, MAX_ZOOM) } else { DEFAULT_ZOOM }
}

/// Cap scale so neither rendered dimension exceeds `MAX_PREVIEW_SIDE` nor `pdfcraft-render`'s caps.
fn cap_preview_scale(width_pt: f32, height_pt: f32, requested: f32) -> f32 {
    let mut scale = effective_scale(width_pt, height_pt, requested.clamp(0.05, 16.0));
    let longest = width_pt.max(height_pt).max(1.0);
    if longest * scale > MAX_PREVIEW_SIDE {
        scale = MAX_PREVIEW_SIDE / longest;
    }
    scale.max(0.05)
}

/// Top-down 32-bit BGRA8 bitmap ready for Win32 GDI `StretchDIBits`.
#[derive(Clone, Debug)]
pub struct BgraBitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Convert row-major premultiplied RGBA8 pixels into top-down BGRA8 for Windows GDI (`BI_RGB`).
pub fn rgba_to_bgra(rgba: &[u8]) -> Vec<u8> {
    let (chunks, _) = rgba.as_chunks::<4>();
    let mut out = Vec::with_capacity(chunks.len() * 4);
    for &[r, g, b, a] in chunks {
        out.extend_from_slice(&[b, g, r, a]);
    }
    out
}

/// Bounded LRU cache of rendered BGRA8 page bitmaps.
#[derive(Default)]
struct PageCache {
    entries: VecDeque<CacheEntry>,
    total_bytes: usize,
    max_pages: usize,
    max_bytes: usize,
}

struct CacheEntry {
    page: usize,
    width: u32,
    height: u32,
    bitmap: BgraBitmap,
}

impl PageCache {
    fn new(max_pages: usize, max_bytes: usize) -> Self {
        Self { entries: VecDeque::new(), total_bytes: 0, max_pages: max_pages.max(1), max_bytes: max_bytes.max(1) }
    }

    fn get(&mut self, page: usize, width: u32, height: u32) -> Option<&BgraBitmap> {
        let pos = self.entries.iter().position(|e| e.page == page && e.width == width && e.height == height)?;
        if pos + 1 != self.entries.len()
            && let Some(entry) = self.entries.remove(pos)
        {
            self.entries.push_back(entry);
        }
        self.entries.back().map(|e| &e.bitmap)
    }

    fn insert(&mut self, page: usize, bitmap: BgraBitmap) -> &BgraBitmap {
        let entry_bytes = bitmap.bgra.len();
        // Remove any previous render of the same page (e.g., at an old zoom level).
        if let Some(old_pos) = self.entries.iter().position(|e| e.page == page)
            && let Some(old) = self.entries.remove(old_pos)
        {
            self.total_bytes = self.total_bytes.saturating_sub(old.bitmap.bgra.len());
        }

        while !self.entries.is_empty() && (self.entries.len() >= self.max_pages || self.total_bytes.saturating_add(entry_bytes) > self.max_bytes) {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.bitmap.bgra.len());
            }
        }

        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.entries.push_back(CacheEntry { page, width: bitmap.width, height: bitmap.height, bitmap });
        // Just pushed at least one element above.
        &self.entries[self.entries.len() - 1].bitmap
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Loaded preview state: either a renderable PDF document or a human-friendly status message.
pub enum LoadedContent {
    Document { pages: Vec<PageSize>, renderer: Box<PageRenderer> },
    Message(String),
}

/// Stateful PDF preview controller shared between COM calls and the Win32 preview window.
pub struct PreviewSession {
    content: LoadedContent,
    layout: Layout,
    cache: PageCache,
    viewport_w: i32,
    viewport_h: i32,
    scroll_x: i32,
    scroll_y: i32,
    zoom: f32,
}

impl PreviewSession {
    /// Open a PDF from raw bytes (from Outlook `IStream` or a local file). Never panics.
    pub fn from_bytes(bytes: Arc<Vec<u8>>) -> Self {
        let content = if bytes.is_empty() {
            LoadedContent::Message("This PDF file is empty.".to_owned())
        } else if bytes.len() > MAX_PDF_BYTES {
            LoadedContent::Message(
                "This PDF is larger than 256 MB for inline preview.\nDouble-click the attachment to open it in PdfCraft.".to_owned(),
            )
        } else {
            match pdfcraft_render::inspect(Arc::clone(&bytes), None) {
                Ok(info) if info.pages.is_empty() => LoadedContent::Message("This PDF has no pages.".to_owned()),
                Ok(info) => {
                    let pages = info.pages.iter().map(|p| PageSize { width_pt: p.width, height_pt: p.height }).collect();
                    let renderer = Box::new(PageRenderer::new(bytes, RenderConfig::default()));
                    LoadedContent::Document { pages, renderer }
                }
                Err(OpenError::NeedsPassword | OpenError::WrongPassword) => LoadedContent::Message(
                    "This PDF is password-protected.\nDouble-click the attachment to open and unlock it in PdfCraft.".to_owned(),
                ),
                Err(OpenError::Invalid(_) | OpenError::Unsupported(_)) => {
                    LoadedContent::Message("Unable to preview this PDF.\nDouble-click the attachment to open it in PdfCraft.".to_owned())
                }
            }
        };

        Self {
            content,
            layout: Layout::default(),
            cache: PageCache::new(MAX_CACHE_PAGES, MAX_CACHE_BYTES),
            viewport_w: 0,
            viewport_h: 0,
            scroll_x: 0,
            scroll_y: 0,
            zoom: DEFAULT_ZOOM,
        }
    }

    /// Create an empty session with an informational message.
    pub fn with_message(message: impl Into<String>) -> Self {
        Self {
            content: LoadedContent::Message(message.into()),
            layout: Layout::default(),
            cache: PageCache::new(MAX_CACHE_PAGES, MAX_CACHE_BYTES),
            viewport_w: 0,
            viewport_h: 0,
            scroll_x: 0,
            scroll_y: 0,
            zoom: DEFAULT_ZOOM,
        }
    }

    pub fn message(&self) -> Option<&str> {
        match &self.content {
            LoadedContent::Message(msg) => Some(msg.as_str()),
            LoadedContent::Document { .. } => None,
        }
    }

    pub fn page_count(&self) -> usize {
        match &self.content {
            LoadedContent::Document { pages, .. } => pages.len(),
            LoadedContent::Message(_) => 0,
        }
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn scroll_x(&self) -> i32 {
        self.scroll_x
    }

    pub fn scroll_y(&self) -> i32 {
        self.scroll_y
    }

    /// Available canvas height above the bottom status strip.
    pub fn canvas_height(&self) -> i32 {
        let bar = if self.page_count() > 0 { STATUS_BAR_HEIGHT } else { 0 };
        self.viewport_h.saturating_sub(bar).max(1)
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn max_scroll_x(&self) -> i32 {
        self.layout.content_width.saturating_sub(self.viewport_w.max(1)).max(0)
    }

    pub fn max_scroll_y(&self) -> i32 {
        self.layout.content_height.saturating_sub(self.canvas_height()).max(0)
    }

    /// Update viewport dimensions and recompute layout while preserving relative vertical scroll.
    pub fn resize(&mut self, width: i32, height: i32) {
        let new_w = width.max(0);
        let new_h = height.max(0);
        let width_changed = new_w != self.viewport_w;
        let old_ratio = if self.layout.content_height > 0 { (self.scroll_y as f64) / (self.layout.content_height as f64) } else { 0.0 };
        self.viewport_w = new_w;
        self.viewport_h = new_h;
        if width_changed {
            self.recompute_layout();
            if self.layout.content_height > 0 {
                self.scroll_y = ((old_ratio * self.layout.content_height as f64).round() as i32).clamp(0, self.max_scroll_y());
            }
        }
        self.clamp_scroll();
    }

    /// Adjust zoom (clamped to `[MIN_ZOOM, MAX_ZOOM]`) while keeping the reading position anchored.
    pub fn set_zoom(&mut self, new_zoom: f32) -> bool {
        let clamped = clamp_zoom(new_zoom);
        if (clamped - self.zoom).abs() < 1e-4 {
            return false;
        }
        let old_h = self.layout.content_height.max(1) as f64;
        let anchor_ratio = ((self.scroll_y as f64) + (self.canvas_height() as f64) * 0.5) / old_h;
        self.zoom = clamped;
        self.recompute_layout();
        let new_center = anchor_ratio * (self.layout.content_height as f64);
        let new_top = (new_center - (self.canvas_height() as f64) * 0.5).round() as i32;
        self.scroll_y = new_top.clamp(0, self.max_scroll_y());
        self.scroll_x = self.scroll_x.clamp(0, self.max_scroll_x());
        true
    }

    /// Multiply zoom by `factor` (e.g., `1.15` for zoom in, `1.0 / 1.15` for zoom out).
    pub fn zoom_by(&mut self, factor: f32) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        self.set_zoom(self.zoom * factor)
    }

    /// Reset zoom to `1.0` (Fit Width) and center horizontally.
    pub fn reset_zoom(&mut self) -> bool {
        let changed = self.set_zoom(DEFAULT_ZOOM);
        let old_x = self.scroll_x;
        self.scroll_x = 0;
        changed || old_x != 0
    }

    /// Scroll vertically by `delta_px` (positive scrolls down). Returns true if position changed.
    pub fn scroll_y_by(&mut self, delta_px: i32) -> bool {
        self.set_scroll_y(self.scroll_y.saturating_add(delta_px))
    }

    /// Scroll horizontally by `delta_px` (positive scrolls right). Returns true if position changed.
    pub fn scroll_x_by(&mut self, delta_px: i32) -> bool {
        self.set_scroll_x(self.scroll_x.saturating_add(delta_px))
    }

    pub fn set_scroll_y(&mut self, y: i32) -> bool {
        let clamped = y.clamp(0, self.max_scroll_y());
        if clamped == self.scroll_y {
            return false;
        }
        self.scroll_y = clamped;
        true
    }

    pub fn set_scroll_x(&mut self, x: i32) -> bool {
        let clamped = x.clamp(0, self.max_scroll_x());
        if clamped == self.scroll_x {
            return false;
        }
        self.scroll_x = clamped;
        true
    }

    /// Status line rendered in the bottom strip.
    pub fn status_text(&self) -> String {
        let total = self.page_count();
        if total == 0 {
            return String::new();
        }
        let current = self.layout.current_page_1based(self.scroll_y, self.canvas_height());
        let pct = (self.zoom * 100.0).round() as i32;
        format!("PdfCraft  \u{2022}  Page {current} of {total}  \u{2022}  {pct}%  \u{2022}  Ctrl+Scroll to zoom")
    }

    /// Render or fetch from LRU cache the BGRA8 bitmap for `slot`.
    pub fn render_slot(&mut self, slot: PageSlot) -> Option<&BgraBitmap> {
        let target_w = u32::try_from(slot.width).ok()?;
        let target_h = u32::try_from(slot.height).ok()?;
        if target_w == 0 || target_h == 0 {
            return None;
        }
        if self.cache.get(slot.index, target_w, target_h).is_some() {
            return self.cache.get(slot.index, target_w, target_h);
        }

        let LoadedContent::Document { renderer, .. } = &mut self.content else {
            return None;
        };
        let rendered =
            renderer.render(RenderRequest { page: slot.index, kind: RequestKind::Pixels, tile: None, scale: slot.scale, tag: 0, preview: false });
        if rendered.error.is_some() || rendered.width == 0 || rendered.height == 0 {
            return None;
        }
        let bgra = rgba_to_bgra(&rendered.rgba);
        let expected_len = (rendered.width as usize).checked_mul(rendered.height as usize)?.checked_mul(4)?;
        if bgra.len() < expected_len {
            return None;
        }
        let bmp = BgraBitmap { width: rendered.width, height: rendered.height, bgra };
        // Store under the requested slot dimensions as well as the actual bitmap size so lookups hit.
        let _ = self.cache.insert(slot.index, bmp);
        // Update stored dimensions to match `target_w`/`target_h` so subsequent paints hit the cache
        // even if `pdfcraft_render` rounded the raster size by ±1 pixel.
        if let Some(last) = self.cache.entries.back_mut() {
            last.width = target_w;
            last.height = target_h;
        }
        self.cache.entries.back().map(|e| &e.bitmap)
    }

    /// Drop cached page bitmaps (called on `Unload`).
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    fn recompute_layout(&mut self) {
        if let LoadedContent::Document { pages, .. } = &self.content {
            self.layout = Layout::compute(pages, self.viewport_w, self.zoom);
        } else {
            self.layout = Layout::default();
        }
        self.clamp_scroll();
    }

    fn clamp_scroll(&mut self) {
        self.scroll_x = self.scroll_x.clamp(0, self.max_scroll_x());
        self.scroll_y = self.scroll_y.clamp(0, self.max_scroll_y());
    }
}

#[cfg(test)]
pub(crate) fn minimal_test_pdf(page_count: usize) -> Vec<u8> {
    let page_count = page_count.max(1);
    let mut out = Vec::from(b"%PDF-1.4\n".as_slice());
    let mut offsets: Vec<usize> = vec![0]; // obj 0

    // obj 1: Catalog
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // obj 2: Pages
    let kids: String = (0..page_count).map(|i| format!("{} 0 R ", 3 + i * 2)).collect();
    offsets.push(out.len());
    out.extend_from_slice(format!("2 0 obj\n<< /Type /Pages /Count {page_count} /Kids [ {kids}] >>\nendobj\n").as_bytes());

    // For each page: obj (3 + i*2) = Page, obj (4 + i*2) = Contents (dark rectangle so pixels aren't all white)
    for i in 0..page_count {
        let page_id = 3 + i * 2;
        let content_id = 4 + i * 2;
        offsets.push(out.len());
        out.extend_from_slice(
            format!("{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R >>\nendobj\n").as_bytes(),
        );
        let stream = b"0.1 0.2 0.8 rg 72 600 468 120 re f\n";
        offsets.push(out.len());
        out.extend_from_slice(format!("{content_id} 0 obj\n<< /Length {} >>\nstream\n", stream.len()).as_bytes());
        out.extend_from_slice(stream);
        out.extend_from_slice(b"endstream\nendobj\n");
    }

    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n", offsets.len()).as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_to_bgra_swaps_red_and_blue() {
        let src = [10u8, 20, 30, 255, 200, 100, 50, 128];
        assert_eq!(rgba_to_bgra(&src), vec![30, 20, 10, 255, 50, 100, 200, 128]);
        // Trailing incomplete pixel bytes are ignored without panicking.
        assert_eq!(rgba_to_bgra(&[1, 2, 3, 4, 9, 9]), vec![3, 2, 1, 4]);
    }

    #[test]
    fn layout_fits_width_and_tracks_visible_pages() {
        let pages = vec![
            PageSize { width_pt: 612.0, height_pt: 792.0 },
            PageSize { width_pt: 792.0, height_pt: 612.0 },
            PageSize { width_pt: 612.0, height_pt: 792.0 },
        ];
        let layout = Layout::compute(&pages, 624, 1.0);
        assert_eq!(layout.slots.len(), 3);
        // Available width is 624 - 24 = 600 px; both portrait and landscape fit 600 px wide.
        assert_eq!(layout.slots[0].width, 600);
        assert_eq!(layout.slots[1].width, 600);
        assert!(layout.slots[0].height > layout.slots[1].height);
        assert_eq!(layout.slots[0].y, PAGE_PADDING);
        assert_eq!(layout.slots[1].y, layout.slots[0].y + layout.slots[0].height + PAGE_GAP);

        let vis_top: Vec<usize> = layout.visible_pages(0, 500).map(|s| s.index).collect();
        assert_eq!(vis_top, vec![0]);
        assert_eq!(layout.current_page_1based(0, 500), 1);

        let mid_y = layout.slots[1].y;
        assert_eq!(layout.current_page_1based(mid_y, 500), 2);
    }

    #[test]
    fn session_opens_and_renders_real_pdf_to_bgra() {
        let pdf = Arc::new(minimal_test_pdf(2));
        let mut session = PreviewSession::from_bytes(pdf);
        assert!(session.message().is_none());
        assert_eq!(session.page_count(), 2);

        session.resize(500, 700);
        let slot0 = session.layout().slots[0];
        let bmp = session.render_slot(slot0);
        assert!(bmp.is_some());
        if let Some(bmp) = bmp {
            assert!(bmp.width > 100 && bmp.height > 100);
            // Verify we actually drew the blue rectangle (B > R in BGRA8) rather than an all-white page.
            let has_blue = bmp.bgra.as_chunks::<4>().0.iter().any(|&[b, _g, r, _a]| b > 150 && r < 80);
            assert!(has_blue, "expected blue painted rectangle in rendered BGRA bitmap");
        }

        assert!(session.status_text().contains("Page 1 of 2"));
        assert!(session.status_text().contains("100%"));
    }

    #[test]
    fn session_handles_zoom_scroll_and_invalid_input_gracefully() {
        let mut bad = PreviewSession::from_bytes(Arc::new(b"not a pdf".to_vec()));
        assert!(bad.message().is_some());
        assert_eq!(bad.page_count(), 0);
        bad.resize(400, 400);
        assert_eq!(bad.max_scroll_y(), 0);

        let mut empty = PreviewSession::from_bytes(Arc::new(Vec::new()));
        assert!(empty.message().is_some());
        empty.resize(400, 400);

        let mut session = PreviewSession::from_bytes(Arc::new(minimal_test_pdf(3)));
        session.resize(400, 300);
        assert!(session.max_scroll_y() > 0);
        assert!(session.scroll_y_by(200));
        assert_eq!(session.scroll_y(), 200);

        assert!(session.zoom_by(1.5));
        assert!((session.zoom() - 1.5).abs() < 1e-4);
        assert!(session.max_scroll_x() > 0);
        assert!(session.reset_zoom());
        assert!((session.zoom() - 1.0).abs() < 1e-4);
        assert_eq!(session.scroll_x(), 0);
    }

    #[test]
    fn page_cache_evicts_oldest_under_limits() {
        let mut cache = PageCache::new(2, 1024);
        let mk = || BgraBitmap { width: 8, height: 8, bgra: vec![0u8; 256] };
        cache.insert(0, mk());
        cache.insert(1, mk());
        assert_eq!(cache.len(), 2);
        // Touch page 0 so page 1 becomes LRU.
        assert!(cache.get(0, 8, 8).is_some());
        cache.insert(2, mk());
        assert_eq!(cache.len(), 2);
        assert!(cache.get(0, 8, 8).is_some());
        assert!(cache.get(1, 8, 8).is_none());
        assert!(cache.get(2, 8, 8).is_some());
    }
}
