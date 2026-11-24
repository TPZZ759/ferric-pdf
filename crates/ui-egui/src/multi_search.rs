//! Cross-Tab and Folder PDF Search (`MultiSearchState`).
//!
//! Extends the Search side panel with a segmented 3-scope selector:
//! - [`SearchScope::CurrentDoc`]: preserves existing single-document search behavior 100%.
//! - [`SearchScope::AllOpenTabs`]: searches every open tab's cached or on-demand extracted text
//!   immediately, grouped by file name with highlighted snippets and 1-click tab/page jump.
//! - [`SearchScope::Folder`]: recursively discovers and searches PDFs in a chosen folder on a
//!   cancellable background thread with live `"Searched X of Y files…"` progress and 1-click
//!   [`SearchAction::OpenFileAtPage`].

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use egui::text::LayoutJob;
use egui::{Align, Align2, Color32, CornerRadius, FontId, Layout, Rect, Sense, Stroke, TextFormat, vec2};
use pdfcraft_engine::{DocId, Session};
use pdfcraft_render::{PageRenderer, PageText, RenderConfig, RenderRequest, RequestKind};

use crate::canvas::DocView;
use crate::icons;
use crate::theme::{self, Tokens};
use crate::widgets;

/// Glyphs of surrounding context shown on each side of a match snippet.
pub const SNIPPET_CONTEXT_GLYPHS: usize = 36;
/// Maximum PDF files scanned in a single recursive folder search.
pub const MAX_FOLDER_FILES: usize = 2_000;
/// Maximum PDF file size (bytes) read during folder search to prevent runaway memory usage.
pub const MAX_FOLDER_PDF_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum hits retained per document in multi-tab / folder search.
pub const MAX_HITS_PER_FILE: usize = 200;
/// Maximum total hits retained across all files in one search.
pub const MAX_TOTAL_HITS: usize = 2_000;
/// Maximum extracted page texts cached inside [`MultiSearchState`] for open tabs.
const MAX_CACHED_TAB_TEXTS: usize = 512;

/// Active scope in the Search panel's segmented scope bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum SearchScope {
    #[default]
    CurrentDoc,
    AllOpenTabs,
    Folder,
}

impl SearchScope {
    pub const ALL: [Self; 3] = [Self::CurrentDoc, Self::AllOpenTabs, Self::Folder];

    /// Compact label for the segmented control.
    pub fn label(self) -> &'static str {
        match self {
            Self::CurrentDoc => "This file",
            Self::AllOpenTabs => "Open tabs",
            Self::Folder => "Folder",
        }
    }
}

/// Shared find matching flags across all scopes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_words: bool,
}

/// Action emitted when a user clicks a match in `AllOpenTabs` or `Folder` scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchAction {
    /// Switch to an already-open document tab and jump to 0-based `page`.
    SwitchTabAtPage { doc_id: DocId, page: usize, query: String, match_index_on_page: usize },
    /// Open a PDF file from disk (or activate it if already open) and jump to 0-based `page`.
    OpenFileAtPage { path: PathBuf, page: usize, query: String },
}

/// Plain-text match snippet split into prefix, matched span, and suffix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snippet {
    pub before: String,
    pub matched: String,
    pub after: String,
}

/// Extract a compact single-line snippet around `range` inside `text`.
pub fn build_snippet(text: &PageText, range: Range<usize>, context_glyphs: usize) -> Snippet {
    let n = text.glyphs.len();
    let start = range.start.min(n);
    let end = range.end.min(n);
    let flat = |s: String| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let before = flat(text.text_of(start.saturating_sub(context_glyphs)..start));
    let matched = flat(text.text_of(start..end));
    let after = flat(text.text_of(end..end.saturating_add(context_glyphs).min(n)));
    Snippet { before, matched, after }
}

/// Format a [`Snippet`] as an egui [`LayoutJob`] with a crisp yellow highlight behind the match.
pub fn snippet_layout_job(t: &Tokens, snippet: &Snippet, max_width: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let font = FontId::new(12.5, egui::FontFamily::Proportional);
    let plain = TextFormat { font_id: font, color: t.text_muted, ..Default::default() };
    let prefix = if snippet.before.is_empty() { String::new() } else { format!("…{} ", snippet.before) };
    let suffix = if snippet.after.is_empty() { String::new() } else { format!(" {}…", snippet.after) };
    if !prefix.is_empty() {
        job.append(&prefix, 0.0, plain.clone());
    }
    job.append(
        &snippet.matched,
        0.0,
        TextFormat {
            font_id: theme::semibold(12.5),
            color: t.text,
            background: Color32::from_rgba_unmultiplied(255, 214, 0, 90),
            ..Default::default()
        },
    );
    if !suffix.is_empty() {
        job.append(&suffix, 0.0, plain);
    }
    job.wrap.max_width = max_width.max(40.0);
    job
}

/// Cheap borrow-free snapshot of an open tab for `AllOpenTabs` search.
///
/// Cloning `Arc<PageText>` and `Arc<Vec<u8>>` is O(1) and allows `panels.rs` to snapshot open
/// tabs before mutably borrowing the active `DocView`.
#[derive(Clone)]
pub struct OpenTabSource {
    pub doc_id: DocId,
    pub name: String,
    pub path: Option<String>,
    pub edit_generation: u64,
    pub page_labels: Vec<String>,
    pub cached_texts: Vec<(usize, Arc<PageText>)>,
    pub bytes: Option<Arc<Vec<u8>>>,
    pub password: Option<String>,
}

/// Build [`OpenTabSource`] snapshots from the live engine session and open views.
pub fn snapshot_open_tabs(session: &Session, views: &[DocView]) -> Vec<OpenTabSource> {
    let mut out = Vec::with_capacity(views.len());
    for view in views {
        let Some(doc) = session.get(view.id) else { continue };
        let mut cached_texts: Vec<(usize, Arc<PageText>)> = view.texts.iter().map(|(&p, text)| (p, Arc::clone(text))).collect();
        cached_texts.sort_unstable_by_key(|(p, _)| *p);
        out.push(OpenTabSource {
            doc_id: doc.id,
            name: doc.display_name(),
            path: doc.path.clone(),
            edit_generation: doc.edit_generation(),
            page_labels: doc.info.pages.iter().map(|p| p.label.clone()).collect(),
            cached_texts,
            bytes: Some(Arc::clone(&doc.display)),
            password: doc.password.clone(),
        });
    }
    out
}

/// One search match inside an open tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabSearchHit {
    pub doc_id: DocId,
    pub page: usize,
    pub page_label: String,
    pub match_index_on_page: usize,
    pub snippet: Snippet,
}

/// Matches grouped under one open tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabSearchGroup {
    pub doc_id: DocId,
    pub name: String,
    pub path: Option<String>,
    pub hits: Vec<TabSearchHit>,
    pub searched_pages: usize,
    pub total_pages: usize,
}

/// One search match inside a file on disk (Folder scope).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSearchHit {
    pub page: usize,
    pub snippet: Snippet,
}

/// Matches grouped under one PDF file discovered by Folder search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSearchFileGroup {
    pub path: PathBuf,
    pub file_name: String,
    pub relative_path: String,
    pub hits: Vec<FolderSearchHit>,
}

/// Live progress and accumulated results of a background folder search.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderSearchProgress {
    pub running: bool,
    pub discovering: bool,
    pub searched_files: usize,
    pub total_files: usize,
    pub groups: Vec<FolderSearchFileGroup>,
    pub total_hits: usize,
    pub skipped_files: usize,
    pub error: Option<String>,
    pub cancelled: bool,
    pub query: String,
    pub root_folder: String,
}

impl FolderSearchProgress {
    /// Human-readable status summary matching `"Searched X of Y files…"`.
    pub fn status_line(&self) -> String {
        if let Some(err) = &self.error {
            return err.clone();
        }
        if self.discovering {
            return "Scanning folder for PDFs…".into();
        }
        if self.running {
            return format!("Searched {} of {} files…", self.searched_files, self.total_files);
        }
        if self.cancelled {
            return format!(
                "Cancelled after {} of {} files ({} {})",
                self.searched_files,
                self.total_files,
                self.total_hits,
                if self.total_hits == 1 { "match" } else { "matches" }
            );
        }
        if self.total_files == 0 && !self.root_folder.is_empty() && !self.query.trim().is_empty() {
            return "No PDF files found in this folder.".into();
        }
        if self.query.trim().is_empty() {
            return String::new();
        }
        let match_word = if self.total_hits == 1 { "match" } else { "matches" };
        let file_word = if self.groups.len() == 1 { "file" } else { "files" };
        format!("{} {match_word} in {} {file_word} (searched {} of {})", self.total_hits, self.groups.len(), self.searched_files, self.total_files)
    }
}

/// Fingerprint detecting when `AllOpenTabs` results need recomputation.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TabsFingerprint {
    query: String,
    options: SearchOptions,
    tabs: Vec<(DocId, u64, usize)>,
}

/// Persistent state for multi-scope search (`CurrentDoc`, `AllOpenTabs`, `Folder`).
pub struct MultiSearchState {
    pub scope: SearchScope,
    pub query: String,
    pub options: SearchOptions,
    pub focus_input: bool,
    /// Folder path text entered or picked by the user for [`SearchScope::Folder`].
    pub folder_path: String,
    /// Cached `AllOpenTabs` search results for the last fingerprint.
    pub tab_groups: Vec<TabSearchGroup>,
    tab_fingerprint: Option<TabsFingerprint>,
    /// Lightweight cache of extracted page texts keyed by `(doc_id, edit_generation, page)`.
    tab_text_cache: HashMap<(DocId, u64, usize), Arc<PageText>>,
    /// Live folder-search worker state.
    folder_progress: Arc<Mutex<FolderSearchProgress>>,
    folder_cancel: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    folder_worker: Option<std::thread::JoinHandle<()>>,
    /// Async folder-picker slot filled by a background thread waiting on `rfd`.
    #[cfg(not(target_arch = "wasm32"))]
    folder_pick: Option<Arc<Mutex<Option<Option<PathBuf>>>>>,
}

impl Default for MultiSearchState {
    fn default() -> Self {
        Self {
            scope: SearchScope::CurrentDoc,
            query: String::new(),
            options: SearchOptions::default(),
            focus_input: false,
            folder_path: String::new(),
            tab_groups: Vec::new(),
            tab_fingerprint: None,
            tab_text_cache: HashMap::new(),
            folder_progress: Arc::new(Mutex::new(FolderSearchProgress::default())),
            folder_cancel: Arc::new(AtomicBool::new(false)),
            #[cfg(not(target_arch = "wasm32"))]
            folder_worker: None,
            #[cfg(not(target_arch = "wasm32"))]
            folder_pick: None,
        }
    }
}

impl Drop for MultiSearchState {
    fn drop(&mut self) {
        self.folder_cancel.store(true, Ordering::Relaxed);
    }
}

impl MultiSearchState {
    /// Switch active search scope, syncing `query` with `fallback_query` when entering a new scope
    /// with an empty query.
    pub fn set_scope(&mut self, scope: SearchScope, fallback_query: &str) {
        if self.scope != scope {
            self.scope = scope;
            if self.query.trim().is_empty() && !fallback_query.trim().is_empty() {
                self.query = fallback_query.to_string();
            }
            self.focus_input = true;
        }
    }

    /// Snapshot current folder search progress safely.
    pub fn folder_snapshot(&self) -> FolderSearchProgress {
        self.folder_progress.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Whether a background folder search is currently running.
    pub fn is_folder_searching(&self) -> bool {
        self.folder_progress.lock().unwrap_or_else(PoisonError::into_inner).running
    }

    /// Cancel any running background folder search.
    pub fn cancel_folder_search(&mut self) {
        self.folder_cancel.store(true, Ordering::Relaxed);
    }

    /// Refresh `AllOpenTabs` results if the query, options, or open tabs changed.
    pub fn refresh_open_tabs(&mut self, tabs: &[OpenTabSource]) {
        let fp = TabsFingerprint {
            query: self.query.clone(),
            options: self.options,
            tabs: tabs.iter().map(|t| (t.doc_id, t.edit_generation, t.cached_texts.len())).collect(),
        };
        if self.tab_fingerprint.as_ref() == Some(&fp) {
            return;
        }
        self.tab_fingerprint = Some(fp);
        self.tab_groups = search_open_tabs_with_cache(tabs, &self.query, self.options, &mut self.tab_text_cache);
    }

    /// Force recomputing open-tab results on the next frame.
    pub fn invalidate_open_tabs(&mut self) {
        self.tab_fingerprint = None;
    }

    /// Drop cached page texts for closed documents or stale generations.
    pub fn retain_open_docs(&mut self, open_ids: &[DocId]) {
        self.tab_text_cache.retain(|(id, _, _), _| open_ids.contains(id));
    }

    /// Start (or restart) a cancellable recursive folder search on a background thread.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn start_folder_search(&mut self, ctx: Option<egui::Context>) {
        // Signal any previous worker to stop immediately.
        self.folder_cancel.store(true, Ordering::Relaxed);
        let root_str = self.folder_path.trim().to_string();
        let query = self.query.trim().to_string();
        let options = self.options;

        if query.is_empty() {
            let mut p = self.folder_progress.lock().unwrap_or_else(PoisonError::into_inner);
            *p = FolderSearchProgress { root_folder: root_str, ..Default::default() };
            return;
        }

        let root = PathBuf::from(&root_str);
        if root_str.is_empty() || !root.is_dir() {
            let mut p = self.folder_progress.lock().unwrap_or_else(PoisonError::into_inner);
            *p = FolderSearchProgress {
                root_folder: root_str,
                query,
                error: Some("Enter or pick an existing folder to search.".into()),
                ..Default::default()
            };
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Mutex::new(FolderSearchProgress {
            running: true,
            discovering: true,
            query: query.clone(),
            root_folder: root_str,
            ..Default::default()
        }));
        self.folder_cancel = Arc::clone(&cancel);
        self.folder_progress = Arc::clone(&progress);

        let handle = std::thread::Builder::new().name("pdfcraft-folder-search".into()).spawn(move || {
            run_folder_search_worker(&root, &query, options, &cancel, &progress, ctx.as_ref());
        });

        match handle {
            Ok(h) => self.folder_worker = Some(h),
            Err(e) => {
                let mut p = self.folder_progress.lock().unwrap_or_else(PoisonError::into_inner);
                p.running = false;
                p.discovering = false;
                p.error = Some(format!("Could not start search thread: {e}"));
            }
        }
    }

    /// Web builds have no direct filesystem access for recursive folder search.
    #[cfg(target_arch = "wasm32")]
    pub fn start_folder_search(&mut self, _ctx: Option<egui::Context>) {
        let mut p = self.folder_progress.lock().unwrap_or_else(PoisonError::into_inner);
        p.running = false;
        p.discovering = false;
        p.error = Some("Folder search is available in the desktop app.".into());
    }

    /// Wait for the active background folder-search worker to finish (used by deterministic tests).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn wait_for_folder_search(&mut self) {
        if let Some(handle) = self.folder_worker.take() {
            let _ = handle.join();
        }
    }

    /// Launch a non-blocking native folder picker (creating the future on the UI thread for macOS
    /// safety and awaiting it on a worker thread).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn browse_folder(&mut self, ctx: egui::Context) {
        if self.folder_pick.is_some() {
            return;
        }
        let mut dialog = rfd::AsyncFileDialog::new().set_title("Choose a folder to search");
        let existing = PathBuf::from(self.folder_path.trim());
        if existing.is_dir() {
            dialog = dialog.set_directory(&existing);
        }
        let future = dialog.pick_folder();
        let slot: Arc<Mutex<Option<Option<PathBuf>>>> = Arc::new(Mutex::new(None));
        let out = Arc::clone(&slot);
        let spawned = std::thread::Builder::new().name("pdfcraft-search-folder-picker".into()).spawn(move || {
            let picked = pollster::block_on(future).map(|h| h.path().to_path_buf());
            *out.lock().unwrap_or_else(PoisonError::into_inner) = Some(picked);
            ctx.request_repaint();
        });
        if spawned.is_ok() {
            self.folder_pick = Some(slot);
        }
    }

    /// Poll any completed folder-picker dialog and apply the chosen directory.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll_folder_picker(&mut self, ctx: &egui::Context) -> bool {
        let Some(slot) = &self.folder_pick else { return false };
        let finished = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(picked) = finished else { return false };
        self.folder_pick = None;
        if let Some(path) = picked {
            self.folder_path = path.to_string_lossy().into_owned();
            if !self.query.trim().is_empty() {
                self.start_folder_search(Some(ctx.clone()));
            }
            return true;
        }
        false
    }
}

/// Search every open tab immediately, consulting cached [`PageText`] first and extracting missing
/// pages on demand from each tab's PDF bytes.
pub fn search_open_tabs(tabs: &[OpenTabSource], query: &str, options: SearchOptions) -> Vec<TabSearchGroup> {
    let mut cache = HashMap::new();
    search_open_tabs_with_cache(tabs, query, options, &mut cache)
}

fn search_open_tabs_with_cache(
    tabs: &[OpenTabSource],
    query: &str,
    options: SearchOptions,
    cache: &mut HashMap<(DocId, u64, usize), Arc<PageText>>,
) -> Vec<TabSearchGroup> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut groups = Vec::new();
    let mut total_hits = 0usize;

    for tab in tabs {
        if total_hits >= MAX_TOTAL_HITS {
            break;
        }
        let total_pages = tab.page_labels.len();
        let cached_map: BTreeMap<usize, &Arc<PageText>> = tab.cached_texts.iter().map(|(p, t)| (*p, t)).collect();
        let mut renderer: Option<PageRenderer> = None;
        let mut hits = Vec::new();
        let mut searched_pages = 0usize;

        for page in 0..total_pages {
            if hits.len() >= MAX_HITS_PER_FILE || total_hits >= MAX_TOTAL_HITS {
                break;
            }
            let text = if let Some(&cached) = cached_map.get(&page) {
                Some(Arc::clone(cached))
            } else if let Some(cached) = cache.get(&(tab.doc_id, tab.edit_generation, page)) {
                Some(Arc::clone(cached))
            } else if let Some(bytes) = &tab.bytes {
                let r = renderer.get_or_insert_with(|| {
                    PageRenderer::new(
                        Arc::clone(bytes),
                        RenderConfig { password: tab.password.as_deref().map(Arc::<str>::from), ..RenderConfig::default() },
                    )
                });
                let rendered = r.render(RenderRequest { page, kind: RequestKind::Text, tile: None, scale: 1.0, tag: 0, preview: false });
                if let Some(extracted) = rendered.text {
                    if cache.len() >= MAX_CACHED_TAB_TEXTS {
                        cache.clear();
                    }
                    cache.insert((tab.doc_id, tab.edit_generation, page), Arc::clone(&extracted));
                    Some(extracted)
                } else {
                    None
                }
            } else {
                None
            };

            searched_pages += 1;
            let Some(page_text) = text else { continue };
            let remaining = (MAX_HITS_PER_FILE - hits.len()).min(MAX_TOTAL_HITS - total_hits);
            let ranges = page_text.find_opts_limited(trimmed, options.case_sensitive, options.whole_words, remaining);
            let page_label = tab.page_labels.get(page).cloned().unwrap_or_else(|| (page + 1).to_string());
            for (match_index_on_page, range) in ranges.into_iter().enumerate() {
                hits.push(TabSearchHit {
                    doc_id: tab.doc_id,
                    page,
                    page_label: page_label.clone(),
                    match_index_on_page,
                    snippet: build_snippet(&page_text, range, SNIPPET_CONTEXT_GLYPHS),
                });
                total_hits += 1;
            }
        }

        if !hits.is_empty() {
            groups.push(TabSearchGroup { doc_id: tab.doc_id, name: tab.name.clone(), path: tab.path.clone(), hits, searched_pages, total_pages });
        }
    }

    groups
}

/// Recursively discover `.pdf` files under `root` iteratively (no recursion depth limit, skips
/// hidden dot-entries and directory symlinks to prevent cycles).
pub fn discover_pdfs_recursive(root: &Path, cancel: &AtomicBool, max_files: usize) -> Result<Vec<PathBuf>, String> {
    if !root.is_dir() {
        return Err(format!("Folder does not exist: {}", root.display()));
    }
    let mut stack = vec![root.to_path_buf()];
    let mut found = Vec::new();

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) || found.len() >= max_files {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut subdirs = Vec::new();
        let mut pdfs = Vec::new();
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let file_name = entry.file_name();
            if file_name.to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                // Skip symlinked directories to avoid infinite loops; allow symlinked PDF files.
                if let Ok(meta) = std::fs::metadata(&path)
                    && meta.is_file()
                    && is_pdf_path(&path)
                    && meta.len() <= MAX_FOLDER_PDF_BYTES
                {
                    pdfs.push(path);
                }
                continue;
            }
            if ft.is_dir() {
                subdirs.push(path);
            } else if ft.is_file() && is_pdf_path(&path) && entry.metadata().is_ok_and(|m| m.len() <= MAX_FOLDER_PDF_BYTES) {
                pdfs.push(path);
            }
        }
        pdfs.sort();
        subdirs.sort();
        for p in pdfs {
            if found.len() >= max_files {
                break;
            }
            found.push(p);
        }
        // Push subdirs in reverse so alphabetical order is visited first.
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }
    found.sort();
    Ok(found)
}

fn is_pdf_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

/// Extract text and search one PDF file on disk, checking `cancel` before every page.
pub fn search_pdf_file(
    path: &Path,
    query: &str,
    options: SearchOptions,
    cancel: &AtomicBool,
    max_hits: usize,
) -> Result<Vec<FolderSearchHit>, String> {
    if max_hits == 0 || query.trim().is_empty() {
        return Ok(Vec::new());
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(Vec::new());
    }
    let bytes = Arc::new(std::fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?);
    let mut renderer = PageRenderer::new(bytes, RenderConfig::default());
    let page_count = renderer.page_count();
    let mut hits = Vec::new();

    for page in 0..page_count {
        if cancel.load(Ordering::Relaxed) || hits.len() >= max_hits {
            break;
        }
        let rendered = renderer.render(RenderRequest { page, kind: RequestKind::Text, tile: None, scale: 1.0, tag: 0, preview: false });
        let Some(text) = rendered.text else { continue };
        let remaining = max_hits - hits.len();
        for range in text.find_opts_limited(query, options.case_sensitive, options.whole_words, remaining) {
            hits.push(FolderSearchHit { page, snippet: build_snippet(&text, range, SNIPPET_CONTEXT_GLYPHS) });
        }
    }
    Ok(hits)
}

fn run_folder_search_worker(
    root: &Path,
    query: &str,
    options: SearchOptions,
    cancel: &AtomicBool,
    progress: &Mutex<FolderSearchProgress>,
    ctx: Option<&egui::Context>,
) {
    let repaint = || {
        if let Some(c) = ctx {
            c.request_repaint();
        }
    };

    let files = match discover_pdfs_recursive(root, cancel, MAX_FOLDER_FILES) {
        Ok(files) => files,
        Err(err) => {
            let mut p = progress.lock().unwrap_or_else(PoisonError::into_inner);
            p.running = false;
            p.discovering = false;
            p.error = Some(err);
            drop(p);
            repaint();
            return;
        }
    };

    {
        let mut p = progress.lock().unwrap_or_else(PoisonError::into_inner);
        p.discovering = false;
        p.total_files = files.len();
    }
    repaint();

    let mut total_hits = 0usize;
    for path in files {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let budget = MAX_HITS_PER_FILE.min(MAX_TOTAL_HITS.saturating_sub(total_hits));
        let result = if budget > 0 { search_pdf_file(&path, query, options, cancel, budget) } else { Ok(Vec::new()) };

        let mut p = progress.lock().unwrap_or_else(PoisonError::into_inner);
        p.searched_files += 1;
        match result {
            Ok(hits) if !hits.is_empty() => {
                total_hits += hits.len();
                p.total_hits = total_hits;
                let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
                let relative_path =
                    path.strip_prefix(root).ok().and_then(|rel| rel.parent()).map(|parent| parent.to_string_lossy().into_owned()).unwrap_or_default();
                p.groups.push(FolderSearchFileGroup { path, file_name, relative_path, hits });
            }
            Ok(_) => {}
            Err(_) => {
                p.skipped_files += 1;
            }
        }
        drop(p);
        repaint();
    }

    {
        let mut p = progress.lock().unwrap_or_else(PoisonError::into_inner);
        p.running = false;
        p.discovering = false;
        p.cancelled = cancel.load(Ordering::Relaxed);
    }
    repaint();
}

// ───────────────────────────────────────────────────────────────────────────── UI widgets

/// Sleek 3-way segmented scope bar (`This file` | `Open tabs` | `Folder`).
///
/// Returns `true` when the selected scope changed.
pub fn scope_bar(ui: &mut egui::Ui, t: &Tokens, scope: &mut SearchScope) -> bool {
    let mut changed = false;
    let width = ui.available_width().max(120.0);
    let height = 28.0;
    let (bar_rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    ui.painter().rect(bar_rect, CornerRadius::same(7), t.hover, Stroke::new(1.0, t.border), egui::StrokeKind::Inside);

    let inner = bar_rect.shrink(2.0);
    let seg_w = inner.width() / SearchScope::ALL.len() as f32;
    for (idx, item) in SearchScope::ALL.into_iter().enumerate() {
        let seg_rect = Rect::from_min_size(egui::pos2(inner.left() + seg_w * idx as f32, inner.top()), vec2(seg_w, inner.height()));
        let resp = ui.interact(seg_rect, ui.id().with(("search-scope-seg", idx)), Sense::click());
        let active = *scope == item;
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), active, item.label()));

        if active {
            ui.painter().rect(seg_rect, CornerRadius::same(5), t.card, Stroke::new(1.0, t.accent.gamma_multiply(0.55)), egui::StrokeKind::Inside);
        } else if resp.hovered() {
            ui.painter().rect_filled(seg_rect, CornerRadius::same(5), t.pressed.gamma_multiply(0.55));
        }

        let font = if active { theme::semibold(11.5) } else { theme::medium(11.5) };
        let color = if active { t.accent_text } else { t.text_muted };
        ui.painter().text(seg_rect.center(), Align2::CENTER_CENTER, item.label(), font, color);

        if theme::hand(resp).clicked() && !active {
            *scope = item;
            changed = true;
        }
    }
    changed
}

/// Render the `AllOpenTabs` search view inside the Search side panel.
pub fn all_tabs_panel(ui: &mut egui::Ui, t: &Tokens, state: &mut MultiSearchState, open_tabs: &[OpenTabSource]) -> Option<SearchAction> {
    widgets::begin_dialog(ui);
    ui.label(egui::RichText::new("Search across all open tabs").color(t.text_muted));
    let input = ui.add(
        widgets::line(&mut state.query).id(egui::Id::new("multi-search-tabs-input")).hint_text("Search open tabs…").desired_width(f32::INFINITY),
    );
    if state.focus_input {
        input.request_focus();
        state.focus_input = false;
    }

    ui.horizontal(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.bg_stroke = Stroke::new(1.0, t.border);
        w.inactive.bg_fill = t.hover;
        let a = ui.add(widgets::checkbox(&mut state.options.whole_words, "Whole words only")).changed();
        let b = ui.add(widgets::checkbox(&mut state.options.case_sensitive, "Case-sensitive")).changed();
        if a || b {
            state.invalidate_open_tabs();
        }
    });

    state.refresh_open_tabs(open_tabs);

    ui.add_space(6.0);
    let total_hits: usize = state.tab_groups.iter().map(|g| g.hits.len()).sum();
    let status = if state.query.trim().is_empty() {
        format!("Ready to search {} open {}", open_tabs.len(), if open_tabs.len() == 1 { "tab" } else { "tabs" })
    } else if total_hits == 0 {
        format!("No matches across {} open {}", open_tabs.len(), if open_tabs.len() == 1 { "tab" } else { "tabs" })
    } else {
        format!(
            "{total_hits} {} in {} {}",
            if total_hits == 1 { "match" } else { "matches" },
            state.tab_groups.len(),
            if state.tab_groups.len() == 1 { "tab" } else { "tabs" }
        )
    };
    ui.label(egui::RichText::new(status).font(theme::semibold(12.5)).color(t.text));
    ui.add_space(4.0);

    let mut action = None;
    let query = state.query.clone();
    for group in &state.tab_groups {
        ui.add_space(4.0);
        egui::Frame::NONE.fill(t.chrome).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(icons::image("file-text", 14.0, t.accent_text));
                ui.add(egui::Label::new(egui::RichText::new(&group.name).font(theme::semibold(12.5)).color(t.text)).truncate());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(egui::RichText::new(format!("{}", group.hits.len())).small().color(t.accent_text));
                });
            });
        });
        for hit in &group.hits {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("p. {}", hit.page_label)).small().color(t.text_faint));
                let job = snippet_layout_job(t, &hit.snippet, ui.available_width());
                let resp = ui.add(egui::Button::selectable(false, job).wrap()).on_hover_text("Switch to tab and jump to page");
                if theme::hand(resp).clicked() {
                    action = Some(SearchAction::SwitchTabAtPage {
                        doc_id: hit.doc_id,
                        page: hit.page,
                        query: query.clone(),
                        match_index_on_page: hit.match_index_on_page,
                    });
                }
            });
        }
    }

    action
}

/// Render the recursive `Folder` search view inside the Search side panel.
pub fn folder_panel(ui: &mut egui::Ui, t: &Tokens, state: &mut MultiSearchState) -> Option<SearchAction> {
    #[cfg(not(target_arch = "wasm32"))]
    state.poll_folder_picker(ui.ctx());

    widgets::begin_dialog(ui);
    ui.label(egui::RichText::new("Folder to search recursively").color(t.text_muted));
    let mut trigger_search = false;
    ui.horizontal(|ui| {
        let browse_w = 30.0;
        let path_w = (ui.available_width() - browse_w - ui.spacing().item_spacing.x).max(80.0);
        let path_resp = ui
            .add(widgets::line(&mut state.folder_path).id(egui::Id::new("multi-search-folder-path")).hint_text("Folder path…").desired_width(path_w));
        if path_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            trigger_search = true;
        }
        if icons::button(ui, "folder-open", browse_w, false, "Browse for folder…").clicked() {
            #[cfg(not(target_arch = "wasm32"))]
            state.browse_folder(ui.ctx().clone());
        }
    });

    ui.add_space(4.0);
    let query_resp = ui.add(
        widgets::line(&mut state.query).id(egui::Id::new("multi-search-folder-input")).hint_text("Word or phrase…").desired_width(f32::INFINITY),
    );
    if state.focus_input {
        query_resp.request_focus();
        state.focus_input = false;
    }
    if query_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        trigger_search = true;
    }

    ui.horizontal(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.bg_stroke = Stroke::new(1.0, t.border);
        w.inactive.bg_fill = t.hover;
        let _ = ui.add(widgets::checkbox(&mut state.options.whole_words, "Whole words only"));
        let _ = ui.add(widgets::checkbox(&mut state.options.case_sensitive, "Case-sensitive"));
    });

    let snap = state.folder_snapshot();
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if snap.running {
            if widgets::pill_button(ui, "Cancel", false).clicked() {
                state.cancel_folder_search();
            }
        } else {
            let can_search = !state.query.trim().is_empty() && !state.folder_path.trim().is_empty();
            if ui.add_enabled_ui(can_search, |ui| widgets::pill_button(ui, "Search folder", true)).inner.clicked() {
                trigger_search = true;
            }
        }
    });

    if trigger_search {
        state.start_folder_search(Some(ui.ctx().clone()));
    }

    let snap = state.folder_snapshot();
    ui.add_space(6.0);
    let status = snap.status_line();
    if !status.is_empty() {
        let color = if snap.error.is_some() { Color32::from_rgb(0xC9, 0x37, 0x2C) } else { t.text };
        ui.label(egui::RichText::new(status).font(theme::semibold(12.5)).color(color));
    }

    if snap.running {
        let frac = if snap.total_files > 0 { (snap.searched_files as f32 / snap.total_files as f32).clamp(0.0, 1.0) } else { 0.0 };
        let bar_w = ui.available_width().max(40.0);
        let (bar_rect, _) = ui.allocate_exact_size(vec2(bar_w, 4.0), Sense::hover());
        ui.painter().rect_filled(bar_rect, CornerRadius::same(2), t.hover);
        let fill_w = (bar_rect.width() * frac).max(if snap.discovering { bar_rect.width() * 0.25 } else { 0.0 });
        let fill_rect = Rect::from_min_size(bar_rect.min, vec2(fill_w, bar_rect.height()));
        ui.painter().rect_filled(fill_rect, CornerRadius::same(2), t.accent);
        ui.ctx().request_repaint();
    }

    ui.add_space(4.0);
    let mut action = None;
    let query = if snap.query.is_empty() { state.query.clone() } else { snap.query.clone() };
    for group in &snap.groups {
        ui.add_space(4.0);
        egui::Frame::NONE.fill(t.chrome).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::symmetric(8, 5)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(icons::image("file-search", 14.0, t.accent_text));
                ui.vertical(|ui| {
                    ui.add(egui::Label::new(egui::RichText::new(&group.file_name).font(theme::semibold(12.5)).color(t.text)).truncate());
                    if !group.relative_path.is_empty() {
                        ui.add(egui::Label::new(egui::RichText::new(&group.relative_path).small().color(t.text_faint)).truncate());
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(egui::RichText::new(format!("{}", group.hits.len())).small().color(t.accent_text));
                });
            });
        });
        for hit in &group.hits {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("p. {}", hit.page + 1)).small().color(t.text_faint));
                let job = snippet_layout_job(t, &hit.snippet, ui.available_width());
                let resp = ui.add(egui::Button::selectable(false, job).wrap()).on_hover_text("Open file at this page");
                if theme::hand(resp).clicked() {
                    action = Some(SearchAction::OpenFileAtPage { path: group.path.clone(), page: hit.page, query: query.clone() });
                }
            });
        }
    }

    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::ViewDefaults;
    use pdfcraft_engine::Session;

    fn make_temp_dir(label: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-multi-search-{label}-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn pdf_with_text(session: &Session, title: &str, text: &str) -> Arc<Vec<u8>> {
        session.create_from_text(title, text).unwrap()
    }

    #[test]
    fn all_open_tabs_search_finds_matches_across_multiple_tabs_and_groups_by_file() {
        let mut session = Session::new();
        let bytes_a = pdf_with_text(&session, "Alpha", "Quarterly revenue forecast shows strong Aurora growth.");
        let bytes_b = pdf_with_text(&session, "Beta", "Legal addendum for Aurora compliance and audit review.");
        let bytes_c = pdf_with_text(&session, "Gamma", "Unrelated appendix without the keyword.");

        let id_a = session.open("alpha.pdf", Some("/docs/alpha.pdf".into()), bytes_a, None).unwrap();
        let id_b = session.open("beta.pdf", Some("/docs/beta.pdf".into()), bytes_b, None).unwrap();
        let id_c = session.open("gamma.pdf", Some("/docs/gamma.pdf".into()), bytes_c, None).unwrap();

        let views = vec![
            DocView::new(id_a, &session.get(id_a).unwrap().info, ViewDefaults::default()),
            DocView::new(id_b, &session.get(id_b).unwrap().info, ViewDefaults::default()),
            DocView::new(id_c, &session.get(id_c).unwrap().info, ViewDefaults::default()),
        ];

        // Even with empty `view.texts`, snapshot + search extracts text on demand immediately.
        let tabs = snapshot_open_tabs(&session, &views);
        let mut state = MultiSearchState::default();
        state.scope = SearchScope::AllOpenTabs;
        state.query = "aurora".into();
        state.refresh_open_tabs(&tabs);

        assert_eq!(state.tab_groups.len(), 2);
        assert_eq!(state.tab_groups[0].doc_id, id_a);
        assert_eq!(state.tab_groups[0].hits.len(), 1);
        assert!(state.tab_groups[0].hits[0].snippet.matched.eq_ignore_ascii_case("aurora"));
        assert_eq!(state.tab_groups[1].doc_id, id_b);
        assert_eq!(state.tab_groups[1].hits.len(), 1);

        // Case-sensitive option filters out lowercase query against capitalized "Aurora".
        state.options.case_sensitive = true;
        state.invalidate_open_tabs();
        state.refresh_open_tabs(&tabs);
        assert!(state.tab_groups.is_empty());

        state.query = "Aurora".into();
        state.refresh_open_tabs(&tabs);
        assert_eq!(state.tab_groups.len(), 2);
    }

    #[test]
    fn recursive_folder_search_finds_hits_across_nested_pdfs_and_tracks_progress() {
        let session = Session::new();
        let root = make_temp_dir("recursive");
        let sub = root.join("nested").join("2026");
        std::fs::create_dir_all(&sub).unwrap();

        let p1 = root.join("invoice_01.pdf");
        let p2 = sub.join("summary_q4.pdf");
        let p3 = sub.join("notes.pdf");
        let corrupt = root.join("broken.pdf");
        let ignored = root.join("readme.txt");

        std::fs::write(&p1, pdf_with_text(&session, "Invoice", "Invoice total for Cobalt Dynamics.").as_ref()).unwrap();
        std::fs::write(&p2, pdf_with_text(&session, "Summary", "Annual Cobalt partnership milestone reached.").as_ref()).unwrap();
        std::fs::write(&p3, pdf_with_text(&session, "Notes", "Meeting agenda without target term.").as_ref()).unwrap();
        std::fs::write(&corrupt, b"not-a-valid-pdf").unwrap();
        std::fs::write(&ignored, b"Cobalt should be ignored because it is a txt file").unwrap();

        let mut state = MultiSearchState::default();
        state.scope = SearchScope::Folder;
        state.folder_path = root.to_string_lossy().into_owned();
        state.query = "cobalt".into();
        state.start_folder_search(None);
        state.wait_for_folder_search();

        let snap = state.folder_snapshot();
        assert!(!snap.running);
        assert!(!snap.cancelled);
        assert!(snap.error.is_none());
        // 4 .pdf files discovered (invoice_01, summary_q4, notes, broken); readme.txt ignored.
        assert_eq!(snap.total_files, 4);
        assert_eq!(snap.searched_files, 4);
        assert_eq!(snap.groups.len(), 2);
        assert_eq!(snap.total_hits, 2);

        let names: Vec<&str> = snap.groups.iter().map(|g| g.file_name.as_str()).collect();
        assert!(names.contains(&"invoice_01.pdf"));
        assert!(names.contains(&"summary_q4.pdf"));
        let nested_group = snap.groups.iter().find(|g| g.file_name == "summary_q4.pdf").unwrap();
        assert!(nested_group.relative_path.contains("nested"));
        assert_eq!(nested_group.hits[0].page, 0);
        assert!(nested_group.hits[0].snippet.matched.eq_ignore_ascii_case("cobalt"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_search_reports_error_on_missing_directory_and_formats_live_progress() {
        let mut state = MultiSearchState::default();
        state.scope = SearchScope::Folder;
        state.folder_path = r"C:\definitely-nonexistent-pdfcraft-dir-xyz-999".into();
        state.query = "test".into();
        state.start_folder_search(None);
        let snap = state.folder_snapshot();
        assert!(!snap.running);
        assert!(snap.error.is_some());

        let running = FolderSearchProgress { running: true, searched_files: 7, total_files: 25, ..Default::default() };
        assert_eq!(running.status_line(), "Searched 7 of 25 files…");
    }

    #[test]
    fn folder_discovery_respects_cancellation_flag() {
        let session = Session::new();
        let root = make_temp_dir("cancel");
        std::fs::write(root.join("a.pdf"), pdf_with_text(&session, "A", "hello").as_ref()).unwrap();

        let cancel = AtomicBool::new(true);
        let found = discover_pdfs_recursive(&root, &cancel, MAX_FOLDER_FILES).unwrap();
        assert!(found.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scope_bar_and_panels_render_cleanly_in_headless_egui() {
        let mut state = MultiSearchState::default();
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeKind::Light);
        egui_extras::install_image_loaders(&ctx);
        let t = Tokens::for_kind(crate::theme::ThemeKind::Light);

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = scope_bar(ui, &t, &mut state.scope);
            let _ = all_tabs_panel(ui, &t, &mut state, &[]);
            let _ = folder_panel(ui, &t, &mut state);
        });
        out.textures_delta.clear();
    }
}
