//! Cross-folder recursive PDF search with bounded multi-threaded text extraction.
//!
//! Used by both the MCP tool `folder_search` and `pdfcraft-cli search-folder`. Returns structured
//! `{ path, file_name, page, snippet, match_count }` results ready to pass directly to `gui_open`.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pdfcraft_render::{PageRenderer, PageText, RenderConfig, RenderRequest, RequestKind};
use serde_json::{Value, json};

use crate::{Args, Automation, Result, ToolError, failed};

/// Hard caps to keep untrusted tool calls bounded in time and memory.
pub const DEFAULT_MAX_DEPTH: usize = 8;
pub const MAX_ALLOWED_DEPTH: usize = 64;
pub const DEFAULT_MAX_FILES: usize = 500;
pub const MAX_ALLOWED_FILES: usize = 10_000;
pub const DEFAULT_MAX_MATCHES: usize = 200;
pub const MAX_ALLOWED_MATCHES: usize = 5_000;
pub const DEFAULT_MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
pub const DEFAULT_SNIPPET_CHARS: usize = 180;
const MAX_WORKERS: usize = 6;

/// Configuration for [`search_folder`].
#[derive(Clone, Debug)]
pub struct FolderSearchOptions {
    pub query: String,
    pub max_depth: usize,
    pub max_files: usize,
    pub max_matches: usize,
    pub case_sensitive: bool,
    pub whole_word: bool,
    /// Optional glob matched case-insensitively against file name (or relative path if it contains `/`).
    pub glob: Option<String>,
    pub max_file_bytes: u64,
    pub snippet_chars: usize,
}

impl FolderSearchOptions {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            max_depth: DEFAULT_MAX_DEPTH,
            max_files: DEFAULT_MAX_FILES,
            max_matches: DEFAULT_MAX_MATCHES,
            case_sensitive: false,
            whole_word: false,
            glob: None,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            snippet_chars: DEFAULT_SNIPPET_CHARS,
        }
    }
}

/// One page in one PDF that matched the search query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSearchMatch {
    /// Clean file path suitable for passing straight to `gui_open` or `doc_open`.
    pub path: String,
    pub file_name: String,
    pub relative_path: String,
    /// 1-based page number.
    pub page: usize,
    pub snippet: String,
    /// Number of query occurrences found on this page.
    pub match_count: usize,
}

/// Aggregated search outcome across a directory tree of PDFs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSearchResult {
    pub folder: String,
    pub query: String,
    pub files_discovered: usize,
    pub files_searched: usize,
    pub files_skipped: usize,
    pub files_errored: usize,
    pub total_matches: usize,
    pub truncated: bool,
    pub matches: Vec<FolderSearchMatch>,
}

impl FolderSearchResult {
    pub fn to_json(&self) -> Value {
        let matches: Vec<Value> = self
            .matches
            .iter()
            .map(|m| {
                json!({
                    "path": m.path,
                    "file_name": m.file_name,
                    "relative_path": m.relative_path,
                    "page": m.page,
                    "snippet": m.snippet,
                    "match_count": m.match_count,
                })
            })
            .collect();
        json!({
            "folder": self.folder,
            "query": self.query,
            "files_discovered": self.files_discovered,
            "files_searched": self.files_searched,
            "files_skipped": self.files_skipped,
            "files_errored": self.files_errored,
            "total_matches": self.total_matches,
            "match_entries": self.matches.len(),
            "truncated": self.truncated,
            "matches": matches,
        })
    }
}

/// Case-insensitive wildcard matcher supporting `*` (zero or more chars) and `?` (single char).
/// Iterative linear/bounded backtracking with no recursion or regex engine overhead.
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.to_lowercase().chars().collect();
    let txt: Vec<char> = text.to_lowercase().chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while t < txt.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == txt[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, t));
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

/// Strip Windows verbatim prefix (`\\?\C:\...`) while preserving UNC paths.
fn clean_path_string(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(stripped) = s.strip_prefix(r"\\?\")
            && !stripped.starts_with("UNC\\")
            && stripped.as_bytes().get(1) == Some(&b':')
        {
            return stripped.to_owned();
        }
    }
    s.into_owned()
}

/// Normalize path separators to `/` for portable `relative_path` values and glob matching.
fn normalized_relative(base: &Path, full: &Path) -> String {
    let rel = full.strip_prefix(base).unwrap_or(full);
    rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// Discover PDFs under `root` up to `max_depth` and `max_files`, skipping symbolic links so
/// cyclic links never loop and `--root` confinement cannot be bypassed through a nested symlink.
fn collect_pdfs(root: &Path, options: &FolderSearchOptions) -> std::result::Result<(Vec<(PathBuf, String)>, bool), String> {
    let mut files: Vec<(PathBuf, String)> = Vec::new();
    let mut truncated = false;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let glob_uses_path = options.glob.as_deref().is_some_and(|g| g.contains('/') || g.contains('\\'));
    let normalized_glob = options.glob.as_deref().map(|g| g.replace('\\', "/"));

    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        // Push subdirectories in reverse order so lexicographically earlier folders are visited first.
        let mut subdirs = Vec::new();
        for path in children {
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if depth < options.max_depth {
                    subdirs.push((path, depth + 1));
                }
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let is_pdf = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
            if !is_pdf {
                continue;
            }
            let rel = normalized_relative(root, &path);
            if let Some(ref pat) = normalized_glob {
                let candidate = if glob_uses_path { rel.as_str() } else { path.file_name().and_then(|n| n.to_str()).unwrap_or("") };
                if !glob_matches(pat, candidate) {
                    continue;
                }
            }
            if files.len() >= options.max_files {
                truncated = true;
                return Ok((files, truncated));
            }
            files.push((path, rel));
        }
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }
    Ok((files, truncated))
}

/// Build a single-line human-readable snippet centred around `first_match` in `page_text`.
fn build_snippet(page_text: &PageText, first_match: std::ops::Range<usize>, max_chars: usize) -> String {
    let total_glyphs = page_text.glyphs.len();
    if total_glyphs == 0 {
        return String::new();
    }
    let ctx_before = 45usize;
    let ctx_after = 95usize;
    let start = first_match.start.saturating_sub(ctx_before);
    let end = first_match.end.saturating_add(ctx_after).min(total_glyphs);
    let raw = page_text.text_of(start..end);
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    let cap = max_chars.max(24);
    let chars: Vec<char> = normalized.chars().collect();
    if chars.len() <= cap {
        out.push_str(&normalized);
        if end < total_glyphs {
            out.push('…');
        }
    } else {
        for c in chars.into_iter().take(cap.saturating_sub(1)) {
            out.push(c);
        }
        out.push('…');
    }
    out
}

/// Search one PDF file for `options.query`, returning matching pages.
fn search_one_pdf(
    path: &Path,
    relative_path: &str,
    options: &FolderSearchOptions,
    found_counter: &AtomicUsize,
    hit_limit: &AtomicBool,
) -> std::result::Result<Vec<FolderSearchMatch>, FileIssue> {
    let meta = std::fs::metadata(path).map_err(|_| FileIssue::Error)?;
    if meta.len() > options.max_file_bytes {
        return Err(FileIssue::Skipped);
    }
    let bytes = std::fs::read(path).map_err(|_| FileIssue::Error)?;
    let bytes = Arc::new(bytes);
    let mut renderer = PageRenderer::new(bytes, RenderConfig::default());
    let page_count = renderer.page_count();
    if page_count == 0 {
        return Err(FileIssue::Error);
    }
    let display_path = clean_path_string(path);
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| relative_path.to_owned());
    let mut out = Vec::new();
    for page_idx in 0..page_count {
        if found_counter.load(Ordering::Relaxed) >= options.max_matches {
            hit_limit.store(true, Ordering::Relaxed);
            break;
        }
        let rendered = renderer.render(RenderRequest { page: page_idx, kind: RequestKind::Text, tile: None, scale: 1.0, tag: 0, preview: false });
        if rendered.error.is_some() {
            continue;
        }
        let Some(page_text) = rendered.text else { continue };
        let ranges = page_text.find_opts(&options.query, options.case_sensitive, options.whole_word);
        if ranges.is_empty() {
            continue;
        }
        let prev = found_counter.fetch_add(1, Ordering::Relaxed);
        if prev >= options.max_matches {
            hit_limit.store(true, Ordering::Relaxed);
            break;
        }
        let snippet = build_snippet(&page_text, ranges[0].clone(), options.snippet_chars);
        out.push(FolderSearchMatch {
            path: display_path.clone(),
            file_name: file_name.clone(),
            relative_path: relative_path.to_owned(),
            page: page_idx + 1,
            snippet,
            match_count: ranges.len(),
        });
    }
    Ok(out)
}

enum FileIssue {
    Skipped,
    Error,
}

/// Recursively search PDFs under `root` using bounded multi-threaded extraction (`std::thread::scope`).
pub fn search_folder(root: &Path, options: &FolderSearchOptions) -> std::result::Result<FolderSearchResult, String> {
    if options.query.trim().is_empty() {
        return Err("query must not be empty".into());
    }
    if !root.exists() {
        return Err(format!("{}: folder does not exist", root.display()));
    }
    if !root.is_dir() {
        return Err(format!("{}: not a directory", root.display()));
    }
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let (files, files_truncated) = collect_pdfs(&root_canon, options)?;
    let files_discovered = files.len();

    let next_file = AtomicUsize::new(0);
    let found_counter = AtomicUsize::new(0);
    let hit_limit = AtomicBool::new(false);
    let files_searched = AtomicUsize::new(0);
    let files_skipped = AtomicUsize::new(0);
    let files_errored = AtomicUsize::new(0);

    let workers = if cfg!(target_arch = "wasm32") || files.len() <= 1 {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get()).min(MAX_WORKERS).min(files.len()).max(1)
    };

    let mut matches: Vec<FolderSearchMatch> = if workers <= 1 {
        let mut local = Vec::new();
        for (path, rel) in &files {
            if found_counter.load(Ordering::Relaxed) >= options.max_matches {
                hit_limit.store(true, Ordering::Relaxed);
                break;
            }
            match search_one_pdf(path, rel, options, &found_counter, &hit_limit) {
                Ok(m) => {
                    files_searched.fetch_add(1, Ordering::Relaxed);
                    local.extend(m);
                }
                Err(FileIssue::Skipped) => {
                    files_skipped.fetch_add(1, Ordering::Relaxed);
                }
                Err(FileIssue::Error) => {
                    files_errored.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        local
    } else {
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                handles.push(scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        if found_counter.load(Ordering::Relaxed) >= options.max_matches {
                            hit_limit.store(true, Ordering::Relaxed);
                            break;
                        }
                        let idx = next_file.fetch_add(1, Ordering::Relaxed);
                        let Some((path, rel)) = files.get(idx) else { break };
                        match search_one_pdf(path, rel, options, &found_counter, &hit_limit) {
                            Ok(m) => {
                                files_searched.fetch_add(1, Ordering::Relaxed);
                                local.extend(m);
                            }
                            Err(FileIssue::Skipped) => {
                                files_skipped.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(FileIssue::Error) => {
                                files_errored.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                    local
                }));
            }
            let mut combined = Vec::new();
            for handle in handles {
                if let Ok(part) = handle.join() {
                    combined.extend(part);
                }
            }
            combined
        })
    };

    matches.sort_by(|a, b| a.relative_path.cmp(&b.relative_path).then_with(|| a.page.cmp(&b.page)));
    let mut truncated = files_truncated || hit_limit.load(Ordering::Relaxed);
    if matches.len() > options.max_matches {
        matches.truncate(options.max_matches);
        truncated = true;
    }
    let total_matches = matches.iter().map(|m| m.match_count).sum();

    Ok(FolderSearchResult {
        folder: clean_path_string(&root_canon),
        query: options.query.clone(),
        files_discovered,
        files_searched: files_searched.load(Ordering::Relaxed),
        files_skipped: files_skipped.load(Ordering::Relaxed),
        files_errored: files_errored.load(Ordering::Relaxed),
        total_matches,
        truncated,
        matches,
    })
}

impl Automation {
    pub(crate) fn folder_search(&self, a: &Args) -> Result<Value> {
        let raw_folder = a.str("folder")?;
        if raw_folder.trim().is_empty() || raw_folder.contains('\0') {
            return Err(ToolError::InvalidArgs("folder must be a non-empty directory path".into()));
        }
        let query = a.str("query")?;
        if query.trim().is_empty() || query.len() > 1000 {
            return Err(ToolError::InvalidArgs("query must be 1–1000 non-whitespace characters".into()));
        }
        let max_depth = match a.opt_int("max_depth")? {
            None => DEFAULT_MAX_DEPTH,
            Some(d) if (0..=MAX_ALLOWED_DEPTH as i64).contains(&d) => d as usize,
            Some(d) => return Err(ToolError::InvalidArgs(format!("max_depth must be between 0 and {MAX_ALLOWED_DEPTH} (got {d})"))),
        };
        let max_files = match a.opt_int("max_files")? {
            None => DEFAULT_MAX_FILES,
            Some(n) if (1..=MAX_ALLOWED_FILES as i64).contains(&n) => n as usize,
            Some(n) => return Err(ToolError::InvalidArgs(format!("max_files must be between 1 and {MAX_ALLOWED_FILES} (got {n})"))),
        };
        let max_matches = match a.opt_int("max_matches")? {
            None => DEFAULT_MAX_MATCHES,
            Some(n) if (1..=MAX_ALLOWED_MATCHES as i64).contains(&n) => n as usize,
            Some(n) => return Err(ToolError::InvalidArgs(format!("max_matches must be between 1 and {MAX_ALLOWED_MATCHES} (got {n})"))),
        };
        let case_sensitive = a.opt_bool("case_sensitive")?.unwrap_or(false);
        let whole_word = a.opt_bool("whole_word")?.unwrap_or(false);
        let glob = match a.opt_str("glob")? {
            None => None,
            Some(g) if g.trim().is_empty() || g.len() > 256 => {
                return Err(ToolError::InvalidArgs("glob must be 1–256 non-whitespace characters".into()));
            }
            Some(g) => Some(g.trim().to_owned()),
        };

        let folder = self.resolve(raw_folder, false)?;
        let options = FolderSearchOptions {
            query: query.to_owned(),
            max_depth,
            max_files,
            max_matches,
            case_sensitive,
            whole_word,
            glob,
            ..FolderSearchOptions::new(query)
        };
        let result = search_folder(&folder, &options).map_err(failed)?;
        Ok(result.to_json())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Content;

    /// Build a minimal valid PDF with one stream per page containing the given text lines.
    fn make_pdf(pages: &[&str]) -> Vec<u8> {
        let mut objs: Vec<String> = vec!["<< /Type /Catalog /Pages 2 0 R >>".into()];
        let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
        objs.push(format!("<< /Type /Pages /Kids [{}] /Count {} /MediaBox [0 0 612 792] >>", kids.join(" "), pages.len()));
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
        for (i, text) in pages.iter().enumerate() {
            objs.push(format!("<< /Type /Page /Parent 2 0 R /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> >> >>", 5 + 2 * i));
            let escaped = text.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
            let body = format!("BT /F1 14 Tf 50 700 Td ({escaped}) Tj ET");
            objs.push(format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()));
        }
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pdfcraft-folder-search-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn glob_matcher_supports_wildcards_case_insensitively() {
        assert!(glob_matches("*invoice*.pdf", "2026-Invoice-01.PDF"));
        assert!(glob_matches("q?-report.pdf", "Q3-Report.pdf"));
        assert!(!glob_matches("q?-report.pdf", "Q10-Report.pdf"));
        assert!(glob_matches("sub/*.pdf", "sub/a.pdf"));
        assert!(!glob_matches("contract*.pdf", "invoice-1.pdf"));
    }

    #[test]
    fn searches_nested_pdfs_with_filters_limits_and_root_confinement() {
        let dir = temp_dir("nested");
        let sub = dir.join("2026").join("invoices");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join("summary.pdf"), make_pdf(&["Annual Report Overview", "Contains ACME Corp and acme totals"])).unwrap();
        std::fs::write(sub.join("inv-101.pdf"), make_pdf(&["Invoice #101 for ACME Industries", "Line items without keyword"])).unwrap();
        std::fs::write(sub.join("notes.pdf"), make_pdf(&["Random meeting notes about acme-ish ideas"])).unwrap();
        std::fs::write(sub.join("broken.pdf"), b"not a valid pdf").unwrap();
        std::fs::write(sub.join("ignored.txt"), b"ACME in plain text").unwrap();

        // Full recursive case-insensitive search
        let res = search_folder(&dir, &FolderSearchOptions::new("acme")).unwrap();
        assert_eq!(res.files_discovered, 4);
        assert_eq!(res.files_searched, 3);
        assert_eq!(res.files_errored, 1);
        assert_eq!(res.matches.len(), 3);
        assert_eq!(res.total_matches, 4); // 2 on summary.pdf p2 + 1 on inv-101.pdf p1 + 1 on notes.pdf p1
        assert!(!res.truncated);
        let summary_hit = res.matches.iter().find(|m| m.file_name == "summary.pdf").unwrap();
        assert_eq!(summary_hit.page, 2);
        assert_eq!(summary_hit.match_count, 2);
        assert!(summary_hit.snippet.contains("ACME"));

        // Case-sensitive + whole_word + glob filter
        let mut opts = FolderSearchOptions::new("ACME");
        opts.case_sensitive = true;
        opts.whole_word = true;
        opts.glob = Some("inv-*.pdf".into());
        let filtered = search_folder(&dir, &opts).unwrap();
        assert_eq!(filtered.files_discovered, 1);
        assert_eq!(filtered.matches.len(), 1);
        assert_eq!(filtered.matches[0].file_name, "inv-101.pdf");
        assert_eq!(filtered.matches[0].page, 1);

        // Depth limit 0 sees only root folder (summary.pdf)
        let mut shallow = FolderSearchOptions::new("acme");
        shallow.max_depth = 0;
        let shallow_res = search_folder(&dir, &shallow).unwrap();
        assert_eq!(shallow_res.files_discovered, 1);
        assert_eq!(shallow_res.matches.len(), 1);
        assert_eq!(shallow_res.matches[0].file_name, "summary.pdf");

        // Tool invocation via Automation with --root confinement
        let mut auto = Automation::new().with_root(&dir).unwrap();
        let out = match auto.call("folder_search", &json!({ "folder": ".", "query": "ACME", "max_matches": 1 })).unwrap().remove(0) {
            Content::Json(v) => v,
            other => panic!("expected JSON, got {other:?}"),
        };
        assert_eq!(out["match_entries"], 1);
        assert_eq!(out["truncated"], true);
        // Root escape must be refused
        assert!(auto.call("folder_search", &json!({ "folder": "..", "query": "ACME" })).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
