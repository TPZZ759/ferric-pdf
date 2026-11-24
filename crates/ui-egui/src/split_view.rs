//! Split View engine & layout: view two independent locations of the same PDF side-by-side
//! (e.g. page 3 beside page 45) or compare two different open tabs, with a draggable divider,
//! optional synchronized scrolling, pane swapping, orientation flipping, and dual-monitor
//! "Open Tab in New Window" tear-off.

use std::ffi::OsString;

use egui::{Align, Align2, Color32, CornerRadius, Id, Layout, Rect, Response, Sense, Stroke, Vec2, pos2, vec2};
use pdfcraft_engine::DocId;
use pdfcraft_render::DocInfo;

use crate::canvas::{DocView, ViewDefaults};
use crate::icons;
use crate::theme::{self, Tokens};

/// Minimum fraction of the canvas allocated to the primary pane.
pub const MIN_SPLIT_RATIO: f32 = 0.2;
/// Maximum fraction of the canvas allocated to the primary pane.
pub const MAX_SPLIT_RATIO: f32 = 0.8;
/// Default equal 50/50 split ratio.
pub const DEFAULT_SPLIT_RATIO: f32 = 0.5;
/// Width (horizontal split) or height (vertical split) of the interactive divider strip.
pub const DIVIDER_THICKNESS: f32 = 6.0;
/// Height of the secondary split pane's compact header strip.
pub const HEADER_HEIGHT: f32 = 32.0;

/// How the primary and secondary panes are arranged inside the document canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitOrientation {
    /// Side-by-side: primary on the left, secondary on the right.
    #[default]
    Horizontal,
    /// Stacked: primary on top, secondary on the bottom.
    Vertical,
}

impl SplitOrientation {
    /// Flip between horizontal (side-by-side) and vertical (top/bottom) splits.
    pub fn toggle(self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }

    /// Short UI description of this orientation.
    pub fn label(self) -> &'static str {
        match self {
            Self::Horizontal => "Side-by-side",
            Self::Vertical => "Top and bottom",
        }
    }

    /// Lucide icon name representing this split layout.
    pub fn icon(self) -> &'static str {
        match self {
            Self::Horizontal => "columns-2",
            Self::Vertical => "rows-3",
        }
    }
}

/// Persisted split-view layout preferences stored alongside the docking workspace.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SplitLayoutPrefs {
    pub orientation: SplitOrientation,
    pub ratio: f32,
    pub sync_scroll: bool,
}

impl Default for SplitLayoutPrefs {
    fn default() -> Self {
        Self { orientation: SplitOrientation::Horizontal, ratio: DEFAULT_SPLIT_RATIO, sync_scroll: false }
    }
}

impl SplitLayoutPrefs {
    /// Validate serialized preferences (untrusted settings cannot store NaN or out-of-range ratios).
    pub fn validate(&self) -> Result<(), String> {
        if !self.ratio.is_finite() || !(MIN_SPLIT_RATIO..=MAX_SPLIT_RATIO).contains(&self.ratio) {
            return Err(format!("Split ratio must be between {MIN_SPLIT_RATIO} and {MAX_SPLIT_RATIO}"));
        }
        Ok(())
    }

    /// Return a sanitized copy with `ratio` clamped to [`MIN_SPLIT_RATIO`]..=[`MAX_SPLIT_RATIO`].
    pub fn sanitized(self) -> Self {
        Self { ratio: clamp_ratio(self.ratio), ..self }
    }
}

/// Clamp a split ratio safely into [`MIN_SPLIT_RATIO`]..=[`MAX_SPLIT_RATIO`], falling back to
/// [`DEFAULT_SPLIT_RATIO`] when non-finite.
pub fn clamp_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() { ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO) } else { DEFAULT_SPLIT_RATIO }
}

/// What document the secondary pane displays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SplitSource {
    /// A second independent view of the same document shown in the primary pane
    /// (e.g., page 3 beside page 45).
    SameDoc(DocId),
    /// A different open document tab.
    OtherTab(DocId),
}

impl SplitSource {
    /// The document rendered inside the secondary pane.
    pub fn doc_id(self) -> DocId {
        match self {
            Self::SameDoc(id) | Self::OtherTab(id) => id,
        }
    }

    /// Whether the secondary pane is an independent view of the primary document.
    pub fn is_same_doc(self) -> bool {
        matches!(self, Self::SameDoc(_))
    }
}

/// An active secondary split pane with completely independent navigation, zoom, layout, and scroll.
pub struct SplitPane {
    pub source: SplitSource,
    /// Independent view state for the secondary pane.
    pub view: DocView,
    /// Last observed scroll offset inside the secondary pane (for synchronized scrolling).
    pub last_scroll_offset: Vec2,
    /// Unique egui ID salt so the secondary pane's scroll area never collides with the primary pane.
    pub scroll_salt: u64,
}

impl SplitPane {
    /// Create a secondary pane viewing the same document at `initial_page` (0-based).
    pub fn new_same_doc(id: DocId, info: &DocInfo, defaults: ViewDefaults, initial_page: usize, scroll_salt: u64) -> Self {
        let mut view = DocView::new(id, info, defaults);
        let page_count = info.pages.len();
        if page_count > 0 {
            let clamped = initial_page.min(page_count - 1);
            view.go_to_page(clamped);
            view.page_input = (clamped + 1).to_string();
        }
        Self { source: SplitSource::SameDoc(id), view, last_scroll_offset: Vec2::ZERO, scroll_salt }
    }

    /// Create a secondary pane viewing a different open document tab.
    pub fn new_other_tab(id: DocId, info: &DocInfo, defaults: ViewDefaults, scroll_salt: u64) -> Self {
        let view = DocView::new(id, info, defaults);
        Self { source: SplitSource::OtherTab(id), view, last_scroll_offset: Vec2::ZERO, scroll_salt }
    }

    /// The `DocId` shown in this secondary pane.
    pub fn doc_id(&self) -> DocId {
        self.source.doc_id()
    }

    /// Jump the secondary pane to a 0-based `page`, clamped to `page_count`.
    pub fn set_page(&mut self, page: usize, page_count: usize) {
        if page_count == 0 {
            return;
        }
        let target = page.min(page_count - 1);
        self.view.go_to_page(target);
        self.view.page_input = (target + 1).to_string();
    }

    /// Step the secondary pane forward or backward by one page.
    pub fn step_page(&mut self, forward: bool, page_count: usize) {
        if page_count == 0 {
            return;
        }
        let next = if forward { (self.view.current + 1).min(page_count - 1) } else { self.view.current.saturating_sub(1) };
        self.set_page(next, page_count);
    }

    /// Set the secondary pane's explicit zoom factor.
    pub fn set_zoom(&mut self, zoom: f32) {
        self.view.set_zoom(zoom);
    }

    /// Step the secondary pane's zoom in or out.
    pub fn step_zoom(&mut self, zoom_in: bool) {
        self.view.zoom_step(zoom_in);
    }

    /// Refresh caches when the underlying document is edited, undone, or reloaded.
    pub fn on_document_changed(&mut self, doc_id: DocId, info: &DocInfo) {
        if self.doc_id() == doc_id {
            self.view.document_changed(info);
        }
    }
}

/// Result of swapping primary and secondary panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapOutcome {
    /// Both panes viewed the same document; their view state (page, zoom, fit, layout, rotation)
    /// was swapped directly in place.
    SwappedViewsInPlace,
    /// Panes viewed different open tabs; the caller should activate `new_primary` as the active
    /// tab while the secondary pane now displays `old_primary`.
    ActivatePrimaryTab { new_primary: DocId, old_primary: DocId },
}

/// Lightweight descriptor of an open document tab for rendering the split-pane document selector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitTabOption {
    pub id: DocId,
    pub label: String,
    pub page_count: usize,
}

/// User actions triggered from [`render_split_header`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SplitHeaderAction {
    /// Switch the secondary pane to display `doc_id` (same doc or another open tab).
    SelectDocument(DocId),
    /// Jump the secondary pane to this 0-based page index.
    GoToPage(usize),
    /// Step the secondary pane's zoom in (`true`) or out (`false`).
    StepZoom { zoom_in: bool },
    /// Toggle synchronized scrolling between primary and secondary panes.
    ToggleSyncScroll,
    /// Swap primary and secondary panes.
    SwapPanes,
    /// Flip between horizontal (side-by-side) and vertical (stacked) split.
    FlipOrientation,
    /// Launch a clean secondary window with the secondary pane's file.
    OpenInNewWindow,
    /// Close split view and return to single-pane mode.
    CloseSplit,
}

/// Complete split-view state for the document workspace.
pub struct SplitState {
    pub orientation: SplitOrientation,
    /// Draggable divider fraction clamped to [`MIN_SPLIT_RATIO`]..=[`MAX_SPLIT_RATIO`].
    pub ratio: f32,
    /// Mirror relative scroll / page navigation between primary and secondary panes.
    pub sync_scroll: bool,
    /// The secondary pane, or `None` when split view is closed.
    pub secondary: Option<SplitPane>,
    /// Primary pane's last observed page index (used for relative sync-scroll page stepping).
    pub primary_last_page: Option<usize>,
    /// Primary pane's last observed scroll offset (used for relative sync-scroll pixel deltas).
    pub primary_last_scroll: Vec2,
    next_salt: u64,
}

impl Default for SplitState {
    fn default() -> Self {
        Self {
            orientation: SplitOrientation::Horizontal,
            ratio: DEFAULT_SPLIT_RATIO,
            sync_scroll: false,
            secondary: None,
            primary_last_page: None,
            primary_last_scroll: Vec2::ZERO,
            next_salt: 1,
        }
    }
}

impl SplitState {
    /// Whether split view is currently open.
    pub fn is_active(&self) -> bool {
        self.secondary.is_some()
    }

    /// Snapshot the persistable layout preferences.
    pub fn prefs(&self) -> SplitLayoutPrefs {
        SplitLayoutPrefs { orientation: self.orientation, ratio: clamp_ratio(self.ratio), sync_scroll: self.sync_scroll }
    }

    /// Restore persistable layout preferences (sanitizing the ratio).
    pub fn apply_prefs(&mut self, prefs: SplitLayoutPrefs) {
        let prefs = prefs.sanitized();
        self.orientation = prefs.orientation;
        self.ratio = prefs.ratio;
        self.sync_scroll = prefs.sync_scroll;
    }

    /// Update the split ratio, clamping it safely to [`MIN_SPLIT_RATIO`]..=[`MAX_SPLIT_RATIO`].
    pub fn set_ratio(&mut self, ratio: f32) {
        self.ratio = clamp_ratio(ratio);
    }

    fn alloc_salt(&mut self) -> u64 {
        let salt = self.next_salt;
        self.next_salt = self.next_salt.wrapping_add(1).max(1);
        salt
    }

    /// Open a second independent view of the same document at `initial_page` (0-based).
    pub fn open_same_doc(&mut self, id: DocId, info: &DocInfo, defaults: ViewDefaults, initial_page: usize, orientation: SplitOrientation) {
        self.orientation = orientation;
        self.ratio = clamp_ratio(self.ratio);
        let salt = self.alloc_salt();
        self.secondary = Some(SplitPane::new_same_doc(id, info, defaults, initial_page, salt));
        self.primary_last_page = None;
        self.primary_last_scroll = Vec2::ZERO;
    }

    /// Open another open tab in the secondary pane.
    pub fn open_other_tab(&mut self, id: DocId, info: &DocInfo, defaults: ViewDefaults, orientation: SplitOrientation) {
        self.orientation = orientation;
        self.ratio = clamp_ratio(self.ratio);
        let salt = self.alloc_salt();
        self.secondary = Some(SplitPane::new_other_tab(id, info, defaults, salt));
        self.primary_last_page = None;
        self.primary_last_scroll = Vec2::ZERO;
    }

    /// Switch the secondary pane to display `target_doc`, preserving the current orientation and ratio.
    pub fn switch_secondary_doc(&mut self, primary_doc: DocId, target_doc: DocId, info: &DocInfo, defaults: ViewDefaults, initial_page: usize) {
        let salt = self.alloc_salt();
        self.secondary = Some(if target_doc == primary_doc {
            SplitPane::new_same_doc(target_doc, info, defaults, initial_page, salt)
        } else {
            SplitPane::new_other_tab(target_doc, info, defaults, salt)
        });
        self.primary_last_page = None;
        self.primary_last_scroll = Vec2::ZERO;
    }

    /// Close split view.
    pub fn close(&mut self) {
        self.secondary = None;
        self.primary_last_page = None;
        self.primary_last_scroll = Vec2::ZERO;
    }

    /// Flip between horizontal and vertical split layouts.
    pub fn flip_orientation(&mut self) {
        self.orientation = self.orientation.toggle();
    }

    /// Toggle synchronized scrolling. Resets anchor tracking so toggling on never jumps unexpectedly.
    pub fn toggle_sync_scroll(&mut self) {
        self.sync_scroll = !self.sync_scroll;
        self.primary_last_page = None;
        self.primary_last_scroll = Vec2::ZERO;
    }

    /// Cleanly close the secondary pane if its document tab was closed.
    pub fn on_tab_closed(&mut self, closed_id: DocId) {
        if self.secondary.as_ref().is_some_and(|pane| pane.doc_id() == closed_id) {
            self.close();
        }
    }

    /// Keep the secondary pane in sync when an open document is edited, undone, or reloaded.
    pub fn on_document_changed(&mut self, doc_id: DocId, info: &DocInfo) {
        if let Some(pane) = self.secondary.as_mut() {
            pane.on_document_changed(doc_id, info);
        }
    }

    /// Swap the primary and secondary panes.
    ///
    /// - When both panes show the same document, their independent page, zoom, fit, layout,
    ///   continuous mode, rotation, and cover settings are swapped in place.
    /// - When the panes show different documents, the secondary pane is updated to show
    ///   `primary_view`'s document (preserving `primary_view`'s current page/zoom/layout) and
    ///   [`SwapOutcome::ActivatePrimaryTab`] instructs the caller to activate `new_primary`.
    pub fn swap_with_primary(&mut self, primary_view: &mut DocView, primary_info: &DocInfo, defaults: ViewDefaults) -> Option<SwapOutcome> {
        let secondary_doc = self.secondary.as_ref()?.doc_id();
        if secondary_doc == primary_view.id {
            if let Some(sec) = self.secondary.as_mut() {
                swap_view_positions(primary_view, &mut sec.view);
            }
            self.primary_last_page = Some(primary_view.current);
            return Some(SwapOutcome::SwappedViewsInPlace);
        }
        let old_primary = primary_view.id;
        let salt = self.alloc_salt();
        let mut new_sec = SplitPane::new_other_tab(old_primary, primary_info, defaults, salt);
        copy_view_position(primary_view, &mut new_sec.view);
        self.secondary = Some(new_sec);
        self.primary_last_page = None;
        self.primary_last_scroll = Vec2::ZERO;
        Some(SwapOutcome::ActivatePrimaryTab { new_primary: secondary_doc, old_primary })
    }

    /// Synchronize relative page navigation from the primary pane to the secondary pane when
    /// `sync_scroll` is enabled.
    ///
    /// Returns the new 0-based page the secondary pane moved to, if any.
    pub fn sync_page_from_primary(&mut self, primary_page: usize, secondary_page_count: usize) -> Option<usize> {
        let prev = self.primary_last_page.replace(primary_page);
        if !self.sync_scroll || secondary_page_count == 0 {
            return None;
        }
        let prev = prev?;
        if primary_page == prev {
            return None;
        }
        let delta = primary_page as isize - prev as isize;
        let sec = self.secondary.as_mut()?;
        let next = (sec.view.current as isize + delta).clamp(0, secondary_page_count.saturating_sub(1) as isize) as usize;
        if next != sec.view.current {
            sec.set_page(next, secondary_page_count);
            Some(next)
        } else {
            None
        }
    }

    /// Compute the relative scroll delta to mirror onto the secondary pane when `sync_scroll` is
    /// enabled, updating the stored primary scroll offset.
    pub fn sync_scroll_delta(&mut self, primary_scroll: Vec2) -> Vec2 {
        let delta = primary_scroll - self.primary_last_scroll;
        self.primary_last_scroll = primary_scroll;
        if self.sync_scroll && delta.x.is_finite() && delta.y.is_finite() { delta } else { Vec2::ZERO }
    }

    /// Compute non-overlapping `(primary_rect, divider_rect, secondary_rect)` covering `total`.
    pub fn compute_pane_rects(&self, total: Rect) -> (Rect, Rect, Rect) {
        compute_split_rects(total, self.orientation, self.ratio)
    }
}

/// Copy navigation & display state (page, zoom, fit, layout, rotation) from `src` to `dst`.
fn copy_view_position(src: &DocView, dst: &mut DocView) {
    dst.current = src.current;
    dst.zoom = src.zoom;
    dst.fit = src.fit;
    dst.layout = src.layout;
    dst.continuous = src.continuous;
    dst.rotation = src.rotation;
    dst.cover = src.cover;
    dst.page_input = (src.current + 1).to_string();
    dst.goto = Some((src.current, 0.0));
}

/// Swap navigation & display state between two `DocView`s of the same document.
fn swap_view_positions(a: &mut DocView, b: &mut DocView) {
    std::mem::swap(&mut a.current, &mut b.current);
    std::mem::swap(&mut a.zoom, &mut b.zoom);
    std::mem::swap(&mut a.fit, &mut b.fit);
    std::mem::swap(&mut a.layout, &mut b.layout);
    std::mem::swap(&mut a.continuous, &mut b.continuous);
    std::mem::swap(&mut a.rotation, &mut b.rotation);
    std::mem::swap(&mut a.cover, &mut b.cover);
    a.page_input = (a.current + 1).to_string();
    b.page_input = (b.current + 1).to_string();
    a.goto = Some((a.current, 0.0));
    b.goto = Some((b.current, 0.0));
}

/// Pure geometry helper: partition `total` into `(primary, divider, secondary)`.
pub fn compute_split_rects(total: Rect, orientation: SplitOrientation, ratio: f32) -> (Rect, Rect, Rect) {
    let ratio = clamp_ratio(ratio);
    match orientation {
        SplitOrientation::Horizontal => {
            let total_w = total.width().max(0.0);
            let div_w = DIVIDER_THICKNESS.min(total_w);
            let usable = (total_w - div_w).max(0.0);
            let primary_w = (usable * ratio).round().clamp(0.0, usable);
            let div_left = total.left() + primary_w;
            let div_right = (div_left + div_w).min(total.right());
            let primary = Rect::from_min_max(total.min, pos2(div_left, total.bottom()));
            let divider = Rect::from_min_max(pos2(div_left, total.top()), pos2(div_right, total.bottom()));
            let secondary = Rect::from_min_max(pos2(div_right, total.top()), total.max);
            (primary, divider, secondary)
        }
        SplitOrientation::Vertical => {
            let total_h = total.height().max(0.0);
            let div_h = DIVIDER_THICKNESS.min(total_h);
            let usable = (total_h - div_h).max(0.0);
            let primary_h = (usable * ratio).round().clamp(0.0, usable);
            let div_top = total.top() + primary_h;
            let div_bottom = (div_top + div_h).min(total.bottom());
            let primary = Rect::from_min_max(total.min, pos2(total.right(), div_top));
            let divider = Rect::from_min_max(pos2(total.left(), div_top), pos2(total.right(), div_bottom));
            let secondary = Rect::from_min_max(pos2(total.left(), div_bottom), total.max);
            (primary, divider, secondary)
        }
    }
}

/// Render the draggable split divider inside `total_rect` and update `ratio` clamped to
/// [`MIN_SPLIT_RATIO`]..=[`MAX_SPLIT_RATIO`]. Double-clicking resets to 50/50.
pub fn draggable_divider(ui: &mut egui::Ui, t: &Tokens, id: Id, total_rect: Rect, orientation: SplitOrientation, ratio: &mut f32) -> Response {
    *ratio = clamp_ratio(*ratio);
    let (_, div_rect, _) = compute_split_rects(total_rect, orientation, *ratio);
    let resp = ui.interact(div_rect, id, Sense::click_and_drag());
    resp.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), f64::from(*ratio), "Resize split view"));

    let cursor = match orientation {
        SplitOrientation::Horizontal => egui::CursorIcon::ResizeHorizontal,
        SplitOrientation::Vertical => egui::CursorIcon::ResizeVertical,
    };
    let resp = resp.on_hover_cursor(cursor);

    if resp.double_clicked() {
        *ratio = DEFAULT_SPLIT_RATIO;
    } else if resp.dragged()
        && let Some(pointer) = resp.interact_pointer_pos()
    {
        let next = match orientation {
            SplitOrientation::Horizontal => {
                let usable = (total_rect.width() - DIVIDER_THICKNESS).max(1.0);
                (pointer.x - total_rect.left() - DIVIDER_THICKNESS * 0.5) / usable
            }
            SplitOrientation::Vertical => {
                let usable = (total_rect.height() - DIVIDER_THICKNESS).max(1.0);
                (pointer.y - total_rect.top() - DIVIDER_THICKNESS * 0.5) / usable
            }
        };
        *ratio = clamp_ratio(next);
    }

    let active = resp.hovered() || resp.dragged();
    let bg = if resp.dragged() {
        t.accent_soft
    } else if resp.hovered() {
        t.hover
    } else {
        t.chrome
    };
    ui.painter().rect_filled(div_rect, CornerRadius::ZERO, bg);

    // Center hairline + crisp grip pill.
    let line_color = if active { t.accent } else { t.divider };
    let grip_color = if active { t.accent } else { t.text_faint };
    match orientation {
        SplitOrientation::Horizontal => {
            let cx = div_rect.center().x;
            ui.painter().line_segment([pos2(cx, div_rect.top()), pos2(cx, div_rect.bottom())], Stroke::new(1.0, line_color));
            let grip = Rect::from_center_size(div_rect.center(), vec2(2.5, 28.0_f32.min(div_rect.height() * 0.5)));
            ui.painter().rect_filled(grip, CornerRadius::same(2), grip_color);
        }
        SplitOrientation::Vertical => {
            let cy = div_rect.center().y;
            ui.painter().line_segment([pos2(div_rect.left(), cy), pos2(div_rect.right(), cy)], Stroke::new(1.0, line_color));
            let grip = Rect::from_center_size(div_rect.center(), vec2(28.0_f32.min(div_rect.width() * 0.5), 2.5));
            ui.painter().rect_filled(grip, CornerRadius::same(2), grip_color);
        }
    }

    resp
}

/// Render the clean compact header strip above the secondary split pane.
///
/// Includes:
/// - Document selector dropdown (same open document or any other open tab)
/// - Compact page stepper (`<` `page / total` `>`)
/// - Compact zoom stepper (`-` `100%` `+`)
/// - Sync Scroll toggle, Swap Panes, Flip Horizontal/Vertical, Open in New Window, Close Split
pub fn render_split_header(
    ui: &mut egui::Ui,
    t: &Tokens,
    state: &mut SplitState,
    primary_doc: DocId,
    open_tabs: &[SplitTabOption],
) -> Option<SplitHeaderAction> {
    let sec = state.secondary.as_ref()?;
    let sec_doc = sec.doc_id();
    let sec_page = sec.view.current;
    let sec_zoom_pct = (sec.view.zoom * 100.0).round().clamp(1.0, 6400.0) as u32;
    let sec_page_count = open_tabs.iter().find(|tab| tab.id == sec_doc).map(|tab| tab.page_count).unwrap_or_else(|| sec.view.page_count());
    let current_label = open_tabs.iter().find(|tab| tab.id == sec_doc).map(|tab| tab.label.as_str()).unwrap_or("Document");
    let display_label = if sec_doc == primary_doc { format!("{current_label} (this file)") } else { current_label.to_string() };

    let mut action = None;
    let header_rect = ui.available_rect_before_wrap();
    let bar_rect = Rect::from_min_size(header_rect.min, vec2(header_rect.width().max(0.0), HEADER_HEIGHT));
    ui.allocate_rect(bar_rect, Sense::hover());
    ui.painter().rect_filled(bar_rect, CornerRadius::ZERO, t.chrome);
    ui.painter().line_segment([bar_rect.left_bottom(), bar_rect.right_bottom()], Stroke::new(1.0, t.divider));

    let inner = bar_rect.shrink2(vec2(6.0, 2.0));
    ui.scope_builder(egui::UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)), |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;

        // Document selector (same open doc or another open tab).
        let combo_w = (inner.width() * 0.34).clamp(96.0, 210.0);
        egui::ComboBox::from_id_salt(("split-doc-picker", sec.scroll_salt))
            .width(combo_w)
            .selected_text(egui::RichText::new(&display_label).font(theme::medium(12.0)).color(t.text))
            .show_ui(ui, |ui| {
                for tab in open_tabs {
                    let item_text = if tab.id == primary_doc { format!("{} (this file)", tab.label) } else { tab.label.clone() };
                    if ui.selectable_label(tab.id == sec_doc, item_text).clicked() && tab.id != sec_doc {
                        action = Some(SplitHeaderAction::SelectDocument(tab.id));
                    }
                }
            });

        // Compact page navigator.
        if sec_page_count > 0 {
            let can_prev = sec_page > 0;
            let can_next = sec_page + 1 < sec_page_count;
            if ui.add_enabled_ui(can_prev, |ui| icons::button(ui, "chevron-left", 24.0, false, "Previous page")).inner.clicked() {
                action = Some(SplitHeaderAction::GoToPage(sec_page.saturating_sub(1)));
            }
            let page_text = format!("{} / {}", sec_page + 1, sec_page_count);
            ui.label(egui::RichText::new(page_text).font(theme::medium(11.5)).color(t.text_muted));
            if ui.add_enabled_ui(can_next, |ui| icons::button(ui, "chevron-right", 24.0, false, "Next page")).inner.clicked() {
                action = Some(SplitHeaderAction::GoToPage((sec_page + 1).min(sec_page_count - 1)));
            }
        }

        // Compact zoom controls when space allows.
        if ui.available_width() > 210.0 {
            if icons::button(ui, "zoom-out", 24.0, false, "Zoom out").clicked() {
                action = Some(SplitHeaderAction::StepZoom { zoom_in: false });
            }
            ui.label(egui::RichText::new(format!("{sec_zoom_pct}%")).font(theme::regular(11.5)).color(t.text_muted));
            if icons::button(ui, "zoom-in", 24.0, false, "Zoom in").clicked() {
                action = Some(SplitHeaderAction::StepZoom { zoom_in: true });
            }
        }

        // Right-aligned split actions.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if icons::button(ui, "x", 24.0, false, "Close split view").clicked() {
                action = Some(SplitHeaderAction::CloseSplit);
            }
            if icons::button(ui, "external-link", 24.0, false, "Open tab in new window").clicked() {
                action = Some(SplitHeaderAction::OpenInNewWindow);
            }
            let flip_tip = match state.orientation {
                SplitOrientation::Horizontal => "Switch to top/bottom split",
                SplitOrientation::Vertical => "Switch to side-by-side split",
            };
            let flip_icon = state.orientation.toggle().icon();
            if icons::button(ui, flip_icon, 24.0, false, flip_tip).clicked() {
                action = Some(SplitHeaderAction::FlipOrientation);
            }
            let swap_icon = match state.orientation {
                SplitOrientation::Horizontal => "arrow-left-right",
                SplitOrientation::Vertical => "arrow-up-down",
            };
            if icons::button(ui, swap_icon, 24.0, false, "Swap panes").clicked() {
                action = Some(SplitHeaderAction::SwapPanes);
            }
            let sync_tip = if state.sync_scroll { "Sync scroll: On" } else { "Sync scroll: Off" };
            if icons::button(ui, "link-2", 24.0, state.sync_scroll, sync_tip).clicked() {
                action = Some(SplitHeaderAction::ToggleSyncScroll);
            }
        });
    });

    // Subtle secondary pane badge in corner when narrow.
    if bar_rect.width() < 120.0 {
        ui.painter().text(bar_rect.center(), Align2::CENTER_CENTER, "Split", theme::medium(11.0), Color32::from(t.text_muted));
    }

    action
}

/// Build the CLI argument list passed to a newly spawned PdfCraft window.
pub fn new_window_command_args(path: Option<&str>) -> Vec<OsString> {
    let mut args = Vec::new();
    if let Some(p) = path.map(str::trim).filter(|s| !s.is_empty()) {
        args.push(OsString::from(p));
    }
    args
}

/// Launch a clean secondary PdfCraft instance (`std::env::current_exe()`) for instant dual-monitor
/// "Open Tab in New Window" tear-off.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_new_window(path: Option<&str>) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not locate PdfCraft executable: {e}"))?;
    let args = new_window_command_args(path);
    std::process::Command::new(&exe).args(&args).spawn().map(|_| ()).map_err(|e| format!("Could not launch new window ({}): {e}", exe.display()))
}

/// Web builds cannot spawn separate OS processes.
#[cfg(target_arch = "wasm32")]
pub fn spawn_new_window(_path: Option<&str>) -> Result<(), String> {
    Err("Opening a new window is only available in the desktop app".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_engine::Session;

    fn sample_doc(session: &mut Session, name: &str, pages: usize) -> DocId {
        let bytes = session.create_blank(612.0, 792.0, pages).unwrap();
        session.open(name, None, bytes, None).unwrap()
    }

    #[test]
    fn ratio_clamps_bounds_and_handles_non_finite_values() {
        assert_eq!(clamp_ratio(0.5), 0.5);
        assert_eq!(clamp_ratio(0.01), MIN_SPLIT_RATIO);
        assert_eq!(clamp_ratio(-10.0), MIN_SPLIT_RATIO);
        assert_eq!(clamp_ratio(0.99), MAX_SPLIT_RATIO);
        assert_eq!(clamp_ratio(f32::NAN), DEFAULT_SPLIT_RATIO);
        assert_eq!(clamp_ratio(f32::INFINITY), DEFAULT_SPLIT_RATIO);
        assert_eq!(clamp_ratio(f32::NEG_INFINITY), DEFAULT_SPLIT_RATIO);
    }

    #[test]
    fn split_rects_partition_horizontally_and_vertically_without_overlap() {
        let total = Rect::from_min_size(pos2(10.0, 20.0), vec2(1000.0, 600.0));
        let (left, div, right) = compute_split_rects(total, SplitOrientation::Horizontal, 0.3);
        assert_eq!(left.left(), total.left());
        assert_eq!(left.right(), div.left());
        assert_eq!(div.right(), right.left());
        assert_eq!(right.right(), total.right());
        assert!((div.width() - DIVIDER_THICKNESS).abs() < 0.01);
        assert_eq!(left.height(), total.height());
        assert_eq!(right.height(), total.height());

        let (top, vdiv, bottom) = compute_split_rects(total, SplitOrientation::Vertical, 0.75);
        assert_eq!(top.top(), total.top());
        assert_eq!(top.bottom(), vdiv.top());
        assert_eq!(vdiv.bottom(), bottom.top());
        assert_eq!(bottom.bottom(), total.bottom());
        assert!((vdiv.height() - DIVIDER_THICKNESS).abs() < 0.01);
        assert_eq!(top.width(), total.width());
        assert_eq!(bottom.width(), total.width());

        // Tiny rect stays valid and non-inverted.
        let tiny = Rect::from_min_size(pos2(0.0, 0.0), vec2(2.0, 2.0));
        let (p, d, s) = compute_split_rects(tiny, SplitOrientation::Horizontal, 0.5);
        assert!(p.width() >= 0.0 && d.width() >= 0.0 && s.width() >= 0.0);
        assert!(p.right() <= d.left() + 0.01 && d.right() <= s.left() + 0.01);
    }

    #[test]
    fn same_doc_split_keeps_independent_page_and_zoom_and_swaps_in_place() {
        let mut session = Session::new();
        let doc_id = sample_doc(&mut session, "manual.pdf", 50);
        let info = session.get(doc_id).unwrap().info.clone();
        let mut primary = DocView::new(doc_id, &info, ViewDefaults::default());
        primary.go_to_page(2); // Page 3 (0-based 2)
        primary.set_zoom(1.25);

        let mut split = SplitState::default();
        split.open_same_doc(doc_id, &info, ViewDefaults::default(), 44, SplitOrientation::Horizontal); // Page 45 (0-based 44)
        split.secondary.as_mut().unwrap().set_zoom(0.75);

        assert!(split.is_active());
        assert!(split.secondary.as_ref().unwrap().source.is_same_doc());
        assert_eq!(primary.current, 2);
        assert_eq!(split.secondary.as_ref().unwrap().view.current, 44);
        assert!((split.secondary.as_ref().unwrap().view.zoom - 0.75).abs() < 1e-4);

        let outcome = split.swap_with_primary(&mut primary, &info, ViewDefaults::default());
        assert_eq!(outcome, Some(SwapOutcome::SwappedViewsInPlace));
        assert_eq!(primary.current, 44);
        assert!((primary.zoom - 0.75).abs() < 1e-4);
        assert_eq!(split.secondary.as_ref().unwrap().view.current, 2);
        assert!((split.secondary.as_ref().unwrap().view.zoom - 1.25).abs() < 1e-4);
    }

    #[test]
    fn other_tab_split_swaps_across_tabs_and_clears_on_close() {
        let mut session = Session::new();
        let doc_a = sample_doc(&mut session, "contract-a.pdf", 10);
        let doc_b = sample_doc(&mut session, "contract-b.pdf", 12);
        let info_a = session.get(doc_a).unwrap().info.clone();
        let info_b = session.get(doc_b).unwrap().info.clone();

        let mut primary_a = DocView::new(doc_a, &info_a, ViewDefaults::default());
        primary_a.go_to_page(4);

        let mut split = SplitState::default();
        split.open_other_tab(doc_b, &info_b, ViewDefaults::default(), SplitOrientation::Vertical);
        assert_eq!(split.secondary.as_ref().unwrap().source, SplitSource::OtherTab(doc_b));

        let outcome = split.swap_with_primary(&mut primary_a, &info_a, ViewDefaults::default());
        assert_eq!(outcome, Some(SwapOutcome::ActivatePrimaryTab { new_primary: doc_b, old_primary: doc_a }));
        assert_eq!(split.secondary.as_ref().unwrap().doc_id(), doc_a);
        assert_eq!(split.secondary.as_ref().unwrap().view.current, 4);

        // Closing an unrelated tab leaves split intact; closing the secondary's tab closes split.
        split.on_tab_closed(doc_b);
        assert!(split.is_active());
        split.on_tab_closed(doc_a);
        assert!(!split.is_active());
    }

    #[test]
    fn sync_scroll_mirrors_relative_page_steps_and_scroll_deltas() {
        let mut session = Session::new();
        let doc_id = sample_doc(&mut session, "report.pdf", 50);
        let info = session.get(doc_id).unwrap().info.clone();
        let mut split = SplitState::default();
        split.open_same_doc(doc_id, &info, ViewDefaults::default(), 44, SplitOrientation::Horizontal);

        // Sync off: stepping primary does not move secondary.
        assert_eq!(split.sync_page_from_primary(2, 50), None);
        assert_eq!(split.sync_page_from_primary(3, 50), None);
        assert_eq!(split.secondary.as_ref().unwrap().view.current, 44);
        assert_eq!(split.sync_scroll_delta(vec2(0.0, 120.0)), Vec2::ZERO);

        // Enable sync: prime anchor, then step primary +2 pages -> secondary moves 44 -> 46.
        split.toggle_sync_scroll();
        assert!(split.sync_scroll);
        assert_eq!(split.sync_page_from_primary(3, 50), None);
        assert_eq!(split.sync_page_from_primary(5, 50), Some(46));
        assert_eq!(split.secondary.as_ref().unwrap().view.current, 46);

        // Huge jump clamps cleanly at the last page (49).
        assert_eq!(split.sync_page_from_primary(20, 50), Some(49));
        assert_eq!(split.secondary.as_ref().unwrap().view.current, 49);

        // Scroll delta returns relative motion.
        assert_eq!(split.sync_scroll_delta(vec2(0.0, 100.0)), vec2(0.0, 100.0));
        assert_eq!(split.sync_scroll_delta(vec2(10.0, 145.0)), vec2(10.0, 45.0));
    }

    #[test]
    fn new_window_command_args_handles_paths_and_blank_inputs() {
        assert!(new_window_command_args(None).is_empty());
        assert!(new_window_command_args(Some("   ")).is_empty());
        let args = new_window_command_args(Some(r"C:\Reports\Q4 Summary (Final).pdf"));
        assert_eq!(args, vec![OsString::from(r"C:\Reports\Q4 Summary (Final).pdf")]);
    }

    #[test]
    fn prefs_validation_and_sanitization() {
        let valid = SplitLayoutPrefs { orientation: SplitOrientation::Vertical, ratio: 0.65, sync_scroll: true };
        assert!(valid.validate().is_ok());

        let bad = SplitLayoutPrefs { orientation: SplitOrientation::Horizontal, ratio: 0.95, sync_scroll: false };
        assert!(bad.validate().is_err());
        assert_eq!(bad.sanitized().ratio, MAX_SPLIT_RATIO);

        let nan = SplitLayoutPrefs { orientation: SplitOrientation::Horizontal, ratio: f32::NAN, sync_scroll: false };
        assert!(nan.validate().is_err());
        assert_eq!(nan.sanitized().ratio, DEFAULT_SPLIT_RATIO);
    }

    #[test]
    fn header_and_divider_render_cleanly_in_light_and_dark_themes() {
        let mut session = Session::new();
        let doc_a = sample_doc(&mut session, "alpha.pdf", 8);
        let doc_b = sample_doc(&mut session, "beta.pdf", 4);
        let info_a = session.get(doc_a).unwrap().info.clone();
        let tabs = vec![
            SplitTabOption { id: doc_a, label: "alpha.pdf".into(), page_count: 8 },
            SplitTabOption { id: doc_b, label: "beta.pdf".into(), page_count: 4 },
        ];
        let mut split = SplitState::default();
        split.open_same_doc(doc_a, &info_a, ViewDefaults::default(), 5, SplitOrientation::Horizontal);

        for kind in [crate::theme::ThemeKind::Light, crate::theme::ThemeKind::Dark] {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            crate::theme::apply(&ctx, kind);
            egui_extras::install_image_loaders(&ctx);
            let t = Tokens::for_kind(kind);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0));
                let _ = draggable_divider(ui, &t, Id::new("test-div"), area, split.orientation, &mut split.ratio);
                let _ = render_split_header(ui, &t, &mut split, doc_a, &tabs);
            });
            out.textures_delta.clear();
            assert!((MIN_SPLIT_RATIO..=MAX_SPLIT_RATIO).contains(&split.ratio));
        }
    }
}
