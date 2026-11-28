//! Pure-Rust PDF preview document, async background rendering, HiDPI layout, rotation,
//! inline text search, cover thumbnail rendering, and bounded BGRA8 cache.
//!
//! Strictly `#![forbid(unsafe_code)]` — testable on every platform without Win32.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pdfcraft_render::{OpenError, PageRenderer, PageText, RenderConfig, RenderRequest, RequestKind, device_pixels, effective_scale};

/// Maximum PDF stream/file size accepted inside the preview surrogate (`prevhost.exe`).
pub const MAX_PDF_BYTES: usize = 256 * 1024 * 1024;

/// Standard Windows 100% DPI baseline.
pub const BASE_DPI: u32 = 96;

/// Base height in 96-DPI logical pixels of the interactive bottom mini-toolbar.
pub const STATUS_BAR_HEIGHT: i32 = 36;

/// Base height in 96-DPI logical pixels of the inline search strip (`Ctrl+F`).
pub const SEARCH_BAR_HEIGHT: i32 = 34;

/// Base outer margin around pages in 96-DPI logical pixels.
pub const PAGE_PADDING: i32 = 12;

/// Base vertical gap between consecutive pages in 96-DPI logical pixels.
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

/// Bounds for inline full-document search so huge PDFs never block the preview UI.
const MAX_SEARCH_PAGES: usize = 200;
const MAX_SEARCH_MATCHES: usize = 500;

/// Maximum temp files kept in `%TEMP%\PdfCraftPreview\` for stream-to-app handoff.
const MAX_STAGED_TEMP_FILES: usize = 20;

/// Active background render worker threads across the DLL (checked by `DllCanUnloadNow`).
static ACTIVE_WORKER_THREADS: AtomicUsize = AtomicUsize::new(0);

/// Number of currently live background render worker threads.
pub fn active_worker_threads() -> usize {
    ACTIVE_WORKER_THREADS.load(Ordering::Acquire)
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// HiDPI scaling metrics derived from Win32 `GetDpiForWindow`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DpiMetrics {
    dpi: u32,
}

impl Default for DpiMetrics {
    fn default() -> Self {
        Self { dpi: BASE_DPI }
    }
}

impl DpiMetrics {
    /// Construct metrics for a Windows DPI value (96 = 100%, 120 = 125%, 144 = 150%, 192 = 200%).
    pub fn new(dpi: u32) -> Self {
        let clamped = if dpi == 0 { BASE_DPI } else { dpi.clamp(BASE_DPI, 480) };
        Self { dpi: clamped }
    }

    pub fn dpi(self) -> u32 {
        self.dpi
    }

    pub fn scale_factor(self) -> f32 {
        self.dpi as f32 / BASE_DPI as f32
    }

    /// Scale a 96-DPI logical pixel measurement to physical device pixels.
    pub fn px(self, dip_96: i32) -> i32 {
        if dip_96 == 0 {
            return 0;
        }
        let scaled = ((dip_96 as f32) * self.scale_factor()).round() as i32;
        if dip_96 > 0 { scaled.max(1) } else { scaled.min(-1) }
    }

    pub fn toolbar_height(self) -> i32 {
        self.px(STATUS_BAR_HEIGHT)
    }

    pub fn search_bar_height(self) -> i32 {
        self.px(SEARCH_BAR_HEIGHT)
    }

    pub fn page_padding(self) -> i32 {
        self.px(PAGE_PADDING)
    }

    pub fn page_gap(self) -> i32 {
        self.px(PAGE_GAP)
    }

    pub fn ui_font_height(self) -> i32 {
        self.px(13)
    }

    pub fn msg_font_height(self) -> i32 {
        self.px(16)
    }
}

/// Additional viewer-local clockwise rotation applied to pages (great for sideways scanned invoices).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Rotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    pub fn rotate_cw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg90,
            Self::Deg90 => Self::Deg180,
            Self::Deg180 => Self::Deg270,
            Self::Deg270 => Self::Deg0,
        }
    }

    pub fn rotate_ccw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg270,
            Self::Deg90 => Self::Deg0,
            Self::Deg180 => Self::Deg90,
            Self::Deg270 => Self::Deg180,
        }
    }

    pub fn degrees(self) -> u16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }

    pub fn swaps_axes(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }

    pub fn effective_size(self, page: PageSize) -> PageSize {
        if self.swaps_axes() { PageSize { width_pt: page.height_pt, height_pt: page.width_pt } } else { page }
    }
}

/// Physical size of a single PDF page in points (after `/Rotate` and `/UserUnit`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageSize {
    pub width_pt: f32,
    pub height_pt: f32,
}

/// Axis-aligned rectangle in device pixel coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UiRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl UiRect {
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }

    pub fn width(self) -> i32 {
        self.right.saturating_sub(self.left).max(0)
    }

    pub fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top).max(0)
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

/// Interactive actions exposed by the bottom mini-toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolbarAction {
    PrevPage,
    NextPage,
    ZoomOut,
    ZoomReset,
    ZoomIn,
    RotateCw,
    ToggleSearch,
    CopyPageText,
    OpenInPdfCraft,
}

/// One clickable button in the bottom mini-toolbar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolbarButton {
    pub action: ToolbarAction,
    pub label: String,
    pub rect: UiRect,
    pub enabled: bool,
    pub active: bool,
    pub primary: bool,
}

/// Computed hit-testable geometry of the bottom mini-toolbar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolbarLayout {
    pub bar_rect: UiRect,
    pub page_label_rect: UiRect,
    pub page_label: String,
    pub buttons: Vec<ToolbarButton>,
}

impl ToolbarLayout {
    /// Return the enabled toolbar button under `(x, y)`, if any.
    pub fn hit_test(&self, x: i32, y: i32) -> Option<ToolbarAction> {
        self.buttons.iter().find(|b| b.enabled && b.rect.contains(x, y)).map(|b| b.action)
    }
}

/// Interactive actions exposed by the inline `Ctrl+F` search bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SearchAction {
    FocusInput,
    PrevMatch,
    NextMatch,
    Close,
}

/// One clickable button in the inline search bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchButton {
    pub action: SearchAction,
    pub label: String,
    pub rect: UiRect,
    pub enabled: bool,
}

/// Computed hit-testable geometry of the inline search bar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchBarLayout {
    pub bar_rect: UiRect,
    pub input_rect: UiRect,
    pub count_rect: UiRect,
    pub count_label: String,
    pub buttons: Vec<SearchButton>,
}

impl SearchBarLayout {
    pub fn hit_test(&self, x: i32, y: i32) -> Option<SearchAction> {
        if let Some(btn) = self.buttons.iter().find(|b| b.enabled && b.rect.contains(x, y)) {
            return Some(btn.action);
        }
        if self.input_rect.contains(x, y) {
            return Some(SearchAction::FocusInput);
        }
        None
    }
}

/// One search match on a page, with merged per-line bounding boxes in unrotated PDF view points.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchMatch {
    pub page: usize,
    pub rects_pt: Vec<[f32; 4]>,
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

/// Continuous vertical layout of all pages for a given viewport width, zoom, rotation, and DPI.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub slots: Vec<PageSlot>,
    pub content_width: i32,
    pub content_height: i32,
    page_gap: i32,
}

impl Layout {
    /// Compute page rectangles at default 96 DPI and 0° rotation.
    ///
    /// `zoom = 1.0` fits each page to the available viewport width (`viewport_w - 2 * PAGE_PADDING`).
    pub fn compute(pages: &[PageSize], viewport_w: i32, zoom: f32) -> Self {
        Self::compute_with_options(pages, viewport_w, zoom, Rotation::Deg0, DpiMetrics::default())
    }

    /// Compute page rectangles accounting for viewer rotation and Windows HiDPI metrics.
    pub fn compute_with_options(pages: &[PageSize], viewport_w: i32, zoom: f32, rotation: Rotation, dpi: DpiMetrics) -> Self {
        if pages.is_empty() {
            return Self::default();
        }
        let zoom = clamp_zoom(zoom);
        let pad = dpi.page_padding();
        let gap = dpi.page_gap();
        let view_w = viewport_w.max(1);
        let avail_w = (view_w - pad.saturating_mul(2)).max(dpi.px(64)) as f32;

        let mut slots = Vec::with_capacity(pages.len());
        let mut y = pad;
        let mut max_w = view_w;

        for (index, page) in pages.iter().enumerate() {
            let eff = rotation.effective_size(*page);
            let pw = if eff.width_pt.is_finite() && eff.width_pt > 1.0 { eff.width_pt } else { 612.0 };
            let ph = if eff.height_pt.is_finite() && eff.height_pt > 1.0 { eff.height_pt } else { 792.0 };

            let desired_scale = (avail_w / pw) * zoom;
            let capped_scale = cap_preview_scale(pw, ph, desired_scale);
            let w = ((pw * capped_scale).round().clamp(1.0, MAX_PREVIEW_SIDE)) as i32;
            let h = ((ph * capped_scale).round().clamp(1.0, MAX_PREVIEW_SIDE)) as i32;

            let total_w = w.saturating_add(pad.saturating_mul(2));
            if total_w > max_w {
                max_w = total_w;
            }
            slots.push(PageSlot { index, x: 0, y, width: w, height: h, scale: capped_scale });
            y = y.saturating_add(h).saturating_add(gap);
        }

        // Center each page horizontally inside `max_w`.
        for slot in &mut slots {
            slot.x = ((max_w - slot.width) / 2).max(pad);
        }

        let content_height = y.saturating_sub(gap).saturating_add(pad).max(0);
        Self { slots, content_width: max_w, content_height, page_gap: gap }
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
        let gap = if self.page_gap > 0 { self.page_gap } else { PAGE_GAP };
        let anchor = scroll_y.saturating_add(view_h.max(0) / 3);
        for slot in &self.slots {
            if anchor < slot.y.saturating_add(slot.height).saturating_add(gap / 2) {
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

/// Top-down 32-bit BGRA8 bitmap ready for Win32 GDI `StretchDIBits` / `CreateDIBSection`.
#[derive(Clone, Debug, PartialEq, Eq)]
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

/// Rotate a top-down 32-bit BGRA8 bitmap clockwise by `rotation` without any `unsafe` code.
pub fn rotate_bgra(bmp: &BgraBitmap, rotation: Rotation) -> BgraBitmap {
    if rotation == Rotation::Deg0 || bmp.width == 0 || bmp.height == 0 {
        return bmp.clone();
    }
    let w = bmp.width as usize;
    let h = bmp.height as usize;
    let Some(expected) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else {
        return BgraBitmap { width: 0, height: 0, bgra: Vec::new() };
    };
    if bmp.bgra.len() < expected {
        return BgraBitmap { width: 0, height: 0, bgra: Vec::new() };
    }
    let (dst_w, dst_h) = if rotation.swaps_axes() { (h, w) } else { (w, h) };
    let mut out = vec![0u8; expected];

    for y in 0..h {
        let row_base = y * w;
        for x in 0..w {
            let src_idx = (row_base + x) * 4;
            let (dx, dy) = match rotation {
                Rotation::Deg0 => (x, y),
                Rotation::Deg90 => (h - 1 - y, x),
                Rotation::Deg180 => (w - 1 - x, h - 1 - y),
                Rotation::Deg270 => (y, w - 1 - x),
            };
            let dst_idx = (dy * dst_w + dx) * 4;
            if let (Some(src_px), Some(dst_px)) = (bmp.bgra.get(src_idx..src_idx + 4), out.get_mut(dst_idx..dst_idx + 4)) {
                dst_px.copy_from_slice(src_px);
            }
        }
    }

    BgraBitmap { width: dst_w as u32, height: dst_h as u32, bgra: out }
}

/// Transform a view-space rectangle `[x0, y0, x1, y1]` (points, top-left origin, y down) by `rotation`.
pub fn transform_page_rect(rect_pt: [f32; 4], page: PageSize, rotation: Rotation) -> [f32; 4] {
    let [x0, y0, x1, y1] = rect_pt;
    let (min_x, max_x) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
    let (min_y, max_y) = if y0 <= y1 { (y0, y1) } else { (y1, y0) };
    let w = if page.width_pt.is_finite() && page.width_pt > 0.0 { page.width_pt } else { 612.0 };
    let h = if page.height_pt.is_finite() && page.height_pt > 0.0 { page.height_pt } else { 792.0 };
    match rotation {
        Rotation::Deg0 => [min_x, min_y, max_x, max_y],
        Rotation::Deg90 => [(h - max_y).max(0.0), min_x.max(0.0), (h - min_y).max(0.0), max_x.max(0.0)],
        Rotation::Deg180 => [(w - max_x).max(0.0), (h - max_y).max(0.0), (w - min_x).max(0.0), (h - min_y).max(0.0)],
        Rotation::Deg270 => [min_y.max(0.0), (w - max_x).max(0.0), max_y.max(0.0), (w - min_x).max(0.0)],
    }
}

/// Render page 1 of a PDF into a sharp 32-bit BGRA cover thumbnail bounded by `max_edge` × `max_edge`.
///
/// Used by the Windows Shell `IThumbnailProvider` COM class (`{A8F3D4B1-9E2C-4A7F-8B51-3E6D4C2A9F10}`).
pub fn render_cover_thumbnail(bytes: Arc<Vec<u8>>, max_edge: u32) -> Option<BgraBitmap> {
    if max_edge == 0 || bytes.is_empty() || bytes.len() > MAX_PDF_BYTES {
        return None;
    }
    let target = max_edge.clamp(16, 1024);
    let info = pdfcraft_render::inspect(Arc::clone(&bytes), None).ok()?;
    let first = info.pages.first()?;
    if !first.width.is_finite() || !first.height.is_finite() || first.width < 0.5 || first.height < 0.5 {
        return None;
    }

    let longest = first.width.max(first.height);
    let mut scale = effective_scale(first.width, first.height, (target as f32) / longest);
    // Guarantee `device_pixels` never exceeds `target` due to ceiling rounding.
    for _ in 0..4 {
        if device_pixels(first.width, scale) <= target && device_pixels(first.height, scale) <= target {
            break;
        }
        scale *= 0.99;
    }

    let mut renderer = PageRenderer::new(bytes, RenderConfig::default());
    let rendered = renderer.render(RenderRequest { page: 0, kind: RequestKind::Pixels, tile: None, scale, tag: 0, preview: false });
    if rendered.error.is_some() || rendered.width == 0 || rendered.height == 0 {
        return None;
    }
    let bgra = rgba_to_bgra(&rendered.rgba);
    let expected = (rendered.width as usize).checked_mul(rendered.height as usize)?.checked_mul(4)?;
    if bgra.len() < expected {
        return None;
    }
    Some(BgraBitmap { width: rendered.width, height: rendered.height, bgra })
}

/// Resolve the installed `ferricpdf.exe` binary next to `ferricpdf-preview.dll` or in `%LOCALAPPDATA%\Programs\FerricPDF\` (with legacy fallback).
pub fn resolve_pdfcraft_exe(dll_dir: Option<&Path>, local_app_data: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = dll_dir {
        for exe in ["ferricpdf.exe", "pdfcraft.exe"] {
            let sibling = dir.join(exe);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    if let Some(local) = local_app_data {
        for (folder, exe) in [("FerricPDF", "ferricpdf.exe"), ("PdfCraftDev", "pdfcraft.exe"), ("PdfCraft", "pdfcraft.exe")] {
            let path = local.join("Programs").join(folder).join(exe);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// Fast deterministic 64-bit FNV-1a digest for deduplicating temp preview files.
pub fn fnv1a_64(data: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Resolve the PDF file path to pass to `pdfcraft.exe`.
///
/// Uses `source_path` directly when initialized from a local file; otherwise stages a clean copy
/// from `pdf_bytes` into `<temp_root>\PdfCraftPreview\preview-<hash>.pdf` (Outlook `IStream`).
pub fn prepare_launch_pdf_path(source_path: Option<&Path>, pdf_bytes: &[u8], temp_root: &Path) -> Result<PathBuf, String> {
    if let Some(path) = source_path
        && path.is_file()
    {
        return Ok(path.to_path_buf());
    }
    if pdf_bytes.is_empty() {
        return Err("No PDF content available to open.".to_owned());
    }

    let preview_dir = temp_root.join("PdfCraftPreview");
    std::fs::create_dir_all(&preview_dir).map_err(|e| format!("Failed to create temp folder: {e}"))?;

    let digest = fnv1a_64(pdf_bytes);
    let target = preview_dir.join(format!("preview-{digest:016x}.pdf"));
    let needs_write = match std::fs::metadata(&target) {
        Ok(meta) => meta.len() != pdf_bytes.len() as u64,
        Err(_) => true,
    };
    if needs_write {
        let tmp = preview_dir.join(format!("preview-{digest:016x}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, pdf_bytes).map_err(|e| format!("Failed to write temp PDF copy: {e}"))?;
        if std::fs::rename(&tmp, &target).is_err() {
            // If rename fails (e.g. target concurrently opened), fall back to direct write and clean up tmp.
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(&target, pdf_bytes).map_err(|e| format!("Failed to write temp PDF copy: {e}"))?;
        }
    }

    prune_old_temp_previews(&preview_dir, &target);
    Ok(target)
}

fn prune_old_temp_previews(dir: &Path, keep: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?;
            if !name.starts_with("preview-") || !name.ends_with(".pdf") || path == keep {
                return None;
            }
            let modified = e.metadata().ok()?.modified().ok().unwrap_or(std::time::UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    if files.len() < MAX_STAGED_TEMP_FILES {
        return;
    }
    files.sort_by_key(|(ts, _)| *ts);
    let remove_count = files.len().saturating_sub(MAX_STAGED_TEMP_FILES - 1);
    for (_, path) in files.into_iter().take(remove_count) {
        let _ = std::fs::remove_file(path);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RenderKey {
    page: usize,
    width: u32,
    height: u32,
    rotation: Rotation,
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
    key: RenderKey,
    bitmap: BgraBitmap,
}

impl PageCache {
    fn new(max_pages: usize, max_bytes: usize) -> Self {
        Self { entries: VecDeque::new(), total_bytes: 0, max_pages: max_pages.max(1), max_bytes: max_bytes.max(1) }
    }

    fn get(&mut self, key: RenderKey) -> Option<&BgraBitmap> {
        let pos = self.entries.iter().position(|e| e.key == key)?;
        if pos + 1 != self.entries.len()
            && let Some(entry) = self.entries.remove(pos)
        {
            self.entries.push_back(entry);
        }
        self.entries.back().map(|e| &e.bitmap)
    }

    fn insert(&mut self, key: RenderKey, bitmap: BgraBitmap) -> Option<&BgraBitmap> {
        let entry_bytes = bitmap.bgra.len();
        // Remove any previous render of the same page (e.g., at an old zoom or rotation).
        if let Some(old_pos) = self.entries.iter().position(|e| e.key.page == key.page)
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
        self.entries.push_back(CacheEntry { key, bitmap });
        self.entries.back().map(|e| &e.bitmap)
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

struct RenderJob {
    generation: u64,
    key: RenderKey,
    scale: f32,
}

struct RenderOutcome {
    generation: u64,
    key: RenderKey,
    bitmap: Option<BgraBitmap>,
}

struct WorkerShared {
    pending: VecDeque<RenderJob>,
    completed: VecDeque<RenderOutcome>,
    active_generation: u64,
    shutdown: bool,
    exited: bool,
}

struct WorkerThreadGuard;

impl Drop for WorkerThreadGuard {
    fn drop(&mut self) {
        ACTIVE_WORKER_THREADS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Wakeup callback invoked on the background render worker whenever a page raster arrives.
pub type RenderWakeup = Arc<dyn Fn() + Send + Sync>;

/// Dedicated background worker thread rendering PDF pages off the Win32 UI thread.
struct AsyncRenderWorker {
    shared: Arc<(Mutex<WorkerShared>, Condvar, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl AsyncRenderWorker {
    fn spawn(bytes: Arc<Vec<u8>>, wakeup: RenderWakeup, initial_generation: u64) -> Option<Self> {
        let shared = Arc::new((
            Mutex::new(WorkerShared {
                pending: VecDeque::new(),
                completed: VecDeque::new(),
                active_generation: initial_generation,
                shutdown: false,
                exited: false,
            }),
            Condvar::new(),
            Condvar::new(),
        ));

        let worker_shared = Arc::clone(&shared);
        ACTIVE_WORKER_THREADS.fetch_add(1, Ordering::AcqRel);

        let spawned = thread::Builder::new().name("pdfcraft-preview-render".to_owned()).spawn(move || {
            let _guard = WorkerThreadGuard;
            let mut renderer: Option<PageRenderer> = None;

            loop {
                let job = {
                    let mut st = lock_unpoisoned(&worker_shared.0);
                    loop {
                        if st.shutdown {
                            break None;
                        }
                        if let Some(next) = st.pending.pop_front() {
                            if next.generation == st.active_generation {
                                break Some(next);
                            }
                            // Drop stale jobs from older zoom/rotation/resize generations.
                            continue;
                        }
                        st = match worker_shared.1.wait(st) {
                            Ok(g) => g,
                            Err(p) => p.into_inner(),
                        };
                    }
                };

                let Some(job) = job else { break };

                let r = renderer.get_or_insert_with(|| PageRenderer::new(Arc::clone(&bytes), RenderConfig::default()));
                let rendered = r.render(RenderRequest {
                    page: job.key.page,
                    kind: RequestKind::Pixels,
                    tile: None,
                    scale: job.scale,
                    tag: job.generation,
                    preview: false,
                });

                let bitmap = if rendered.error.is_none() && rendered.width > 0 && rendered.height > 0 {
                    let bgra = rgba_to_bgra(&rendered.rgba);
                    let expected = (rendered.width as usize).checked_mul(rendered.height as usize).and_then(|n| n.checked_mul(4));
                    if expected.is_some_and(|len| bgra.len() >= len) {
                        let raw = BgraBitmap { width: rendered.width, height: rendered.height, bgra };
                        Some(rotate_bgra(&raw, job.key.rotation))
                    } else {
                        None
                    }
                } else {
                    None
                };

                let should_wake = {
                    let mut st = lock_unpoisoned(&worker_shared.0);
                    if !st.shutdown && job.generation == st.active_generation {
                        st.completed.push_back(RenderOutcome { generation: job.generation, key: job.key, bitmap });
                        true
                    } else {
                        false
                    }
                };

                if should_wake {
                    wakeup();
                }
            }

            let mut st = lock_unpoisoned(&worker_shared.0);
            st.exited = true;
            worker_shared.2.notify_all();
        });

        match spawned {
            Ok(handle) => Some(Self { shared, handle: Some(handle) }),
            Err(_) => {
                ACTIVE_WORKER_THREADS.fetch_sub(1, Ordering::AcqRel);
                None
            }
        }
    }

    fn submit(&self, generation: u64, key: RenderKey, scale: f32) {
        let mut st = lock_unpoisoned(&self.shared.0);
        if st.shutdown {
            return;
        }
        st.active_generation = generation;
        if st.pending.iter().any(|j| j.generation == generation && j.key == key) {
            return;
        }
        st.pending.push_back(RenderJob { generation, key, scale });
        self.shared.1.notify_one();
    }

    fn set_generation(&self, generation: u64) {
        let mut st = lock_unpoisoned(&self.shared.0);
        st.active_generation = generation;
        st.pending.retain(|j| j.generation == generation);
        st.completed.retain(|o| o.generation == generation);
    }

    fn drain_completed(&self) -> Vec<RenderOutcome> {
        let mut st = lock_unpoisoned(&self.shared.0);
        st.completed.drain(..).collect()
    }

    fn shutdown(&mut self) {
        let exited = {
            let mut st = lock_unpoisoned(&self.shared.0);
            st.shutdown = true;
            st.pending.clear();
            self.shared.1.notify_all();
            if st.exited {
                true
            } else {
                let (guard, _) = match self.shared.2.wait_timeout(st, Duration::from_millis(250)) {
                    Ok(res) => res,
                    Err(p) => p.into_inner(),
                };
                guard.exited
            }
        };
        if exited && let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AsyncRenderWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Async render status for one visible page slot during paint.
pub enum SlotRenderState<'a> {
    Ready(&'a BgraBitmap),
    Loading,
    Failed,
}

/// Loaded preview state: either a renderable PDF document or a human-friendly status message.
pub enum LoadedContent {
    Document { pages: Vec<PageSize>, bytes: Arc<Vec<u8>>, sync_renderer: Option<Box<PageRenderer>>, text_renderer: Option<Box<PageRenderer>> },
    Message(String),
}

/// Stateful PDF preview controller shared between COM calls and the Win32 preview window.
pub struct PreviewSession {
    content: LoadedContent,
    source_path: Option<PathBuf>,
    raw_bytes_fallback: Option<Arc<Vec<u8>>>,
    layout: Layout,
    cache: PageCache,
    text_cache: HashMap<usize, Arc<PageText>>,
    dpi: DpiMetrics,
    rotation: Rotation,
    viewport_w: i32,
    viewport_h: i32,
    scroll_x: i32,
    scroll_y: i32,
    zoom: f32,
    search_open: bool,
    search_query: String,
    search_matches: Vec<SearchMatch>,
    active_match: Option<usize>,
    toast: Option<String>,
    render_generation: u64,
    in_flight: HashSet<RenderKey>,
    failed_renders: HashSet<RenderKey>,
    wakeup: Option<RenderWakeup>,
    worker: Option<AsyncRenderWorker>,
}

impl PreviewSession {
    /// Open a PDF from raw bytes (from Outlook `IStream` or a local file). Never panics.
    pub fn from_bytes(bytes: Arc<Vec<u8>>) -> Self {
        let raw_fallback = if !bytes.is_empty() && bytes.len() <= MAX_PDF_BYTES { Some(Arc::clone(&bytes)) } else { None };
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
                    LoadedContent::Document { pages, bytes, sync_renderer: None, text_renderer: None }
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
            source_path: None,
            raw_bytes_fallback: raw_fallback,
            layout: Layout::default(),
            cache: PageCache::new(MAX_CACHE_PAGES, MAX_CACHE_BYTES),
            text_cache: HashMap::new(),
            dpi: DpiMetrics::default(),
            rotation: Rotation::Deg0,
            viewport_w: 0,
            viewport_h: 0,
            scroll_x: 0,
            scroll_y: 0,
            zoom: DEFAULT_ZOOM,
            search_open: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            active_match: None,
            toast: None,
            render_generation: 1,
            in_flight: HashSet::new(),
            failed_renders: HashSet::new(),
            wakeup: None,
            worker: None,
        }
    }

    /// Create an empty session with an informational message.
    pub fn with_message(message: impl Into<String>) -> Self {
        Self {
            content: LoadedContent::Message(message.into()),
            source_path: None,
            raw_bytes_fallback: None,
            layout: Layout::default(),
            cache: PageCache::new(MAX_CACHE_PAGES, MAX_CACHE_BYTES),
            text_cache: HashMap::new(),
            dpi: DpiMetrics::default(),
            rotation: Rotation::Deg0,
            viewport_w: 0,
            viewport_h: 0,
            scroll_x: 0,
            scroll_y: 0,
            zoom: DEFAULT_ZOOM,
            search_open: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            active_match: None,
            toast: None,
            render_generation: 1,
            in_flight: HashSet::new(),
            failed_renders: HashSet::new(),
            wakeup: None,
            worker: None,
        }
    }

    /// Record the original file path if initialized via `IInitializeWithFile`.
    pub fn set_source_path(&mut self, path: Option<PathBuf>) {
        self.source_path = path;
    }

    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    /// Raw PDF bytes backing this session (for "Open in PdfCraft" temp staging from `IStream`).
    pub fn pdf_bytes(&self) -> Option<&[u8]> {
        match &self.content {
            LoadedContent::Document { bytes, .. } => Some(bytes.as_slice()),
            LoadedContent::Message(_) => self.raw_bytes_fallback.as_deref().map(Vec::as_slice),
        }
    }

    /// Enable background async rendering with a UI wakeup callback (e.g., `PostMessageW(WM_APP + 1)`).
    pub fn enable_async_rendering(&mut self, wakeup: RenderWakeup) {
        self.wakeup = Some(wakeup);
    }

    /// Shut down the background render worker cleanly (called on `Unload` / `WM_NCDESTROY`).
    pub fn shutdown_worker(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            worker.shutdown();
        }
        self.in_flight.clear();
        self.wakeup = None;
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

    pub fn dpi(&self) -> DpiMetrics {
        self.dpi
    }

    /// Update Windows DPI (e.g. from `GetDpiForWindow` / `WM_DPICHANGED`). Returns true if changed.
    pub fn set_dpi(&mut self, dpi: u32) -> bool {
        let next = DpiMetrics::new(dpi);
        if next == self.dpi {
            return false;
        }
        self.dpi = next;
        self.bump_render_generation();
        self.recompute_layout();
        true
    }

    pub fn rotation(&self) -> Rotation {
        self.rotation
    }

    /// Rotate all previewed pages 90° clockwise and keep the current page anchored.
    pub fn rotate_cw(&mut self) -> bool {
        if self.page_count() == 0 {
            return false;
        }
        let current_idx = self.current_page_index().unwrap_or(0);
        self.rotation = self.rotation.rotate_cw();
        self.cache.clear();
        self.bump_render_generation();
        self.recompute_layout();
        let _ = self.go_to_page(current_idx);
        true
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

    pub fn viewport_width(&self) -> i32 {
        self.viewport_w
    }

    pub fn viewport_height(&self) -> i32 {
        self.viewport_h
    }

    /// Available canvas height above the bottom mini-toolbar (and inline search bar if open).
    pub fn canvas_height(&self) -> i32 {
        let mut reserved = if self.page_count() > 0 { self.dpi.toolbar_height() } else { 0 };
        if self.page_count() > 0 && self.search_open {
            reserved = reserved.saturating_add(self.dpi.search_bar_height());
        }
        self.viewport_h.saturating_sub(reserved).max(1)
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

    /// 0-based index of the currently focused page, if the document has pages.
    pub fn current_page_index(&self) -> Option<usize> {
        let cur = self.layout.current_page_1based(self.scroll_y, self.canvas_height());
        cur.checked_sub(1)
    }

    /// Scroll so the top of `page_index` (0-based) aligns neatly below the top margin.
    pub fn go_to_page(&mut self, page_index: usize) -> bool {
        let Some(slot) = self.layout.slots.get(page_index).copied() else {
            return false;
        };
        let target_y = slot.y.saturating_sub(self.dpi.page_padding()).max(0);
        self.set_scroll_y(target_y)
    }

    /// Navigate to the previous page (`page - 1`).
    pub fn prev_page(&mut self) -> bool {
        let Some(cur) = self.current_page_index() else { return false };
        if cur == 0 {
            return false;
        }
        self.go_to_page(cur - 1)
    }

    /// Navigate to the next page (`page + 1`).
    pub fn next_page(&mut self) -> bool {
        let Some(cur) = self.current_page_index() else { return false };
        if cur + 1 >= self.page_count() {
            return false;
        }
        self.go_to_page(cur + 1)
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
            self.bump_render_generation();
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
        self.bump_render_generation();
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

    /// Brief status toast message (e.g. `"Copied page 1 text"`).
    pub fn toast_message(&self) -> Option<&str> {
        self.toast.as_deref()
    }

    pub fn set_toast(&mut self, message: impl Into<String>) {
        self.toast = Some(message.into());
    }

    pub fn clear_toast(&mut self) -> bool {
        self.toast.take().is_some()
    }

    // ── Inline Search & Text Copy ───────────────────────────────────────────────────────────────

    pub fn is_search_open(&self) -> bool {
        self.search_open
    }

    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    pub fn search_match_count(&self) -> usize {
        self.search_matches.len()
    }

    pub fn active_search_match_index(&self) -> Option<usize> {
        self.active_match
    }

    pub fn open_search(&mut self) -> bool {
        if self.page_count() == 0 {
            return false;
        }
        let changed = !self.search_open;
        self.search_open = true;
        self.clamp_scroll();
        changed
    }

    pub fn close_search(&mut self) -> bool {
        if !self.search_open {
            return false;
        }
        self.search_open = false;
        self.search_matches.clear();
        self.active_match = None;
        self.clamp_scroll();
        true
    }

    pub fn toggle_search(&mut self) -> bool {
        if self.search_open { self.close_search() } else { self.open_search() }
    }

    /// Append a character to the inline search query and refresh matches.
    pub fn push_search_char(&mut self, ch: char) -> bool {
        if !self.search_open || self.search_query.chars().count() >= 120 {
            return false;
        }
        self.search_query.push(ch);
        let q = self.search_query.clone();
        let _ = self.set_search_query(q);
        true
    }

    /// Delete the last character from the inline search query and refresh matches.
    pub fn pop_search_char(&mut self) -> bool {
        if !self.search_open || self.search_query.pop().is_none() {
            return false;
        }
        let q = self.search_query.clone();
        let _ = self.set_search_query(q);
        true
    }

    /// Extract (and cache) the structured text layer for `page` using `pdfcraft-render`.
    pub fn page_text(&mut self, page: usize) -> Option<Arc<PageText>> {
        if page >= self.page_count() {
            return None;
        }
        if let Some(cached) = self.text_cache.get(&page) {
            return Some(Arc::clone(cached));
        }
        let LoadedContent::Document { bytes, text_renderer, .. } = &mut self.content else {
            return None;
        };
        let renderer = text_renderer.get_or_insert_with(|| Box::new(PageRenderer::new(Arc::clone(bytes), RenderConfig::default())));
        let rendered = renderer.render(RenderRequest { page, kind: RequestKind::Text, tile: None, scale: 1.0, tag: 0, preview: false });
        let text = rendered.text?;
        self.text_cache.insert(page, Arc::clone(&text));
        Some(text)
    }

    /// Return the plain text of the currently visible page for `Ctrl+C` clipboard copy.
    pub fn visible_page_text(&mut self) -> Option<String> {
        let page = self.current_page_index()?;
        let pt = self.page_text(page)?;
        Some(pt.plain_text())
    }

    /// Run case-insensitive text search across the document and scroll to the nearest match.
    pub fn set_search_query(&mut self, query: impl Into<String>) -> usize {
        self.search_query = query.into();
        self.search_matches.clear();
        self.active_match = None;

        let trimmed = self.search_query.trim().to_owned();
        if trimmed.is_empty() || self.page_count() == 0 {
            return 0;
        }

        let total_pages = self.page_count();
        let start_page = self.current_page_index().unwrap_or(0);
        let search_limit = total_pages.min(MAX_SEARCH_PAGES);
        // When the PDF exceeds `MAX_SEARCH_PAGES`, scan a window centered near the current page.
        let window_start = if total_pages > search_limit { start_page.saturating_sub(search_limit / 2).min(total_pages - search_limit) } else { 0 };
        let window_end = (window_start + search_limit).min(total_pages);

        for page in window_start..window_end {
            if self.search_matches.len() >= MAX_SEARCH_MATCHES {
                break;
            }
            let Some(pt) = self.page_text(page) else { continue };
            let remaining = MAX_SEARCH_MATCHES.saturating_sub(self.search_matches.len());
            for range in pt.find_opts_limited(&trimmed, false, false, remaining) {
                let rects_pt = pt.line_rects(range);
                if !rects_pt.is_empty() {
                    self.search_matches.push(SearchMatch { page, rects_pt });
                }
            }
        }

        if !self.search_matches.is_empty() {
            let preferred = self.search_matches.iter().position(|m| m.page >= start_page).unwrap_or(0);
            self.active_match = Some(preferred);
            self.scroll_to_active_match();
        }

        self.search_matches.len()
    }

    /// Advance to the next search match (wrapping around) and scroll it into view.
    pub fn next_search_match(&mut self) -> bool {
        if self.search_matches.is_empty() {
            return false;
        }
        let next = match self.active_match {
            Some(idx) => (idx + 1) % self.search_matches.len(),
            None => 0,
        };
        self.active_match = Some(next);
        self.scroll_to_active_match();
        true
    }

    /// Move to the previous search match (wrapping around) and scroll it into view.
    pub fn prev_search_match(&mut self) -> bool {
        if self.search_matches.is_empty() {
            return false;
        }
        let prev = match self.active_match {
            Some(0) | None => self.search_matches.len() - 1,
            Some(idx) => idx - 1,
        };
        self.active_match = Some(prev);
        self.scroll_to_active_match();
        true
    }

    fn scroll_to_active_match(&mut self) {
        let Some(active_idx) = self.active_match else { return };
        let Some(hit) = self.search_matches.get(active_idx) else { return };
        let Some(slot) = self.layout.slots.get(hit.page).copied() else { return };
        let page_size = self.page_size(hit.page);
        let first_rect = hit.rects_pt.first().copied().unwrap_or([0.0, 0.0, 0.0, 0.0]);
        let transformed = transform_page_rect(first_rect, page_size, self.rotation);
        let hit_y_canvas = slot.y.saturating_add((transformed[1] * slot.scale).round() as i32);
        let target_scroll = hit_y_canvas.saturating_sub(self.canvas_height() / 3).max(0);
        let _ = self.set_scroll_y(target_scroll);
    }

    fn page_size(&self, page: usize) -> PageSize {
        match &self.content {
            LoadedContent::Document { pages, .. } => pages.get(page).copied().unwrap_or(PageSize { width_pt: 612.0, height_pt: 792.0 }),
            LoadedContent::Message(_) => PageSize { width_pt: 612.0, height_pt: 792.0 },
        }
    }

    /// Compute highlight rectangles in window client coordinates for all search matches on `slot`.
    ///
    /// Each tuple is `(client_rect, is_active_match)`.
    pub fn page_highlight_rects(&self, slot: PageSlot) -> Vec<(UiRect, bool)> {
        if self.search_matches.is_empty() {
            return Vec::new();
        }
        let page_size = self.page_size(slot.index);
        let dx = slot.x - self.scroll_x;
        let dy = slot.y - self.scroll_y;
        let mut out = Vec::new();
        for (match_idx, m) in self.search_matches.iter().enumerate() {
            if m.page != slot.index {
                continue;
            }
            let is_active = self.active_match == Some(match_idx);
            for &rect_pt in &m.rects_pt {
                let r = transform_page_rect(rect_pt, page_size, self.rotation);
                let left = dx.saturating_add((r[0] * slot.scale).floor() as i32).max(dx);
                let top = dy.saturating_add((r[1] * slot.scale).floor() as i32).max(dy);
                let right = dx.saturating_add((r[2] * slot.scale).ceil() as i32).min(dx + slot.width);
                let bottom = dy.saturating_add((r[3] * slot.scale).ceil() as i32).min(dy + slot.height);
                if right > left && bottom > top {
                    out.push((UiRect::new(left, top, right, bottom), is_active));
                }
            }
        }
        out
    }

    // ── Interactive Toolbar & Search Bar Layout ─────────────────────────────────────────────────

    /// Compute DPI-scaled, hit-testable layout of the bottom mini-toolbar.
    pub fn toolbar_layout(&self) -> ToolbarLayout {
        let total = self.page_count();
        if total == 0 || self.viewport_w <= 0 || self.viewport_h <= 0 {
            return ToolbarLayout::default();
        }
        let bar_h = self.dpi.toolbar_height();
        if self.viewport_h <= bar_h {
            return ToolbarLayout::default();
        }

        let bar_top = self.viewport_h - bar_h;
        let bar_rect = UiRect::new(0, bar_top, self.viewport_w, self.viewport_h);
        let pad_x = self.dpi.px(8);
        let btn_h = self.dpi.px(24).min(bar_h - self.dpi.px(6)).max(self.dpi.px(16));
        let btn_top = bar_top + (bar_h - btn_h) / 2;
        let btn_bottom = btn_top + btn_h;
        let gap = self.dpi.px(4);
        let group_gap = self.dpi.px(10);

        let current = self.layout.current_page_1based(self.scroll_y, self.canvas_height());
        let pct = (self.zoom * 100.0).round() as i32;
        let compact = self.viewport_w < self.dpi.px(560);

        // Pin primary "Open in FerricPDF" button on the right.
        let open_label = if compact { "Open" } else { "Open in FerricPDF" };
        let open_w = if compact { self.dpi.px(48) } else { self.dpi.px(122) };
        let open_right = (self.viewport_w - pad_x).max(pad_x);
        let open_left = (open_right - open_w).max(pad_x);
        let open_rect = UiRect::new(open_left, btn_top, open_right, btn_bottom);
        let right_limit = open_left.saturating_sub(self.dpi.px(8));

        let mut buttons = Vec::with_capacity(9);
        let mut x = pad_x;

        let mut push_btn = |cur_x: &mut i32, action: ToolbarAction, label: String, width: i32, enabled: bool, active: bool| -> bool {
            let right = cur_x.saturating_add(width);
            if right > right_limit {
                return false;
            }
            buttons.push(ToolbarButton { action, label, rect: UiRect::new(*cur_x, btn_top, right, btn_bottom), enabled, active, primary: false });
            *cur_x = right.saturating_add(gap);
            true
        };

        // 1. Page navigation: Prev, Page X / N, Next
        let nav_w = if compact { self.dpi.px(22) } else { self.dpi.px(26) };
        let _ = push_btn(&mut x, ToolbarAction::PrevPage, "\u{2039}".to_owned(), nav_w, current > 1, false);

        let page_label = if compact { format!("{current}/{total}") } else { format!("Page {current} / {total}") };
        let label_w = if compact { self.dpi.px(42) } else { self.dpi.px(78) };
        let label_right = x.saturating_add(label_w).min(right_limit);
        let page_label_rect = UiRect::new(x, btn_top, label_right.max(x), btn_bottom);
        x = label_right.saturating_add(gap);

        let _ = push_btn(&mut x, ToolbarAction::NextPage, "\u{203A}".to_owned(), nav_w, current < total, false);
        x = x.saturating_add(group_gap - gap);

        // 2. Zoom controls: − / 100% / +
        let zoom_btn_w = if compact { self.dpi.px(22) } else { self.dpi.px(26) };
        let zoom_pct_w = if compact { self.dpi.px(40) } else { self.dpi.px(48) };
        let _ = push_btn(&mut x, ToolbarAction::ZoomOut, "\u{2212}".to_owned(), zoom_btn_w, self.zoom > MIN_ZOOM + 1e-3, false);
        let _ = push_btn(&mut x, ToolbarAction::ZoomReset, format!("{pct}%"), zoom_pct_w, true, false);
        let _ = push_btn(&mut x, ToolbarAction::ZoomIn, "+".to_owned(), zoom_btn_w, self.zoom < MAX_ZOOM - 1e-3, false);
        x = x.saturating_add(group_gap - gap);

        // 3. Rotate 90° CW, Find (Ctrl+F), Copy (Ctrl+C)
        let rot_label =
            if self.rotation == Rotation::Deg0 || compact { "\u{21BB}".to_owned() } else { format!("\u{21BB} {}\u{00B0}", self.rotation.degrees()) };
        let rot_w = if self.rotation == Rotation::Deg0 || compact { self.dpi.px(28) } else { self.dpi.px(52) };
        let _ = push_btn(&mut x, ToolbarAction::RotateCw, rot_label, rot_w, true, self.rotation != Rotation::Deg0);

        let find_w = if compact { self.dpi.px(36) } else { self.dpi.px(44) };
        let _ = push_btn(&mut x, ToolbarAction::ToggleSearch, "Find".to_owned(), find_w, true, self.search_open);

        let copy_w = if compact { self.dpi.px(38) } else { self.dpi.px(46) };
        let _ = push_btn(&mut x, ToolbarAction::CopyPageText, "Copy".to_owned(), copy_w, true, false);

        // 4. Right-pinned Open in PdfCraft button (always visible when bar fits)
        if open_rect.width() >= self.dpi.px(24) {
            buttons.push(ToolbarButton {
                action: ToolbarAction::OpenInPdfCraft,
                label: open_label.to_owned(),
                rect: open_rect,
                enabled: self.source_path.is_some() || self.pdf_bytes().is_some(),
                active: false,
                primary: true,
            });
        }

        ToolbarLayout { bar_rect, page_label_rect, page_label, buttons }
    }

    /// Compute DPI-scaled, hit-testable layout of the inline `Ctrl+F` search bar when open.
    pub fn search_bar_layout(&self) -> Option<SearchBarLayout> {
        if !self.search_open || self.page_count() == 0 || self.viewport_w <= 0 {
            return None;
        }
        let tb_h = self.dpi.toolbar_height();
        let sb_h = self.dpi.search_bar_height();
        if self.viewport_h <= tb_h.saturating_add(sb_h) {
            return None;
        }
        let bar_bottom = self.viewport_h - tb_h;
        let bar_top = bar_bottom - sb_h;
        let bar_rect = UiRect::new(0, bar_top, self.viewport_w, bar_bottom);

        let pad_x = self.dpi.px(8);
        let btn_h = self.dpi.px(22).min(sb_h - self.dpi.px(6)).max(self.dpi.px(16));
        let btn_top = bar_top + (sb_h - btn_h) / 2;
        let btn_bottom = btn_top + btn_h;
        let gap = self.dpi.px(4);
        let btn_w = self.dpi.px(24);

        // Right-aligned buttons: [↑] [↓] [×]
        let close_right = (self.viewport_w - pad_x).max(pad_x);
        let close_left = (close_right - btn_w).max(pad_x);
        let next_right = close_left.saturating_sub(gap);
        let next_left = (next_right - btn_w).max(pad_x);
        let prev_right = next_left.saturating_sub(gap);
        let prev_left = (prev_right - btn_w).max(pad_x);

        let count_w = self.dpi.px(68);
        let count_right = prev_left.saturating_sub(self.dpi.px(6));
        let count_left = (count_right - count_w).max(pad_x);
        let count_rect = UiRect::new(count_left, btn_top, count_right.max(count_left), btn_bottom);

        let input_right = count_left.saturating_sub(self.dpi.px(6)).max(pad_x);
        let input_rect = UiRect::new(pad_x, btn_top, input_right, btn_bottom);

        let has_matches = !self.search_matches.is_empty();
        let count_label = if self.search_query.trim().is_empty() {
            String::new()
        } else if let Some(active) = self.active_match {
            format!("{} / {}", active + 1, self.search_matches.len())
        } else {
            "No matches".to_owned()
        };

        let buttons = vec![
            SearchButton {
                action: SearchAction::PrevMatch,
                label: "\u{2191}".to_owned(),
                rect: UiRect::new(prev_left, btn_top, prev_right, btn_bottom),
                enabled: has_matches,
            },
            SearchButton {
                action: SearchAction::NextMatch,
                label: "\u{2193}".to_owned(),
                rect: UiRect::new(next_left, btn_top, next_right, btn_bottom),
                enabled: has_matches,
            },
            SearchButton {
                action: SearchAction::Close,
                label: "\u{00D7}".to_owned(),
                rect: UiRect::new(close_left, btn_top, close_right, btn_bottom),
                enabled: true,
            },
        ];

        Some(SearchBarLayout { bar_rect, input_rect, count_rect, count_label, buttons })
    }

    /// Status summary string (used for diagnostics and accessibility).
    pub fn status_text(&self) -> String {
        let total = self.page_count();
        if total == 0 {
            return String::new();
        }
        let current = self.layout.current_page_1based(self.scroll_y, self.canvas_height());
        let pct = (self.zoom * 100.0).round() as i32;
        if self.rotation == Rotation::Deg0 {
            format!("PdfCraft  \u{2022}  Page {current} of {total}  \u{2022}  {pct}%  \u{2022}  Ctrl+Scroll to zoom")
        } else {
            format!("PdfCraft  \u{2022}  Page {current} of {total}  \u{2022}  {pct}%  \u{2022}  {}\u{00B0}", self.rotation.degrees())
        }
    }

    // ── Async & Sync Page Rendering ─────────────────────────────────────────────────────────────

    /// Drain completed renders from the background worker thread into the LRU cache.
    ///
    /// Returns `true` if at least one new page outcome arrived (caller should invalidate/repaint).
    pub fn poll_completed_renders(&mut self) -> bool {
        let outcomes = match self.worker.as_ref() {
            Some(worker) => worker.drain_completed(),
            None => return false,
        };
        if outcomes.is_empty() {
            return false;
        }
        let mut updated = false;
        for outcome in outcomes {
            if outcome.generation != self.render_generation {
                continue;
            }
            self.in_flight.remove(&outcome.key);
            if let Some(bmp) = outcome.bitmap {
                let _ = self.cache.insert(outcome.key, bmp);
            } else {
                self.failed_renders.insert(outcome.key);
            }
            updated = true;
        }
        updated
    }

    /// Request a page slot non-blockingly for Win32 `WM_PAINT`.
    ///
    /// Returns `Ready(bmp)` if cached, `Loading` after dispatching to the background worker thread,
    /// or `Failed` if rendering failed. Falls back to synchronous rendering only if async rendering
    /// was not enabled or thread creation failed.
    pub fn request_slot_async(&mut self, slot: PageSlot) -> SlotRenderState<'_> {
        let _ = self.poll_completed_renders();

        let (Ok(target_w), Ok(target_h)) = (u32::try_from(slot.width), u32::try_from(slot.height)) else {
            return SlotRenderState::Failed;
        };
        if target_w == 0 || target_h == 0 {
            return SlotRenderState::Failed;
        }

        let key = RenderKey { page: slot.index, width: target_w, height: target_h, rotation: self.rotation };
        if self.cache.get(key).is_some() {
            return match self.cache.get(key) {
                Some(bmp) => SlotRenderState::Ready(bmp),
                None => SlotRenderState::Loading,
            };
        }
        if self.failed_renders.contains(&key) {
            return SlotRenderState::Failed;
        }

        // Ensure background worker is running when a wakeup callback is configured.
        if self.worker.is_none()
            && let (Some(wakeup), LoadedContent::Document { bytes, .. }) = (self.wakeup.as_ref(), &self.content)
        {
            self.worker = AsyncRenderWorker::spawn(Arc::clone(bytes), Arc::clone(wakeup), self.render_generation);
        }

        if let Some(worker) = self.worker.as_ref() {
            if self.in_flight.insert(key) {
                worker.submit(self.render_generation, key, slot.scale);
            }
            return SlotRenderState::Loading;
        }

        // Fallback when async worker wasn't enabled (e.g. direct synchronous callers).
        match self.render_slot(slot) {
            Some(bmp) => SlotRenderState::Ready(bmp),
            None => SlotRenderState::Failed,
        }
    }

    /// Render synchronously or fetch from LRU cache the BGRA8 bitmap for `slot`.
    pub fn render_slot(&mut self, slot: PageSlot) -> Option<&BgraBitmap> {
        let target_w = u32::try_from(slot.width).ok()?;
        let target_h = u32::try_from(slot.height).ok()?;
        if target_w == 0 || target_h == 0 {
            return None;
        }
        let key = RenderKey { page: slot.index, width: target_w, height: target_h, rotation: self.rotation };
        if self.cache.get(key).is_some() {
            return self.cache.get(key);
        }

        let rotation = self.rotation;
        let LoadedContent::Document { bytes, sync_renderer, .. } = &mut self.content else {
            return None;
        };
        let renderer = sync_renderer.get_or_insert_with(|| Box::new(PageRenderer::new(Arc::clone(bytes), RenderConfig::default())));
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
        let raw_bmp = BgraBitmap { width: rendered.width, height: rendered.height, bgra };
        let final_bmp = rotate_bgra(&raw_bmp, rotation);
        self.cache.insert(key, final_bmp)
    }

    /// Drop cached page bitmaps and extracted text (called on `Unload`).
    pub fn clear_cache(&mut self) {
        self.cache.clear();
        self.text_cache.clear();
        self.in_flight.clear();
        self.failed_renders.clear();
    }

    fn bump_render_generation(&mut self) {
        self.render_generation = self.render_generation.wrapping_add(1).max(1);
        self.in_flight.clear();
        self.failed_renders.clear();
        if let Some(worker) = self.worker.as_ref() {
            worker.set_generation(self.render_generation);
        }
    }

    fn recompute_layout(&mut self) {
        if let LoadedContent::Document { pages, .. } = &self.content {
            self.layout = Layout::compute_with_options(pages, self.viewport_w, self.zoom, self.rotation, self.dpi);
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

impl Drop for PreviewSession {
    fn drop(&mut self) {
        self.shutdown_worker();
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
pub(crate) fn minimal_text_test_pdf(page_texts: &[&str]) -> Vec<u8> {
    let page_count = page_texts.len().max(1);
    let mut out = Vec::from(b"%PDF-1.4\n".as_slice());
    let mut offsets: Vec<usize> = vec![0]; // obj 0

    // obj 1: Catalog
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // obj 2: Pages
    let kids: String = (0..page_count).map(|i| format!("{} 0 R ", 4 + i * 2)).collect();
    offsets.push(out.len());
    out.extend_from_slice(format!("2 0 obj\n<< /Type /Pages /Count {page_count} /Kids [ {kids}] >>\nendobj\n").as_bytes());

    // obj 3: Built-in Helvetica Type1 font
    offsets.push(out.len());
    out.extend_from_slice(b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n");

    for (i, text) in page_texts.iter().enumerate() {
        let page_id = 4 + i * 2;
        let content_id = 5 + i * 2;
        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>\nendobj\n"
            )
            .as_bytes(),
        );
        let escaped = text.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
        let stream = format!("BT /F1 18 Tf 72 700 Td ({escaped}) Tj ET\n");
        offsets.push(out.len());
        out.extend_from_slice(format!("{content_id} 0 obj\n<< /Length {} >>\nstream\n", stream.len()).as_bytes());
        out.extend_from_slice(stream.as_bytes());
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
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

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
    fn hidpi_metrics_scale_toolbar_padding_and_fonts() {
        let d100 = DpiMetrics::new(96);
        let d125 = DpiMetrics::new(120);
        let d150 = DpiMetrics::new(144);
        let d200 = DpiMetrics::new(192);

        assert_eq!(d100.toolbar_height(), 36);
        assert_eq!(d125.toolbar_height(), 45);
        assert_eq!(d150.toolbar_height(), 54);
        assert_eq!(d200.toolbar_height(), 72);
        assert_eq!(d200.page_padding(), PAGE_PADDING * 2);
        assert_eq!(d200.ui_font_height(), d100.ui_font_height() * 2);
        // Zero DPI safely falls back to 96.
        assert_eq!(DpiMetrics::new(0).dpi(), BASE_DPI);
    }

    #[test]
    fn rotate_bgra_90_180_270_and_full_cycle() {
        // 2x3 bitmap with distinct pixels:
        // (0,0)=A (1,0)=B
        // (0,1)=C (1,1)=D
        // (0,2)=E (1,2)=F
        let a = [1, 0, 0, 255];
        let b = [2, 0, 0, 255];
        let c = [3, 0, 0, 255];
        let d = [4, 0, 0, 255];
        let e = [5, 0, 0, 255];
        let f = [6, 0, 0, 255];
        let mut bgra = Vec::new();
        for px in [a, b, c, d, e, f] {
            bgra.extend_from_slice(&px);
        }
        let orig = BgraBitmap { width: 2, height: 3, bgra };

        // 90° CW -> 3x2:
        // (0,0)=E (1,0)=C (2,0)=A
        // (0,1)=F (1,1)=D (2,1)=B
        let r90 = rotate_bgra(&orig, Rotation::Deg90);
        assert_eq!((r90.width, r90.height), (3, 2));
        let expected_90: Vec<u8> = [e, c, a, f, d, b].into_iter().flatten().collect();
        assert_eq!(r90.bgra, expected_90);

        // Four 90° rotations return exact original bitmap.
        let r180 = rotate_bgra(&r90, Rotation::Deg90);
        assert_eq!(r180, rotate_bgra(&orig, Rotation::Deg180));
        let r270 = rotate_bgra(&r180, Rotation::Deg90);
        assert_eq!(r270, rotate_bgra(&orig, Rotation::Deg270));
        let r360 = rotate_bgra(&r270, Rotation::Deg90);
        assert_eq!(r360, orig);
    }

    #[test]
    fn session_rotation_swaps_aspect_and_renders_rotated_bitmap() {
        let mut session = PreviewSession::from_bytes(Arc::new(minimal_test_pdf(1)));
        session.resize(600, 800);
        let slot0 = session.layout().slots[0];
        assert!(slot0.height > slot0.width, "initial letter page should be portrait");

        assert!(session.rotate_cw());
        assert_eq!(session.rotation(), Rotation::Deg90);
        let slot90 = session.layout().slots[0];
        assert!(slot90.width > slot90.height, "90° CW rotated letter page should be landscape");

        let bmp = session.render_slot(slot90).expect("rotated slot should render");
        assert!(bmp.width > bmp.height, "rendered BGRA bitmap must be landscape after 90° rotation");

        // Verify transform_page_rect maps top-left box onto top-right after 90° CW.
        let page = PageSize { width_pt: 612.0, height_pt: 792.0 };
        let tr = transform_page_rect([10.0, 20.0, 110.0, 40.0], page, Rotation::Deg90);
        assert!((tr[0] - 752.0).abs() < 1e-3);
        assert!((tr[1] - 10.0).abs() < 1e-3);
        assert!((tr[2] - 772.0).abs() < 1e-3);
        assert!((tr[3] - 110.0).abs() < 1e-3);
    }

    #[test]
    fn async_background_worker_renders_and_invokes_wakeup() {
        let _guard = crate::COM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let woken = Arc::new(AtomicBool::new(false));
        let woken_flag = Arc::clone(&woken);
        let wakeup: RenderWakeup = Arc::new(move || {
            woken_flag.store(true, Ordering::Release);
        });

        let mut session = PreviewSession::from_bytes(Arc::new(minimal_test_pdf(2)));
        session.enable_async_rendering(wakeup);
        session.resize(500, 700);
        let slot0 = session.layout().slots[0];

        // First call returns Loading without blocking on rasterization.
        assert!(matches!(session.request_slot_async(slot0), SlotRenderState::Loading));

        let deadline = Instant::now() + Duration::from_secs(5);
        while !woken.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(woken.load(Ordering::Acquire), "expected async worker to fire wakeup callback");
        assert!(session.poll_completed_renders());

        match session.request_slot_async(slot0) {
            SlotRenderState::Ready(bmp) => {
                assert!(bmp.width > 100 && bmp.height > 100);
                let has_blue = bmp.bgra.as_chunks::<4>().0.iter().any(|&[b, _g, r, _a]| b > 150 && r < 80);
                assert!(has_blue, "expected blue painted rectangle in async rendered BGRA bitmap");
            }
            SlotRenderState::Loading => panic!("expected Ready after poll_completed_renders"),
            SlotRenderState::Failed => panic!("unexpected render failure"),
        }

        session.shutdown_worker();
    }

    #[test]
    fn text_search_highlights_and_visible_page_copy() {
        let pdf = minimal_text_test_pdf(&["Invoice Alpha Total 420", "Receipt Beta Alpha Summary"]);
        let mut session = PreviewSession::from_bytes(Arc::new(pdf));
        session.resize(600, 700);

        // Ctrl+C visible page text
        let page1_text = session.visible_page_text().expect("page 1 text");
        assert!(page1_text.contains("Invoice"), "got: {page1_text:?}");
        assert!(page1_text.contains("420"), "got: {page1_text:?}");

        // Ctrl+F inline search across pages (case-insensitive)
        assert!(session.open_search());
        let matches = session.set_search_query("alpha");
        assert_eq!(matches, 2, "expected 1 match per page");
        assert_eq!(session.active_search_match_index(), Some(0));

        let slot0 = session.layout().slots[0];
        let hl0 = session.page_highlight_rects(slot0);
        assert!(!hl0.is_empty(), "expected highlight rect on page 1");
        assert!(hl0[0].1, "first match should be active");

        // Next match jumps to page 2
        assert!(session.next_search_match());
        assert_eq!(session.active_search_match_index(), Some(1));
        assert_eq!(session.current_page_index(), Some(1));

        let page2_text = session.visible_page_text().expect("page 2 text");
        assert!(page2_text.contains("Receipt"), "got: {page2_text:?}");

        // Prev match wraps back to match 0
        assert!(session.prev_search_match());
        assert_eq!(session.active_search_match_index(), Some(0));
    }

    #[test]
    fn toolbar_and_search_bar_hit_testing() {
        let mut session = PreviewSession::from_bytes(Arc::new(minimal_test_pdf(3)));
        session.set_dpi(144); // 150% HiDPI
        session.resize(900, 800);

        let tb = session.toolbar_layout();
        assert_eq!(tb.page_label, "Page 1 / 3");
        // PrevPage is disabled on page 1, NextPage is enabled.
        let prev_btn = tb.buttons.iter().find(|b| b.action == ToolbarAction::PrevPage).expect("Prev button");
        assert!(!prev_btn.enabled);
        assert_eq!(tb.hit_test(prev_btn.rect.left + 2, prev_btn.rect.top + 2), None);

        let next_btn = tb.buttons.iter().find(|b| b.action == ToolbarAction::NextPage).expect("Next button");
        assert!(next_btn.enabled);
        assert_eq!(tb.hit_test(next_btn.rect.left + 2, next_btn.rect.top + 2), Some(ToolbarAction::NextPage));

        let open_btn = tb.buttons.iter().find(|b| b.action == ToolbarAction::OpenInPdfCraft).expect("Open button");
        assert!(open_btn.primary);
        assert_eq!(open_btn.label, "Open in FerricPDF");
        assert_eq!(tb.hit_test(open_btn.rect.left + 2, open_btn.rect.top + 2), Some(ToolbarAction::OpenInPdfCraft));

        // Search bar hit test
        assert!(session.open_search());
        let sb = session.search_bar_layout().expect("search bar layout");
        let close_btn = sb.buttons.iter().find(|b| b.action == SearchAction::Close).expect("Close button");
        assert_eq!(sb.hit_test(close_btn.rect.left + 2, close_btn.rect.top + 2), Some(SearchAction::Close));
    }

    #[test]
    fn cover_thumbnail_renders_bounded_sharp_bgra() {
        let pdf = Arc::new(minimal_test_pdf(2));
        let thumb = render_cover_thumbnail(Arc::clone(&pdf), 256).expect("thumbnail should render");
        assert!(thumb.width > 0 && thumb.width <= 256);
        assert!(thumb.height > 0 && thumb.height <= 256);
        assert!(thumb.height > thumb.width, "portrait page thumbnail preserves aspect ratio");
        assert_eq!(thumb.bgra.len(), (thumb.width * thumb.height * 4) as usize);
        let has_blue = thumb.bgra.as_chunks::<4>().0.iter().any(|&[b, _g, r, a]| b > 150 && r < 80 && a == 255);
        assert!(has_blue, "expected painted cover content with opaque alpha");

        // Invalid PDF or zero size returns None cleanly.
        assert!(render_cover_thumbnail(pdf, 0).is_none());
        assert!(render_cover_thumbnail(Arc::new(b"not a pdf".to_vec()), 128).is_none());
    }

    #[test]
    fn resolve_exe_and_stage_stream_temp_copy() {
        let temp_base = std::env::temp_dir().join(format!("pdfcraft-preview-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_base);
        let dll_dir = temp_base.join("dll");
        let local_app = temp_base.join("local");
        let app_dir = local_app.join("Programs").join("FerricPDF");
        std::fs::create_dir_all(&dll_dir).expect("mkdir dll");
        std::fs::create_dir_all(&app_dir).expect("mkdir app");

        let app_exe = app_dir.join("ferricpdf.exe");
        std::fs::write(&app_exe, b"exe").expect("write app exe");
        assert_eq!(resolve_pdfcraft_exe(Some(&dll_dir), Some(&local_app)), Some(app_exe.clone()));

        // Sibling next to DLL takes priority over LocalAppData.
        let sibling_exe = dll_dir.join("ferricpdf.exe");
        std::fs::write(&sibling_exe, b"exe").expect("write sibling exe");
        assert_eq!(resolve_pdfcraft_exe(Some(&dll_dir), Some(&local_app)), Some(sibling_exe));

        // Stream handoff writes into `<temp>\PdfCraftPreview\preview-*.pdf`.
        let pdf = minimal_test_pdf(1);
        let staged = prepare_launch_pdf_path(None, &pdf, &temp_base).expect("stage stream pdf");
        assert!(staged.is_file());
        assert!(staged.parent().is_some_and(|p| p.ends_with("PdfCraftPreview")));
        assert_eq!(std::fs::read(&staged).expect("read staged"), pdf);

        // Local file path is returned directly without copying.
        let direct = prepare_launch_pdf_path(Some(&staged), &pdf, &temp_base).expect("direct path");
        assert_eq!(direct, staged);

        let _ = std::fs::remove_dir_all(&temp_base);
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
        let k = |page| RenderKey { page, width: 8, height: 8, rotation: Rotation::Deg0 };
        cache.insert(k(0), mk());
        cache.insert(k(1), mk());
        assert_eq!(cache.len(), 2);
        // Touch page 0 so page 1 becomes LRU.
        assert!(cache.get(k(0)).is_some());
        cache.insert(k(2), mk());
        assert_eq!(cache.len(), 2);
        assert!(cache.get(k(0)).is_some());
        assert!(cache.get(k(1)).is_none());
        assert!(cache.get(k(2)).is_some());
    }
}
