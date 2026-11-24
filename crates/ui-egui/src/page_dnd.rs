//! Light-Table page management: thumbnail zoom slider (`50%–150%`), cross-tab drag-and-drop
//! page transfer with floating drag badge, and 1-click quick extraction to a folder or Desktop.

use std::path::{Path, PathBuf};

use egui::{Align, Color32, CornerRadius, Id, LayerId, Layout, Order, Pos2, Rect, Sense, Stroke, pos2, vec2};
use pdfcraft_engine::{DocId, Edit, FieldConflicts, Session};

use crate::files::{file_stem_from_user, strip_pdf};
use crate::icons;
use crate::theme::{self, Tokens};

/// Minimum Pages-panel thumbnail scale (`50%`).
pub const THUMB_SCALE_MIN: f32 = 0.5;
/// Maximum Pages-panel thumbnail scale (`150%`).
pub const THUMB_SCALE_MAX: f32 = 1.5;
/// Default Pages-panel thumbnail scale (`100%`).
pub const THUMB_SCALE_DEFAULT: f32 = 1.0;
/// Base thumbnail width (logical points) at `100%`.
pub const THUMB_BASE_WIDTH: f32 = 150.0;
const THUMB_SCALE_STEP: f32 = 0.1;

/// Clamp a thumbnail zoom factor safely into [`THUMB_SCALE_MIN`]..=[`THUMB_SCALE_MAX`].
pub fn clamp_thumb_scale(scale: f32) -> f32 {
    if scale.is_finite() { scale.clamp(THUMB_SCALE_MIN, THUMB_SCALE_MAX) } else { THUMB_SCALE_DEFAULT }
}

/// Compute logical thumbnail width inside the Pages panel for a given `available_width` and `thumb_scale`.
pub fn thumbnail_width(available_width: f32, thumb_scale: f32) -> f32 {
    let scale = clamp_thumb_scale(thumb_scale);
    let max_fit = (available_width - 28.0).max(48.0);
    (THUMB_BASE_WIDTH * scale).min(max_fit).max(48.0)
}

/// Sleek compact thumbnail zoom header bar (`50%–150%`) for the Pages side panel.
///
/// Includes `-` / slider / `+` controls and a clickable percentage badge that resets to `100%`.
/// Returns `true` when `thumb_scale` changed.
pub fn thumbnail_size_bar(ui: &mut egui::Ui, thumb_scale: &mut f32, t: &Tokens) -> bool {
    *thumb_scale = clamp_thumb_scale(*thumb_scale);
    let before = *thumb_scale;

    egui::Frame::NONE
        .fill(t.chrome)
        .stroke(Stroke::new(1.0, t.divider))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let can_smaller = *thumb_scale > THUMB_SCALE_MIN + 1e-3;
                if ui.add_enabled_ui(can_smaller, |ui| icons::button(ui, "zoom-out", 20.0, false, "Smaller thumbnails")).inner.clicked() {
                    *thumb_scale = clamp_thumb_scale((*thumb_scale - THUMB_SCALE_STEP).clamp(THUMB_SCALE_MIN, THUMB_SCALE_MAX));
                }

                let pct_w = 38.0;
                let slider_w = (ui.available_width() - 20.0 - pct_w - 12.0).max(52.0);
                ui.scope(|ui| {
                    ui.spacing_mut().slider_width = slider_w;
                    let w = &mut ui.visuals_mut().widgets;
                    w.inactive.bg_fill = t.hover;
                    w.inactive.bg_stroke = Stroke::new(1.0, t.border);
                    let resp = ui.add(egui::Slider::new(thumb_scale, THUMB_SCALE_MIN..=THUMB_SCALE_MAX).show_value(false));
                    resp.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), f64::from(*thumb_scale * 100.0), "Thumbnail size"));
                });

                let can_larger = *thumb_scale < THUMB_SCALE_MAX - 1e-3;
                if ui.add_enabled_ui(can_larger, |ui| icons::button(ui, "zoom-in", 20.0, false, "Larger thumbnails")).inner.clicked() {
                    *thumb_scale = clamp_thumb_scale((*thumb_scale + THUMB_SCALE_STEP).clamp(THUMB_SCALE_MIN, THUMB_SCALE_MAX));
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let pct = (*thumb_scale * 100.0).round() as u32;
                    let label = format!("{pct}%");
                    let resp = ui
                        .add(
                            egui::Label::new(egui::RichText::new(label).font(theme::medium(11.5)).color(t.text_muted))
                                .selectable(false)
                                .sense(Sense::click()),
                        )
                        .on_hover_text("Reset thumbnail size to 100%");
                    if theme::hand(resp).clicked() {
                        *thumb_scale = THUMB_SCALE_DEFAULT;
                    }
                });
            });
        });

    *thumb_scale = clamp_thumb_scale(*thumb_scale);
    (*thumb_scale - before).abs() > 1e-4
}

// ───────────────────────────────────────────────────────────────────────────── Cross-Tab Page Drag

/// Active payload carried while dragging one or more page thumbnails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageDragPayload {
    pub source_doc: DocId,
    /// Sorted, deduplicated 0-based page indices being dragged.
    pub pages: Vec<usize>,
    /// Display name of the source document (shown in tooltips / badges).
    pub source_name: String,
}

/// Completed cross-tab page drop ready to apply via [`apply_page_transfer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageTransferRequest {
    pub source_doc: DocId,
    pub pages: Vec<usize>,
    pub target_doc: DocId,
    /// 0-based page position in `target_doc` where pages should be inserted (`None` = append at end).
    pub insert_at: Option<usize>,
}

/// Outcome of a successful [`apply_page_transfer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageTransferResult {
    pub target_doc: DocId,
    pub inserted_at: usize,
    pub inserted_count: usize,
    pub new_page_count: usize,
}

/// Cross-tab page drag-and-drop state shared between the Pages panel and the tab strip.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageDragState {
    /// Currently dragged pages, or `None` when idle.
    pub active: Option<PageDragPayload>,
    /// Destination tab currently under the pointer while dragging.
    pub hovered_tab: Option<DocId>,
    /// Display name of the hovered destination tab (for the floating badge hint).
    pub hovered_tab_name: Option<String>,
    /// Optional insertion index inside the target document (`None` = append at end).
    pub insert_at: Option<usize>,
}

impl PageDragState {
    /// Begin dragging `pages` (0-based) from `source_doc`. Empty selections are ignored.
    pub fn begin(&mut self, source_doc: DocId, mut pages: Vec<usize>, source_name: impl Into<String>) {
        pages.sort_unstable();
        pages.dedup();
        if pages.is_empty() {
            return;
        }
        self.active = Some(PageDragPayload { source_doc, pages, source_name: source_name.into() });
        self.hovered_tab = None;
        self.hovered_tab_name = None;
        self.insert_at = None;
    }

    /// Whether a page drag is currently active.
    pub fn is_dragging(&self) -> bool {
        self.active.is_some()
    }

    /// Cancel an active page drag cleanly.
    pub fn cancel(&mut self) {
        self.active = None;
        self.hovered_tab = None;
        self.hovered_tab_name = None;
        self.insert_at = None;
    }

    /// Clear active drag if its source document tab was closed.
    pub fn on_tab_closed(&mut self, closed_doc: DocId) {
        if self.active.as_ref().is_some_and(|p| p.source_doc == closed_doc) {
            self.cancel();
        }
        if self.hovered_tab == Some(closed_doc) {
            self.hovered_tab = None;
            self.hovered_tab_name = None;
        }
    }

    /// Hit-test a document tab rect as a potential drop target during a page drag.
    ///
    /// When the pointer hovers a different open tab, paints an accent drop highlight around
    /// `tab_rect`, records `hovered_tab`, and returns `true`.
    pub fn hover_tab(&mut self, target_doc: DocId, target_name: &str, tab_rect: Rect, ui: &egui::Ui, t: &Tokens) -> bool {
        let Some(payload) = &self.active else { return false };
        if target_doc == payload.source_doc {
            return false;
        }
        let pointer = ui.input(|i| i.pointer.interact_pos());
        if pointer.is_some_and(|pos| tab_rect.contains(pos)) {
            self.hovered_tab = Some(target_doc);
            self.hovered_tab_name = Some(target_name.to_string());
            ui.painter().rect(
                tab_rect,
                CornerRadius::same(6),
                t.accent_soft.gamma_multiply(0.75),
                Stroke::new(2.0, t.accent),
                egui::StrokeKind::Inside,
            );
            return true;
        }
        false
    }

    /// Finalize the current frame for cross-tab page drag-and-drop:
    /// - Paints the floating `"Dragging N pages"` badge near the pointer while active.
    /// - Emits a [`PageTransferRequest`] when released over a hovered target tab.
    /// - Cancels cleanly on Escape or release outside a valid drop target.
    pub fn finish_frame(&mut self, ctx: &egui::Context, t: &Tokens) -> Option<PageTransferRequest> {
        let payload = self.active.as_ref()?;
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.cancel();
            return None;
        }

        let pointer = ctx.input(|i| i.pointer.interact_pos());
        let primary_down = ctx.input(|i| i.pointer.primary_down());

        if let Some(pos) = pointer {
            paint_drag_badge(ctx, t, pos, payload.pages.len(), self.hovered_tab_name.as_deref());
        }

        if !primary_down {
            let target = self.hovered_tab.take();
            let insert_at = self.insert_at.take();
            self.hovered_tab_name = None;
            let payload = self.active.take()?;
            if let Some(target_doc) = target
                && target_doc != payload.source_doc
            {
                return Some(PageTransferRequest { source_doc: payload.source_doc, pages: payload.pages, target_doc, insert_at });
            }
            return None;
        }

        // Reset per-frame tab hover state after painting so next frame re-evaluates fresh tab rects.
        self.hovered_tab = None;
        self.hovered_tab_name = None;
        ctx.request_repaint();
        None
    }
}

/// Text displayed inside the floating drag badge.
pub fn drag_badge_text(page_count: usize) -> String {
    if page_count == 1 { "Dragging 1 page".into() } else { format!("Dragging {page_count} pages") }
}

/// Paint a crisp floating badge (`"Dragging N pages"`) near the pointer on the Tooltip layer.
pub fn paint_drag_badge(ctx: &egui::Context, t: &Tokens, pointer: Pos2, page_count: usize, drop_target_name: Option<&str>) {
    let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::new("pdfcraft-page-dnd-badge")));
    let title = drag_badge_text(page_count);
    let title_font = theme::semibold(12.0);
    let sub_font = theme::regular(11.0);
    let subtitle = drop_target_name.map(|name| format!("Copy to {name}"));

    let title_galley = painter.layout_no_wrap(title, title_font, Color32::WHITE);
    let sub_galley = subtitle.map(|s| painter.layout_no_wrap(s, sub_font, t.text_muted));

    let pad_x = 10.0;
    let pad_y = 6.0;
    let content_w = title_galley.size().x.max(sub_galley.as_ref().map_or(0.0, |g| g.size().x));
    let content_h = title_galley.size().y + sub_galley.as_ref().map_or(0.0, |g| g.size().y + 2.0);
    let pill = Rect::from_min_size(pointer + vec2(14.0, 14.0), vec2(content_w + pad_x * 2.0, content_h + pad_y * 2.0));

    let has_target = sub_galley.is_some();
    let fill = if has_target { t.accent } else { t.card };
    let stroke = Stroke::new(1.25, t.accent);
    let title_color = if has_target { Color32::WHITE } else { t.text };

    // Subtle elevation shadow.
    painter.rect_filled(pill.translate(vec2(0.0, 2.0)), CornerRadius::same(8), Color32::from_black_alpha(45));
    painter.rect(pill, CornerRadius::same(8), fill, stroke, egui::StrokeKind::Inside);

    let text_x = pill.left() + pad_x;
    let title_y = pill.top() + pad_y;
    painter.galley(pos2(text_x, title_y), title_galley, title_color);
    if let Some(sub) = sub_galley {
        let sub_color = if has_target { Color32::from_rgba_unmultiplied(255, 255, 255, 220) } else { t.text_muted };
        painter.galley(pos2(text_x, title_y + 16.0), sub, sub_color);
    }
}

/// Insert `pages` (0-based) from `source_doc` into `target_doc` at `insert_at` (or appended at the
/// end when `None`) as a **single undoable edit** via `pdfcraft_engine`.
///
/// Preserves source page contents, annotations, and form fields (renaming conflicting fields when
/// copying across different documents, or merging when duplicating within the same document).
pub fn apply_page_transfer(
    session: &mut Session,
    source_doc: DocId,
    pages: &[usize],
    target_doc: DocId,
    insert_at: Option<usize>,
) -> Result<PageTransferResult, String> {
    let mut clean_pages: Vec<usize> = pages.to_vec();
    clean_pages.sort_unstable();
    clean_pages.dedup();
    if clean_pages.is_empty() {
        return Err("Select at least one page to transfer.".into());
    }

    let (source_name, source_bytes, source_encrypted, source_page_count) = {
        let src = session.get(source_doc).ok_or_else(|| "Source document is no longer open.".to_string())?;
        if !src.allows_assembly() {
            return Err("Source document permissions do not allow copying pages.".into());
        }
        (src.name.clone(), std::sync::Arc::clone(&src.bytes), src.password.is_some(), src.info.pages.len())
    };

    if let Some(&bad) = clean_pages.iter().find(|&&p| p >= source_page_count) {
        return Err(format!("Page {} is out of range (source has {} pages).", bad + 1, source_page_count));
    }

    let target_page_count = {
        let dst = session.get(target_doc).ok_or_else(|| "Target document is no longer open.".to_string())?;
        if let Some(reason) = &dst.read_only_reason {
            return Err(format!("Target document is read-only: {reason}"));
        }
        if !dst.allows_assembly() {
            return Err("Target document permissions do not allow inserting pages.".into());
        }
        dst.info.pages.len()
    };

    let at = insert_at.unwrap_or(target_page_count).min(target_page_count);
    let field_conflicts = if source_doc == target_doc { FieldConflicts::Merge } else { FieldConflicts::Rename };

    // If the source PDF was opened with a password, extract decrypted bytes of the selected pages
    // first so `Edit::InsertPagesFrom` can import them cleanly in a single undoable step.
    let edit = if source_encrypted {
        let extracted = session.extract(source_doc, &clean_pages).map_err(|e| format!("Could not prepare pages from {source_name}: {e}"))?;
        Edit::InsertPagesFrom { name: source_name, bytes: extracted, pages: None, at, field_conflicts }
    } else {
        Edit::InsertPagesFrom { name: source_name, bytes: source_bytes, pages: Some(clean_pages.clone()), at, field_conflicts }
    };

    session.apply(target_doc, edit).map_err(|e| format!("Could not insert pages: {e}"))?;
    let new_page_count = session.get(target_doc).map_or(target_page_count + clean_pages.len(), |d| d.info.pages.len());

    Ok(PageTransferResult { target_doc, inserted_at: at, inserted_count: clean_pages.len(), new_page_count })
}

// ───────────────────────────────────────────────────────────────────────────── Quick Extract to Disk

/// Locate the user's Desktop folder on Windows, macOS, and Linux, if it exists.
pub fn default_desktop_dir() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).or_else(|| std::env::var_os("HOME")).map(PathBuf::from)?;
    let desktop = home.join("Desktop");
    desktop.is_dir().then_some(desktop)
}

/// Build a platform-safe default file name for extracted pages (1-based page labels).
pub fn suggested_extract_filename(doc_name: &str, pages: &[usize]) -> String {
    let raw_stem = strip_pdf(doc_name);
    let stem = file_stem_from_user(raw_stem);
    let base = if stem.is_empty() { "document".to_string() } else { stem };

    let mut clean: Vec<usize> = pages.to_vec();
    clean.sort_unstable();
    clean.dedup();

    match clean.as_slice() {
        [] => format!("{base} (extract).pdf"),
        [p] => format!("{base} (page {}).pdf", p + 1),
        [first, .., last] if clean.windows(2).all(|w| w[1] == w[0] + 1) => format!("{base} (pages {}-{}).pdf", first + 1, last + 1),
        many => format!("{base} ({} pages).pdf", many.len()),
    }
}

/// Return a collision-free path inside `target_dir`, appending `(2)`, `(3)`, … if `filename` already exists.
pub fn unique_output_path(target_dir: &Path, filename: &str) -> PathBuf {
    let candidate = target_dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let stem = strip_pdf(filename);
    for n in 2..=10_000usize {
        let next = target_dir.join(format!("{stem} ({n}).pdf"));
        if !next.exists() {
            return next;
        }
    }
    candidate
}

/// Extract `pages` (0-based) from `doc_id` into a standalone clean PDF and write it atomically to
/// `target_dir`, returning the exact created [`PathBuf`] (suitable for an instant toast with
/// *"Reveal in Explorer"*).
#[cfg(not(target_arch = "wasm32"))]
pub fn extract_pages_to_path(
    session: &Session,
    doc_id: DocId,
    pages: &[usize],
    target_dir: &Path,
    custom_filename: Option<&str>,
) -> Result<PathBuf, String> {
    let mut clean_pages: Vec<usize> = pages.to_vec();
    clean_pages.sort_unstable();
    clean_pages.dedup();
    if clean_pages.is_empty() {
        return Err("Select at least one page to extract.".into());
    }
    if !target_dir.is_dir() {
        return Err(format!("Destination folder does not exist: {}", target_dir.display()));
    }

    let doc = session.get(doc_id).ok_or_else(|| "Document is no longer open.".to_string())?;
    let page_count = doc.info.pages.len();
    if let Some(&bad) = clean_pages.iter().find(|&&p| p >= page_count) {
        return Err(format!("Page {} is out of range (document has {} pages).", bad + 1, page_count));
    }

    let filename = match custom_filename.map(file_stem_from_user).filter(|s| !s.is_empty()) {
        Some(stem) => format!("{stem}.pdf"),
        None => suggested_extract_filename(&doc.name, &clean_pages),
    };

    let bytes = session.extract(doc_id, &clean_pages).map_err(|e| format!("Could not extract pages: {e}"))?;
    let dest = unique_output_path(target_dir, &filename);
    crate::editing::write_atomically(&dest.to_string_lossy(), &bytes).map_err(|e| format!("Could not write {}: {e}", dest.display()))?;
    Ok(dest)
}

/// Web builds cannot write directly to a local folder path.
#[cfg(target_arch = "wasm32")]
pub fn extract_pages_to_path(
    _session: &Session,
    _doc_id: DocId,
    _pages: &[usize],
    _target_dir: &Path,
    _custom_filename: Option<&str>,
) -> Result<PathBuf, String> {
    Err("Extracting directly to a folder is only available in the desktop app.".into())
}

/// Convenience wrapper for extracting selected pages directly to the user's Desktop folder.
pub fn extract_pages_to_desktop(session: &Session, doc_id: DocId, pages: &[usize]) -> Result<PathBuf, String> {
    let desktop = default_desktop_dir().ok_or_else(|| "Could not locate your Desktop folder.".to_string())?;
    extract_pages_to_path(session, doc_id, pages, &desktop, None)
}

/// Build the platform command for revealing an extracted PDF in File Explorer / Finder.
#[cfg(not(target_arch = "wasm32"))]
pub fn reveal_command_for(platform: &str, path: &Path) -> Result<(&'static str, Vec<std::ffi::OsString>), String> {
    match platform {
        "windows" => {
            let mut arg = std::ffi::OsString::from("/select,");
            arg.push(path);
            Ok(("explorer.exe", vec![arg]))
        }
        "macos" => Ok(("open", vec!["-R".into(), path.as_os_str().into()])),
        "linux" | "freebsd" => {
            let parent = path.parent().ok_or_else(|| "Extracted file has no parent folder.".to_string())?;
            Ok(("xdg-open", vec![parent.as_os_str().into()]))
        }
        _ => Err("Revealing files is not supported on this platform.".into()),
    }
}

/// Reveal an extracted file in Windows File Explorer, macOS Finder, or the Linux file manager.
#[cfg(not(target_arch = "wasm32"))]
pub fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    let abs = std::path::absolute(path).map_err(|e| e.to_string())?;
    if !abs.try_exists().map_err(|e| e.to_string())? {
        return Err("The extracted file no longer exists.".into());
    }
    let (program, args) = reveal_command_for(std::env::consts::OS, &abs)?;
    std::process::Command::new(program).args(&args).spawn().map(|_| ()).map_err(|e| format!("Could not reveal file ({program}): {e}"))
}

#[cfg(target_arch = "wasm32")]
pub fn reveal_in_file_manager(_path: &Path) -> Result<(), String> {
    Err("Revealing files is only available in the desktop app.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_render::{PageRenderer, RenderConfig, RenderRequest, RequestKind};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-page-dnd-{label}-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_multi_page_text_pdf(session: &mut Session, name: &str, page_texts: &[&str]) -> DocId {
        let first = session.create_from_text(name, page_texts[0]).unwrap();
        let doc_id = session.open(name, None, first, None).unwrap();
        for (idx, text) in page_texts.iter().enumerate().skip(1) {
            let next_bytes = session.create_from_text(&format!("{name}-p{}", idx + 1), text).unwrap();
            session
                .apply(
                    doc_id,
                    Edit::InsertPagesFrom {
                        name: format!("p{idx}.pdf"),
                        bytes: next_bytes,
                        pages: None,
                        at: idx,
                        field_conflicts: FieldConflicts::Rename,
                    },
                )
                .unwrap();
        }
        doc_id
    }

    fn page_plain_text(bytes: &std::sync::Arc<Vec<u8>>, page: usize) -> String {
        let mut renderer = PageRenderer::new(std::sync::Arc::clone(bytes), RenderConfig::default());
        renderer
            .render(RenderRequest { page, kind: RequestKind::Text, tile: None, scale: 1.0, tag: 0, preview: false })
            .text
            .map(|t| t.plain_text())
            .unwrap_or_default()
    }

    #[test]
    fn thumbnail_scale_clamps_and_computes_clean_width() {
        assert_eq!(clamp_thumb_scale(0.1), THUMB_SCALE_MIN);
        assert_eq!(clamp_thumb_scale(3.0), THUMB_SCALE_MAX);
        assert_eq!(clamp_thumb_scale(f32::NAN), THUMB_SCALE_DEFAULT);
        assert!((thumbnail_width(300.0, 0.5) - 75.0).abs() < 0.01);
        assert!((thumbnail_width(300.0, 1.0) - 150.0).abs() < 0.01);
        assert!((thumbnail_width(300.0, 1.5) - 225.0).abs() < 0.01);
        // Narrow panel caps thumbnail cleanly within available width.
        assert!(thumbnail_width(140.0, 1.5) <= 112.01);
    }

    #[test]
    fn cross_tab_page_transfer_inserts_pages_as_single_undoable_edit() {
        let mut session = Session::new();
        let src = make_multi_page_text_pdf(&mut session, "source.pdf", &["SOURCE_ONE", "SOURCE_TWO", "SOURCE_THREE"]);
        let dst = make_multi_page_text_pdf(&mut session, "target.pdf", &["TARGET_ALPHA", "TARGET_BETA"]);

        // Drag pages [0, 2] (pages 1 and 3) from source into target at index 1 (between ALPHA and BETA).
        let res = apply_page_transfer(&mut session, src, &[2, 0, 2], dst, Some(1)).unwrap();
        assert_eq!(res.target_doc, dst);
        assert_eq!(res.inserted_at, 1);
        assert_eq!(res.inserted_count, 2);
        assert_eq!(res.new_page_count, 4);

        let dst_doc = session.get(dst).unwrap();
        assert_eq!(dst_doc.info.pages.len(), 4);
        assert!(page_plain_text(&dst_doc.bytes, 0).contains("TARGET_ALPHA"));
        assert!(page_plain_text(&dst_doc.bytes, 1).contains("SOURCE_ONE"));
        assert!(page_plain_text(&dst_doc.bytes, 2).contains("SOURCE_THREE"));
        assert!(page_plain_text(&dst_doc.bytes, 3).contains("TARGET_BETA"));

        // Single undo reverts BOTH inserted pages cleanly back to the original 2 pages!
        assert!(dst_doc.can_undo().is_some());
        session.undo(dst).unwrap();
        let after_undo = session.get(dst).unwrap();
        assert_eq!(after_undo.info.pages.len(), 2);
        assert!(page_plain_text(&after_undo.bytes, 0).contains("TARGET_ALPHA"));
        assert!(page_plain_text(&after_undo.bytes, 1).contains("TARGET_BETA"));

        // Source document remains untouched (3 pages).
        assert_eq!(session.get(src).unwrap().info.pages.len(), 3);
    }

    #[test]
    fn page_transfer_rejects_empty_and_out_of_range_selections() {
        let mut session = Session::new();
        let src = make_multi_page_text_pdf(&mut session, "src.pdf", &["A", "B"]);
        let dst = make_multi_page_text_pdf(&mut session, "dst.pdf", &["X"]);

        assert!(apply_page_transfer(&mut session, src, &[], dst, None).is_err());
        assert!(apply_page_transfer(&mut session, src, &[5], dst, None).is_err());
        assert!(apply_page_transfer(&mut session, DocId(9999), &[0], dst, None).is_err());
    }

    #[test]
    fn quick_extract_writes_standalone_valid_pdf_atomically_and_avoids_overwrite() {
        let mut session = Session::new();
        let doc = make_multi_page_text_pdf(&mut session, "Quarterly Report.pdf", &["COVER_PAGE", "EXECUTIVE_SUMMARY", "FINANCIAL_TABLE"]);
        let dir = make_temp_dir("extract");

        // Extract pages 1 and 2 (0-based [1, 2]) to folder.
        let first_path = extract_pages_to_path(&session, doc, &[1, 2], &dir, None).unwrap();
        assert!(first_path.is_file());
        assert_eq!(first_path.file_name().unwrap().to_string_lossy(), "Quarterly Report (pages 2-3).pdf");

        let extracted_bytes = std::sync::Arc::new(std::fs::read(&first_path).unwrap());
        let extracted_id = session.open("check.pdf", None, std::sync::Arc::clone(&extracted_bytes), None).unwrap();
        assert_eq!(session.get(extracted_id).unwrap().info.pages.len(), 2);
        assert!(page_plain_text(&extracted_bytes, 0).contains("EXECUTIVE_SUMMARY"));
        assert!(page_plain_text(&extracted_bytes, 1).contains("FINANCIAL_TABLE"));

        // Extracting the same pages again gets a unique (2) suffix instead of clobbering.
        let second_path = extract_pages_to_path(&session, doc, &[1, 2], &dir, None).unwrap();
        assert_ne!(first_path, second_path);
        assert_eq!(second_path.file_name().unwrap().to_string_lossy(), "Quarterly Report (pages 2-3) (2).pdf");
        assert!(second_path.is_file());

        // Custom filename is sanitized cleanly (cannot escape target_dir).
        let custom = extract_pages_to_path(&session, doc, &[0], &dir, Some("../../Summary.PDF")).unwrap();
        assert_eq!(custom.parent().unwrap(), dir.as_path());
        assert_eq!(custom.file_name().unwrap().to_string_lossy(), ".._.._Summary.pdf");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn suggested_filenames_and_drag_badge_text_format_cleanly() {
        assert_eq!(drag_badge_text(1), "Dragging 1 page");
        assert_eq!(drag_badge_text(4), "Dragging 4 pages");
        assert_eq!(suggested_extract_filename("Lease.pdf", &[0]), "Lease (page 1).pdf");
        assert_eq!(suggested_extract_filename("Lease.pdf", &[1, 2, 3]), "Lease (pages 2-4).pdf");
        assert_eq!(suggested_extract_filename("Lease.pdf", &[0, 2, 5]), "Lease (3 pages).pdf");
    }

    #[test]
    fn page_drag_state_tracks_begin_hover_cancel_and_renders_widgets() {
        let mut drag = PageDragState::default();
        drag.begin(DocId(1), vec![3, 1, 3], "a.pdf");
        assert!(drag.is_dragging());
        assert_eq!(drag.active.as_ref().unwrap().pages, vec![1, 3]);

        // Closing source tab cancels drag cleanly.
        drag.on_tab_closed(DocId(1));
        assert!(!drag.is_dragging());

        // Headless egui render check for thumbnail_size_bar & floating badge.
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeKind::Dark);
        egui_extras::install_image_loaders(&ctx);
        let t = Tokens::for_kind(crate::theme::ThemeKind::Dark);
        let mut scale = 1.0;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = thumbnail_size_bar(ui, &mut scale, &t);
            paint_drag_badge(ui.ctx(), &t, pos2(100.0, 120.0), 3, Some("target.pdf"));
        });
        out.textures_delta.clear();
        assert!((THUMB_SCALE_MIN..=THUMB_SCALE_MAX).contains(&scale));
    }
}
