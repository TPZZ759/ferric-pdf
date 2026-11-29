//! pdfcraft-cli — headless PdfCraft.
//!
//! Usage: `pdfcraft-cli --help`, which prints `USAGE` below.
//!
//! `run` and `mcp` drive the same tool table (`pdfcraft-automation`). In `run`, values parse as
//! JSON when they can (`pages=[1,3]`, `degrees=90`) and are strings otherwise. A script runs its
//! steps in one session, so `doc_open` returns id 1, the next document id 2, and so on. A step's
//! `"out"` (like `--out`) saves its image there. With `--root DIR`, every path a tool or step
//! names, `"out"` included, must be inside DIR, and relative paths resolve inside it.
//!
//! The MCP server never starts on its own: it runs only when this command is launched (normally
//! by an agent configured to use it), talks only over stdio, and exits when stdin closes.
//!
//! `check` is the robustness harness: every file is opened, inspected and fully rendered in a
//! *separate child process* with a wall-clock timeout, so hangs, panics and aborts in any
//! dependency are observed and reported instead of taking the harness down.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pdfcraft_engine::export::ImageFormat;
use pdfcraft_render::{PageRenderer, RenderConfig, RenderRequest, RequestKind, inspect};

/// The `mcp` lines of [`USAGE`]: only a build with the `mcp` feature has the command.
#[cfg(feature = "mcp")]
macro_rules! mcp_usage {
    () => {
        "\
ferricpdf-cli mcp    [--root DIR] [--compact]              MCP server on stdin/stdout (opt-in)
                                                           --compact lists a core set of tools plus tool_search and tool_call
ferricpdf-cli install-mcp [--target claude-desktop|claude-code|antigravity|print]
                      [--dry-run] [--config PATH] [--root DIR] [--full]
                                                           print or merge the FerricPDF MCP server config
"
    };
}
#[cfg(not(feature = "mcp"))]
macro_rules! mcp_usage {
    () => {
        ""
    };
}

/// The full usage, printed by `--help` (also after a command, e.g. `render --help`).
const USAGE: &str = concat!(
    "\
ferricpdf-cli info   <file.pdf> [--password PW]            document summary as JSON
ferricpdf-cli render <file.pdf> --page N [--dpi 96] --out x.png   (.png, .jpg, .tif or .pam)
ferricpdf-cli text   <file.pdf> [--page N]                  extracted text (pages separated by form feeds)
ferricpdf-cli search-folder <dir> <query> [--json] [--case-sensitive] [--whole-word]
                      [--max-matches N] [--max-files N] [--max-depth N] [--glob PATTERN]
ferricpdf-cli extract-tables <file.pdf> [--pages 1-3] [--format json|csv|markdown] [--password PW]
ferricpdf-cli handwriting-extract <file.pdf> [--pages 1-3] [--format text|markdown|json]
                      [--dpi 240] [--out-pdf searchable.pdf] [--out-ink ink.png] [--out-vector vec.pdf]
                      [--no-rules] [--no-trocr] [--password PW]
ferricpdf-cli handwriting-edit <in.pdf> --page N --rect x0,y0,x1,y1 --text TEXT --out out.pdf
                      [--mode match_writer|preset|typed] [--style Caveat] [--password PW]
ferricpdf-cli polish  <in.pdf> --out clean.pdf [--maximum] [--keep-searchable-text]
                      [--strip-bookmarks] [--keep-annotations] [--flatten-dpi 300] [--json] [--password PW]
ferricpdf-cli batch-scan <input-dir> <output-dir> [--ocr] [--lang auto] [--bw] [--deskew] [--json]
ferricpdf-cli edit   <in.pdf> --out out.pdf [--rotate 1,3:90] [--delete 2,4] [--move 5:1]
                      [--insert-blank 1] [--title T] [--author A] [--full]
ferricpdf-cli combine <a.pdf> <b.pdf> … --out combined.pdf
ferricpdf-cli extract <in.pdf> --pages 1,3,5 --out out.pdf
ferricpdf-cli split   <in.pdf> (--every N | --before 3,7) [--out-dir DIR]
ferricpdf-cli check  <files or dirs…> [--timeout 20] [--dpi 36] [--json out.json]
ferricpdf-cli audit  <file.pdf> [--password PW]            find faux redactions (fails when found)
ferricpdf-cli tools                                       automation tools and their JSON Schemas
ferricpdf-cli run    <tool> [key=value …] [--root DIR] [--out image.png]
ferricpdf-cli run    --script steps.json [--root DIR]      [{\"tool\": \"doc_open\", \"args\": {…}}, …]
",
    mcp_usage!(),
    "\
ferricpdf-cli ui     --control FILE <method> [key=value …] [--out shot.png]
                                                           drive a running app started with --control FILE
help and feedback: https://github.com/TPZZ759/ferric-pdf/issues"
);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `<command> --help` too; only right after the command, so a later `-h` (a value) still reaches it.
    let command = match args.get(1).map(String::as_str) {
        Some("--help" | "-h") => Some("--help"),
        _ => args.first().map(String::as_str),
    };
    let result = match command {
        Some("--help" | "-h" | "help") => stdout_line(format_args!("{USAGE}")),
        None => Err(format!("usage:\n{USAGE}").into()),
        Some("info") => info(&args[1..]),
        Some("render") => render(&args[1..]),
        Some("text") => text(&args[1..]),
        Some("search-folder") => search_folder_cmd(&args[1..]),
        Some("extract-tables") => extract_tables_cmd(&args[1..]),
        Some("handwriting-extract") => handwriting_extract_cmd(&args[1..]),
        Some("handwriting-edit") => handwriting_edit_cmd(&args[1..]),
        Some("polish") => polish_cmd(&args[1..]),
        Some("batch-scan") => batch_scan_cmd(&args[1..]),
        Some("edit") => edit(&args[1..]),
        Some("combine") => combine(&args[1..]),
        Some("extract") => extract(&args[1..]),
        Some("split") => split(&args[1..]),
        Some("check") => check(&args[1..]),
        Some("check-one") => check_one(&args[1..]),
        Some("audit") => audit(&args[1..]),
        Some("tools") => tools(),
        Some("run") => run(&args[1..]),
        Some("ui") => ui(&args[1..]),
        Some("install-mcp") => install_mcp_cmd(&args[1..]),
        #[cfg(feature = "mcp")]
        Some("mcp") => mcp(&args[1..]),
        #[cfg(not(feature = "mcp"))]
        Some("mcp") => Err("mcp: this build leaves out the MCP server (built without the `mcp` feature)".into()),
        Some("--version") => version(),
        Some(other) => Err(format!("unknown command '{other}'; see ferricpdf-cli --help").into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Stdout(e)) if e.kind() == std::io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(std::io::stderr().lock(), "ferricpdf-cli: {e}");
            ExitCode::FAILURE
        }
    }
}

// Keep stdout errors typed: a closed pipe is normal, but file and command errors still fail.
#[derive(Debug)]
enum CliError {
    Message(String),
    Stdout(std::io::Error),
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

impl From<&str> for CliError {
    fn from(message: &str) -> Self {
        Self::Message(message.to_string())
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Message(message) => f.write_str(message),
            Self::Stdout(error) => write!(f, "stdout: {error}"),
        }
    }
}

fn stdout_line(line: std::fmt::Arguments<'_>) -> Result<(), CliError> {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{line}").and_then(|()| stdout.flush()).map_err(CliError::Stdout)
}

fn version() -> Result<(), CliError> {
    stdout_line(format_args!("ferricpdf-cli {}", env!("CARGO_PKG_VERSION")))?;
    stdout_line(format_args!("Source:   {}", pdfcraft_engine::links::GITHUB))?;
    stdout_line(format_args!("Issues:   {}", pdfcraft_engine::links::ISSUES))?;
    stdout_line(format_args!("Upstream: {}  (PdfCraft engine)", pdfcraft_engine::links::UPSTREAM))?;
    Ok(())
}

/// Audit a document for faux redactions. Prints the findings as JSON; fails when any are
/// found so scripts and CI can gate on it, and when the audit itself cannot run.
fn audit(args: &[String]) -> Result<(), CliError> {
    let path = *positional(args).first().ok_or("audit: missing file")?;
    let bytes = read(path)?;
    let doc = pdfcraft_cos::Document::open_with_password(bytes, flag(args, "--password")).map_err(|e| format!("{path}: {e}"))?;
    let findings = pdfcraft_audit::audit_redactions(&doc).map_err(|e| format!("{path}: {e}"))?;
    let items: Vec<serde_json::Value> = findings
        .into_iter()
        .map(|f| {
            serde_json::json!({
                "page": f.page + 1,
                "kind": f.kind.id(),
                "rect": f.rect,
                "covered_text": f.covered_text,
            })
        })
        .collect();
    println!("{}", serde_json::json!({ "file": path, "findings": items, "count": items.len() }));
    if items.is_empty() { Ok(()) } else { Err(format!("audit: {} faux redaction(s) found", items.len()).into()) }
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

#[derive(Clone, Copy)]
struct OptionSpec {
    name: &'static str,
    takes_value: bool,
}

/// Refuse unknown options and malformed confinement flags before any file is read.
fn validate_options(command: &str, args: &[String], specs: &[OptionSpec]) -> Result<(), CliError> {
    if specs.iter().any(|spec| spec.name == "--root") {
        // `flag` searches every token, including another option's value. Match that lookup so
        // a malformed confinement flag cannot be hidden there and fall back to no root.
        let mut root_seen = false;
        for (i, _) in args.iter().enumerate().filter(|(_, arg)| arg.as_str() == "--root") {
            if root_seen {
                return Err(format!("{command}: --root may only be supplied once").into());
            }
            root_seen = true;
            if args.get(i + 1).is_none_or(|value| value.is_empty() || value.starts_with("--")) {
                return Err(format!("{command}: --root needs a directory value").into());
            }
        }
    }
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if let Some(name) = arg.strip_prefix("--") {
            let Some(spec) = specs.iter().find(|spec| spec.name == arg) else {
                return Err(format!("{command}: unknown option --{name}").into());
            };
            // Other missing or malformed values are left to the command, which reports them in its own
            // terms (`text` and `extract` explain what a page value must be).
            i += if spec.takes_value { 2 } else { 1 };
        } else {
            i += 1;
        }
    }
    Ok(())
}

const INFO_OPTIONS: &[OptionSpec] = &[OptionSpec { name: "--password", takes_value: true }];
const TEXT_OPTIONS: &[OptionSpec] = &[OptionSpec { name: "--page", takes_value: true }, OptionSpec { name: "--password", takes_value: true }];
const COMBINE_OPTIONS: &[OptionSpec] = &[OptionSpec { name: "--out", takes_value: true }];
const EXTRACT_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--out", takes_value: true },
    OptionSpec { name: "--pages", takes_value: true },
    OptionSpec { name: "--password", takes_value: true },
];
const SPLIT_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--every", takes_value: true },
    OptionSpec { name: "--before", takes_value: true },
    OptionSpec { name: "--out-dir", takes_value: true },
    OptionSpec { name: "--password", takes_value: true },
];
const RENDER_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--page", takes_value: true },
    OptionSpec { name: "--dpi", takes_value: true },
    OptionSpec { name: "--out", takes_value: true },
    OptionSpec { name: "--password", takes_value: true },
];
const CHECK_ONE_OPTIONS: &[OptionSpec] = &[OptionSpec { name: "--dpi", takes_value: true }, OptionSpec { name: "--edit", takes_value: false }];
const CHECK_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--timeout", takes_value: true },
    OptionSpec { name: "--dpi", takes_value: true },
    OptionSpec { name: "--json", takes_value: true },
];
const RUN_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--root", takes_value: true },
    OptionSpec { name: "--script", takes_value: true },
    OptionSpec { name: "--out", takes_value: true },
];
const UI_OPTIONS: &[OptionSpec] = &[OptionSpec { name: "--control", takes_value: true }, OptionSpec { name: "--out", takes_value: true }];
const SEARCH_FOLDER_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--json", takes_value: false },
    OptionSpec { name: "--case-sensitive", takes_value: false },
    OptionSpec { name: "--whole-word", takes_value: false },
    OptionSpec { name: "--max-matches", takes_value: true },
    OptionSpec { name: "--max-files", takes_value: true },
    OptionSpec { name: "--max-depth", takes_value: true },
    OptionSpec { name: "--glob", takes_value: true },
];
const EXTRACT_TABLES_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--pages", takes_value: true },
    OptionSpec { name: "--format", takes_value: true },
    OptionSpec { name: "--password", takes_value: true },
    OptionSpec { name: "--min-rows", takes_value: true },
    OptionSpec { name: "--min-cols", takes_value: true },
];
const BATCH_SCAN_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--ocr", takes_value: false },
    OptionSpec { name: "--lang", takes_value: true },
    OptionSpec { name: "--bw", takes_value: false },
    OptionSpec { name: "--deskew", takes_value: false },
    OptionSpec { name: "--json", takes_value: false },
];
const INSTALL_MCP_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--target", takes_value: true },
    OptionSpec { name: "--dry-run", takes_value: false },
    OptionSpec { name: "--config", takes_value: true },
    OptionSpec { name: "--root", takes_value: true },
    OptionSpec { name: "--full", takes_value: false },
];
const HANDWRITING_EXTRACT_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--pages", takes_value: true },
    OptionSpec { name: "--dpi", takes_value: true },
    OptionSpec { name: "--format", takes_value: true },
    OptionSpec { name: "--out-pdf", takes_value: true },
    OptionSpec { name: "--out-ink", takes_value: true },
    OptionSpec { name: "--out-vector", takes_value: true },
    OptionSpec { name: "--no-rules", takes_value: false },
    OptionSpec { name: "--no-trocr", takes_value: false },
    OptionSpec { name: "--password", takes_value: true },
];
const HANDWRITING_EDIT_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--page", takes_value: true },
    OptionSpec { name: "--rect", takes_value: true },
    OptionSpec { name: "--text", takes_value: true },
    OptionSpec { name: "--mode", takes_value: true },
    OptionSpec { name: "--style", takes_value: true },
    OptionSpec { name: "--out", takes_value: true },
    OptionSpec { name: "--password", takes_value: true },
];
const POLISH_OPTIONS: &[OptionSpec] = &[
    OptionSpec { name: "--out", takes_value: true },
    OptionSpec { name: "--maximum", takes_value: false },
    OptionSpec { name: "--keep-searchable-text", takes_value: false },
    OptionSpec { name: "--strip-bookmarks", takes_value: false },
    OptionSpec { name: "--keep-annotations", takes_value: false },
    OptionSpec { name: "--flatten-dpi", takes_value: true },
    OptionSpec { name: "--json", takes_value: false },
    OptionSpec { name: "--password", takes_value: true },
];

#[cfg(feature = "mcp")]
const MCP_OPTIONS: &[OptionSpec] = &[OptionSpec { name: "--root", takes_value: true }, OptionSpec { name: "--compact", takes_value: false }];

fn positional_with_specs<'a>(args: &'a [String], specs: &[OptionSpec]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if a.starts_with("--") {
            let takes_value = specs.iter().find(|s| s.name == a).is_some_and(|s| s.takes_value);
            i += if takes_value { 2 } else { 1 };
            continue;
        }
        out.push(a.as_str());
        i += 1;
    }
    out
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn positional(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if a.starts_with("--") {
            skip = true;
            continue;
        }
        out.push(a.as_str());
    }
    out
}

fn read(path: &str) -> Result<Arc<Vec<u8>>, String> {
    std::fs::read(path).map(Arc::new).map_err(|e| format!("{path}: {e}"))
}

fn info(args: &[String]) -> Result<(), CliError> {
    validate_options("info", args, INFO_OPTIONS)?;
    let path = *positional(args).first().ok_or("info: missing file")?;
    let bytes = read(path)?;
    let password = flag(args, "--password");
    let info = inspect(bytes.clone(), password).map_err(|e| e.to_string())?;
    // Dynamic XFA forms: say what laying the template out gives (what the app shows).
    let xfa_layout = (info.xfa == Some(pdfcraft_render::Xfa::Dynamic))
        .then(|| {
            let mut s = pdfcraft_engine::Session::new();
            let id = s.open("info.pdf", None, bytes.clone(), password).ok()?;
            let d = s.get(id)?;
            d.xfa.as_ref().map(|x| serde_json::json!({ "pages": x.pages, "fields": x.fields, "warnings": x.warnings }))
        })
        .flatten();
    let json = serde_json::json!({
        "file": path,
        "pdf_version": info.pdf_version,
        "file_size": info.file_size,
        "pages": info.pages.len(),
        "first_page_pt": info.pages.first().map(|p| [p.width, p.height]),
        "title": info.title, "author": info.author, "producer": info.producer, "creator": info.creator,
        "encrypted": info.encrypted, "tagged": info.tagged, "javascript": info.has_javascript,
        "xfa": info.xfa.map(|x| match x { pdfcraft_render::Xfa::Static => "static", pdfcraft_render::Xfa::Dynamic => "dynamic" }),
        "xfa_layout": xfa_layout,
        "bookmarks": info.outline.len(), "annotations": info.annotations.len(), "fields": info.fields.len(),
        "links": info.links.len(), "layers": info.layers.len(), "attachments": info.attachments.len(),
        "page_labels": info.pages.iter().take(8).map(|p| p.label.clone()).collect::<Vec<_>>(),
        "warnings": info.warnings,
    });
    stdout_line(format_args!("{}", serde_json::to_string_pretty(&json).unwrap_or_default()))?;
    Ok(())
}

fn text(args: &[String]) -> Result<(), CliError> {
    validate_options("text", args, TEXT_OPTIONS)?;
    let path = *positional(args).first().ok_or("text: missing file")?;
    let mut selected_page = None;
    // Validate every supplied value before reading, retaining the first valid selection.
    let mut options = args.iter();
    while let Some(option) = options.next() {
        if option == "--page" {
            let page = options
                .next()
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|page| *page > 0)
                .ok_or("bad --page: expected a positive page number")?;
            selected_page.get_or_insert(page - 1);
        } else if option.starts_with("--") {
            // Match positional(): an option's operand is not itself another option.
            options.next();
        }
    }
    let password = flag(args, "--password");
    let bytes = read(path)?;
    let mut r = PageRenderer::new(bytes.clone(), RenderConfig { password: password.map(Arc::from), ..Default::default() });
    // A document the renderer could not open (wrong or missing password, unparseable file) has
    // no pages, and "extract every page" of nothing would print nothing and exit 0 (#132). Ask
    // `inspect` why instead, so a protected file fails the same way `info` does.
    if r.page_count() == 0 {
        let info = inspect(bytes, password).map_err(|e| format!("text: {e}"))?;
        if !info.pages.is_empty() {
            return Err("text: the document could not be parsed".into());
        }
    }
    let pages: Vec<usize> = match selected_page {
        Some(page) => vec![page],
        None => (0..r.page_count()).collect(),
    };
    let mut failed: Vec<usize> = Vec::new();
    for (n, p) in pages.iter().enumerate() {
        let out = r.render(RenderRequest { page: *p, kind: RequestKind::Text, tile: None, scale: 1.0, tag: 0, preview: false });
        if let Some(e) = out.error {
            let _ = writeln!(std::io::stderr().lock(), "page {}: {e}", p + 1);
            failed.push(p + 1);
            continue;
        }
        if n > 0 {
            stdout_line(format_args!("\u{c}"))?;
        }
        stdout_line(format_args!("{}", out.text.map(|t| t.plain_text()).unwrap_or_default()))?;
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("text: page(s) {} could not be read", failed.iter().map(usize::to_string).collect::<Vec<_>>().join(", ")).into())
    }
}

/// 1-based page list ("1,3,5") → 0-based indices.
fn page_list(s: &str) -> Result<Vec<usize>, String> {
    s.split(',').map(|p| p.trim().parse::<usize>().ok().filter(|n| *n > 0).map(|n| n - 1).ok_or(format!("bad page number {p:?}"))).collect()
}

/// The options `edit` understands, for its "unknown option" message.
const EDIT_OPTIONS: &str = "--out, --password, --full, --rotate, --delete, --move, --insert-blank, --title, --author";

/// Apply page and metadata edits through the engine and save (incrementally unless `--full`).
///
/// Every argument is parsed before the file is opened: an option this command does not know
/// (a typo like `--rotat`) is an error, not something to skip — skipping it would write an
/// unchanged copy and exit 0, which looks like a successful edit (#133).
fn edit(args: &[String]) -> Result<(), CliError> {
    use pdfcraft_engine::{Edit, Session};
    let mut path: Option<&str> = None;
    let mut out: Option<&str> = None;
    let mut password: Option<&str> = None;
    let mut full = false;
    let mut edits = Vec::new();
    let mut i = 0;
    while let Some(arg) = args.get(i).map(String::as_str) {
        // Options that take no value, and the input file.
        match arg {
            "--full" => {
                full = true;
                i += 1;
                continue;
            }
            a if a.starts_with("--") => {}
            a => {
                if path.is_some() {
                    return Err(format!("edit: unexpected argument {a:?} (one input file, then options)").into());
                }
                path = Some(a);
                i += 1;
                continue;
            }
        }
        let value = args.get(i + 1).map(String::as_str).ok_or_else(|| format!("edit: {arg} needs a value"))?;
        match arg {
            "--out" => out = Some(value),
            "--password" => password = Some(value),
            "--rotate" => {
                let (pages, deg) = value.split_once(':').ok_or("--rotate PAGES:DEGREES")?;
                edits.push(Edit::RotatePages { pages: page_list(pages)?, degrees: deg.parse().map_err(|_| "bad degrees")? });
            }
            "--delete" => edits.push(Edit::DeletePages { pages: page_list(value)? }),
            "--move" => {
                let (pages, to) = value.split_once(':').ok_or("--move PAGES:TO")?;
                let to: usize = to.parse().map_err(|_| "bad target")?;
                edits.push(Edit::MovePages { pages: page_list(pages)?, to: to.checked_sub(1).ok_or("--move target must be at least 1")? });
            }
            "--insert-blank" => {
                let at: usize = value.parse().map_err(|_| "bad position")?;
                edits.push(Edit::InsertBlankPage { at: at.checked_sub(1).ok_or("--insert-blank must be at least 1")?, width: 612.0, height: 792.0 });
            }
            "--title" => edits.push(Edit::SetInfo { key: "Title".into(), value: value.into() }),
            "--author" => edits.push(Edit::SetInfo { key: "Author".into(), value: value.into() }),
            other => return Err(format!("edit: unknown option {other:?} (expected one of: {EDIT_OPTIONS})").into()),
        }
        i += 2;
    }
    let path = path.ok_or("edit: missing file")?;
    let out = out.ok_or("edit: missing --out")?;
    let mut session = Session::new();
    let id = session.open(path, Some(path.to_string()), read(path)?, password).map_err(|e| e.to_string())?;
    for e in edits {
        session.apply(id, e).map_err(|e| e.to_string())?;
    }
    let bytes = if full { session.save_full_bytes(id) } else { session.save_bytes(id) }.map_err(|e| e.to_string())?;
    std::fs::write(out, bytes.as_slice()).map_err(|e| format!("{out}: {e}").into())
}

fn file_stem(path: &str) -> String {
    Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string())
}

fn combine(args: &[String]) -> Result<(), CliError> {
    validate_options("combine", args, COMBINE_OPTIONS)?;
    let out = flag(args, "--out").ok_or("combine: missing --out")?;
    let inputs = positional(args);
    if inputs.len() < 2 {
        return Err("combine: give at least two input files".into());
    }
    let sources = inputs.iter().map(|p| Ok((file_stem(p), read(p)?))).collect::<Result<Vec<_>, String>>()?;
    let bytes = pdfcraft_engine::Session::new().combine(&sources).map_err(|e| e.to_string())?;
    std::fs::write(out, bytes.as_slice()).map_err(|e| format!("{out}: {e}").into())
}

fn extract(args: &[String]) -> Result<(), CliError> {
    validate_options("extract", args, EXTRACT_OPTIONS)?;
    let path = *positional(args).first().ok_or("extract: missing file")?;
    let out = flag(args, "--out").ok_or("extract: missing --out")?;
    let pages = page_list(flag(args, "--pages").ok_or("extract: missing --pages")?)?;
    let mut session = pdfcraft_engine::Session::new();
    let id = session.open(path, None, read(path)?, flag(args, "--password")).map_err(|e| e.to_string())?;
    let bytes = session.extract(id, &pages).map_err(|e| e.to_string())?;
    std::fs::write(out, bytes.as_slice()).map_err(|e| format!("{out}: {e}").into())
}

fn split(args: &[String]) -> Result<(), CliError> {
    validate_options("split", args, SPLIT_OPTIONS)?;
    use pdfcraft_engine::SplitBy;
    let path = *positional(args).first().ok_or("split: missing file")?;
    let by = match (flag(args, "--every"), flag(args, "--before")) {
        (Some(n), None) => SplitBy::PageCount(n.parse().map_err(|_| "bad --every")?),
        (None, Some(list)) => SplitBy::Before(page_list(list)?),
        _ => return Err("split: give either --every N or --before PAGES".into()),
    };
    let dir = PathBuf::from(flag(args, "--out-dir").unwrap_or("."));
    let mut session = pdfcraft_engine::Session::new();
    let id = session.open(path, None, read(path)?, flag(args, "--password")).map_err(|e| e.to_string())?;
    let stem = file_stem(path);
    let parts = session.split(id, &by).map_err(|e| e.to_string())?;
    // An output folder that does not exist yet is created (#249); one that can't be is reported
    // as the folder's problem, not as the first part's.
    std::fs::create_dir_all(&dir).map_err(|e| format!("split: --out-dir {}: {e}", dir.display()))?;
    for (a, b, bytes) in parts {
        let name = dir.join(if a == b { format!("{stem}-p{a}.pdf") } else { format!("{stem}-p{a}-{b}.pdf") });
        std::fs::write(&name, bytes.as_slice()).map_err(|e| format!("{}: {e}", name.display()))?;
        stdout_line(format_args!("{}", name.display()))?;
    }
    Ok(())
}

fn render(args: &[String]) -> Result<(), CliError> {
    validate_options("render", args, RENDER_OPTIONS)?;
    let path = *positional(args).first().ok_or("render: missing file")?;
    let page: usize = flag(args, "--page").unwrap_or("1").parse().map_err(|_| "bad --page")?;
    let page_index = page.checked_sub(1).ok_or("--page must be at least 1")?;
    let dpi: f32 = flag(args, "--dpi").unwrap_or("96").parse().map_err(|_| "bad --dpi")?;
    let out = flag(args, "--out").ok_or("render: missing --out (.png, .jpg, .tif or .pam)")?;
    // The file is what its name says (#248): a `.png` used to get a netpbm PAM stream.
    let format = match Path::new(out).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("png") => Some(ImageFormat::Png),
        Some("jpg" | "jpeg") => Some(ImageFormat::Jpeg { quality: 90 }),
        Some("tif" | "tiff") => Some(ImageFormat::Tiff),
        Some("pam") => None,
        _ => return Err(format!("render: --out {out}: use a .png, .jpg, .tif or .pam name").into()),
    };
    let password = flag(args, "--password");
    // Drawn as the app and `page_render` draw it: comments without an appearance get the one
    // PdfCraft draws for display.
    let mut r = PageRenderer::new(
        pdfcraft_engine::display_file(read(path)?, password),
        RenderConfig { password: password.map(Arc::from), reject_oversize: true, ..Default::default() },
    );
    let p = r.render(RenderRequest { page: page_index, kind: RequestKind::Pixels, tile: None, scale: dpi / 72.0, tag: 0, preview: false });
    if let Some(e) = p.error {
        return Err(e.into());
    }
    let bytes = match format {
        Some(f) => pdfcraft_engine::export::encode_image(p.width, p.height, &p.rgba, f)?,
        None => {
            // PAM (netpbm RGB_ALPHA): the raw premultiplied pixels, for tools that read it.
            let mut pam = format!("P7\nWIDTH {}\nHEIGHT {}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n", p.width, p.height).into_bytes();
            pam.extend_from_slice(&p.rgba);
            pam
        }
    };
    std::fs::write(out, bytes).map_err(|e| format!("{out}: {e}"))?;
    let _ = writeln!(std::io::stderr().lock(), "rendered page {page} at {dpi} dpi: {}×{} px in {} ms", p.width, p.height, p.millis);
    for warning in &p.warnings {
        match warning {
            pdfcraft_render::RenderWarning::ContentTruncated => {
                let _ = writeln!(std::io::stderr().lock(), "warning: page {page}: content past the page's safety budget was skipped");
            }
        }
    }
    Ok(())
}

/// Child-process body for `check`: prints one JSON line.
fn check_one(args: &[String]) -> Result<(), CliError> {
    validate_options("check-one", args, CHECK_ONE_OPTIONS)?;
    let path = *positional(args).first().ok_or("check-one: missing file")?;
    let dpi: f32 = flag(args, "--dpi").unwrap_or("36").parse().map_err(|_| "bad --dpi")?;
    let start = Instant::now();
    let bytes = read(path)?;
    let (status, pages, failed, detail, warnings) = match inspect(bytes.clone(), None) {
        Err(e) => (format!("open-error:{}", short(&e.to_string())), 0, 0, e.to_string(), 0),
        Ok(info) => {
            let mut r = PageRenderer::new(bytes, RenderConfig::default());
            let mut failed = Vec::new();
            for i in 0..info.pages.len().min(500) {
                let p = r.render(RenderRequest { page: i, kind: RequestKind::Pixels, tile: None, scale: dpi / 72.0, tag: 0, preview: false });
                if let Some(e) = r.render(RenderRequest { page: i, kind: RequestKind::Text, tile: None, scale: 1.0, tag: 0, preview: false }).error {
                    failed.push(format!("p{} text: {e}", i + 1));
                }
                if let Some(e) = p.error {
                    failed.push(format!("p{}: {e}", i + 1));
                }
            }
            let status = if failed.is_empty() { "ok".to_string() } else { "page-errors".to_string() };
            (status, info.pages.len(), failed.len(), failed.join(" | "), info.warnings.len())
        }
    };
    // `--edit` (fuzzing): also run our own object layer end to end, with no panic safety net,
    // so a panic in cos shows up as a crash of this process.
    if args.iter().any(|a| a == "--edit") {
        edit_round_trip(&std::fs::read(path).map_err(|e| e.to_string())?);
    }
    let line = serde_json::json!({ "file": path, "status": status, "pages": pages, "failed_pages": failed, "warnings": warnings,
        "ms": start.elapsed().as_millis() as u64, "detail": detail.chars().take(400).collect::<String>() });
    stdout_line(format_args!("{line}"))?;
    Ok(())
}

/// Open with cos, touch every object, edit the catalog, save incrementally and in full (both
/// output styles), and reopen each result. Errors are fine; panics, hangs and aborts are bugs.
fn edit_round_trip(bytes: &[u8]) {
    use pdfcraft_cos::{Document, Object, SaveOptions, write_full, write_incremental};
    let Ok(mut doc) = Document::open(Arc::new(bytes.to_vec())) else { return };
    for num in doc.object_numbers().into_iter().take(20_000) {
        if let Ok(o) = doc.try_get(num)
            && let Object::Stream(s) = &*o
        {
            let _ = s.decoded();
        }
    }
    if let Some(root) = doc.root() {
        let _ = doc.update_dict(root, |d| d.set(b"PdfCraftFuzz".to_vec(), Object::Bool(true)));
    }
    let classic = SaveOptions { object_streams: false, ..SaveOptions::default() };
    for out in [write_incremental(&doc, &SaveOptions::default()), write_full(&doc, &SaveOptions::default()), write_full(&doc, &classic)]
        .into_iter()
        .flatten()
    {
        if let Ok(again) = Document::open(Arc::new(out)) {
            let _ = again.root().map(|r| again.get(r));
        }
    }
}

fn short(s: &str) -> String {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).take(4).collect::<Vec<_>>().join("-").to_lowercase()
}

fn collect(paths: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    while let Some(p) = stack.pop() {
        if p.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        } else if p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
            out.push(p);
        }
    }
    out.sort();
    out
}

fn check(args: &[String]) -> Result<(), CliError> {
    validate_options("check", args, CHECK_OPTIONS)?;
    let files = collect(&positional(args));
    if files.is_empty() {
        return Err("check: no PDF files found".into());
    }
    let timeout = Duration::from_secs(flag(args, "--timeout").unwrap_or("20").parse().map_err(|_| "bad --timeout")?);
    let dpi = flag(args, "--dpi").unwrap_or("36").to_string();
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut results = Vec::new();
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for (n, f) in files.iter().enumerate() {
        let r = run_child(&exe, f, &dpi, timeout);
        let status = r["status"].as_str().unwrap_or("?").to_string();
        *counts.entry(status.split(':').next().unwrap_or("?").to_string()).or_default() += 1;
        if status != "ok" {
            eprintln!(
                "[{}/{}] {status:<28} {}  {}",
                n + 1,
                files.len(),
                f.display(),
                r["detail"].as_str().unwrap_or("").chars().take(160).collect::<String>()
            );
        }
        results.push(r);
    }
    eprintln!("\nchecked {} files: {:?}", files.len(), counts);
    if let Some(out) = flag(args, "--json") {
        std::fs::write(out, serde_json::to_string_pretty(&results).unwrap_or_default()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn run_child(exe: &Path, file: &Path, dpi: &str, timeout: Duration) -> serde_json::Value {
    let file_s = file.to_string_lossy().to_string();
    let child = Command::new(exe).args(["check-one", &file_s, "--dpi", dpi]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return serde_json::json!({ "file": file_s, "status": "harness-error", "detail": e.to_string() }),
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                if let Some(mut so) = child.stdout.take() {
                    use std::io::Read;
                    let _ = so.read_to_string(&mut out);
                }
                return match serde_json::from_str::<serde_json::Value>(out.trim()) {
                    Ok(v) => v,
                    Err(_) => serde_json::json!({ "file": file_s, "status": "crash", "detail": format!("child exited with {status}") }),
                };
            }
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return serde_json::json!({ "file": file_s, "status": "timeout", "detail": format!("exceeded {}s", timeout.as_secs()) });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return serde_json::json!({ "file": file_s, "status": "harness-error", "detail": e.to_string() }),
        }
    }
}

// ---- automation --------------------------------------------------------------------------------

fn automation(args: &[String]) -> Result<pdfcraft_automation::Automation, String> {
    let a = pdfcraft_automation::Automation::new();
    match flag(args, "--root") {
        Some(root) => a.with_root(root).map_err(|e| format!("--root {root}: {e}")),
        None => Ok(a),
    }
}

fn tools() -> Result<(), CliError> {
    let list: Vec<serde_json::Value> = pdfcraft_automation::tools()
        .iter()
        .map(|t| serde_json::json!({ "name": t.name, "description": t.description, "read_only": t.read_only, "command": t.command, "input_schema": t.input_schema }))
        .collect();
    stdout_line(format_args!("{}", serde_json::to_string_pretty(&list).unwrap_or_default()))?;
    Ok(())
}

/// Print a tool's result: JSON as JSON; images go to `--out` (or are summarised). The image is
/// written like a tool's own output, so `--root` confines it too.
fn print_output(auto: &pdfcraft_automation::Automation, content: Vec<pdfcraft_automation::Content>, out: Option<&str>) -> Result<(), CliError> {
    for c in content {
        match c {
            pdfcraft_automation::Content::Json(v) => stdout_line(format_args!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()))?,
            pdfcraft_automation::Content::Png { data, width, height } => match out {
                Some(path) => {
                    let written = auto.write_output(path, &data).map_err(|e| e.to_string())?;
                    stdout_line(format_args!("{}", serde_json::json!({ "image": written.to_string_lossy(), "width": width, "height": height })))?;
                }
                None => stdout_line(format_args!(
                    "{}",
                    serde_json::json!({ "image": "png", "width": width, "height": height, "bytes": data.len(), "hint": "pass --out file.png to save it" })
                ))?,
            },
        }
    }
    Ok(())
}

fn run(args: &[String]) -> Result<(), CliError> {
    validate_options("run", args, RUN_OPTIONS)?;
    let mut auto = automation(args)?;
    if let Some(script) = flag(args, "--script") {
        let text = std::fs::read_to_string(script).map_err(|e| format!("{script}: {e}"))?;
        let steps: Vec<serde_json::Value> = serde_json::from_str(&text).map_err(|e| format!("{script}: {e}"))?;
        for (i, step) in steps.iter().enumerate() {
            let tool = step["tool"].as_str().ok_or(format!("step {}: missing \"tool\"", i + 1))?;
            let content = auto.call(tool, &step["args"]).map_err(|e| format!("step {} ({tool}): {e}", i + 1))?;
            print_output(&auto, content, step["out"].as_str()).map_err(|e| match e {
                CliError::Message(message) => CliError::Message(format!("step {} ({tool}): {message}", i + 1)),
                stdout => stdout,
            })?;
        }
        return Ok(());
    }
    let tool = *positional(args).first().ok_or("run: missing tool name (see `ferricpdf-cli tools`)")?;
    let mut obj = serde_json::Map::new();
    for kv in positional(args).iter().skip(1) {
        let (k, v) = kv.split_once('=').ok_or(format!("run: expected key=value, got {kv:?}"))?;
        let value = serde_json::from_str(v).unwrap_or_else(|_| serde_json::Value::String(v.to_string()));
        obj.insert(k.to_string(), value);
    }
    let content = auto.call(tool, &serde_json::Value::Object(obj)).map_err(|e| e.to_string())?;
    print_output(&auto, content, flag(args, "--out"))
}

#[cfg(feature = "mcp")]
fn mcp(args: &[String]) -> Result<(), CliError> {
    validate_options("mcp", args, MCP_OPTIONS)?;
    let compact = args.iter().any(|a| a == "--compact");
    let mut server = pdfcraft_automation::mcp::McpServer::new(automation(args)?).with_compact(compact);
    let _ = writeln!(
        std::io::stderr().lock(),
        "ferricpdf-cli: MCP server on stdio (protocol {}{}); close stdin to stop",
        pdfcraft_automation::mcp::PROTOCOL_VERSIONS[0],
        if compact { ", compact tool list" } else { "" }
    );
    server.serve(std::io::stdin().lock(), std::io::stdout().lock()).map_err(|e| CliError::Message(e.to_string()))
}

// ---- UI control channel client -----------------------------------------------------------------

/// One request to a running app's control channel (`pdfcraft --control FILE`).
fn ui(args: &[String]) -> Result<(), CliError> {
    validate_options("ui", args, UI_OPTIONS)?;
    use std::io::{BufRead, BufReader, Write as _};
    let file = flag(args, "--control").ok_or("ui: missing --control FILE (start the app with `ferricpdf --control FILE`)")?;
    let info = read_control_file(file)?;
    let port = info["port"].as_u64().ok_or(format!("{file}: no port"))?;
    // Refused rather than truncated, which would quietly reach some other port.
    let port = u16::try_from(port).map_err(|_| format!("{file}: {port} is not a port number"))?;
    let token = info["token"].as_str().ok_or(format!("{file}: no token"))?;
    let pos = positional(args);
    let method = *pos.first().ok_or("ui: missing method (state, inspect, click, drag, type, key, command, commands, set, open, screenshot)")?;
    let method = if method.starts_with("ui.") { method.to_string() } else { format!("ui.{method}") };
    let mut params = serde_json::Map::new();
    for kv in pos.iter().skip(1) {
        let (k, v) = kv.split_once('=').ok_or(format!("ui: expected key=value, got {kv:?}"))?;
        params.insert(k.to_string(), serde_json::from_str(v).unwrap_or_else(|_| serde_json::Value::String(v.to_string())));
    }
    let stream =
        std::net::TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("can't reach the app on port {port}: {e} (is it still running?)"))?;
    stream.set_read_timeout(Some(Duration::from_secs(40))).map_err(|e| e.to_string())?;
    let mut write = stream.try_clone().map_err(|e| e.to_string())?;
    let mut lines = BufReader::new(stream).lines();
    let mut rpc = |id: u64, method: &str, params: serde_json::Value| -> Result<serde_json::Value, String> {
        writeln!(write, "{}", serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).map_err(|e| e.to_string())?;
        let line = lines.next().ok_or("the app closed the connection")?.map_err(|e| e.to_string())?;
        let reply: serde_json::Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        match reply.get("error") {
            Some(e) => Err(e["message"].as_str().unwrap_or("error").to_string()),
            None => Ok(reply["result"].clone()),
        }
    };
    rpc(1, "auth", serde_json::json!({ "token": token }))?;
    let mut result = rpc(2, &method, serde_json::Value::Object(params))?;
    if let (Some(out), Some(data)) = (flag(args, "--out"), result.get("png_base64").and_then(|d| d.as_str())) {
        use base64::Engine as _;
        let png = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| e.to_string())?;
        std::fs::write(out, png).map_err(|e| format!("{out}: {e}"))?;
        result["png_base64"] = serde_json::json!(format!("written to {out}"));
    }
    stdout_line(format_args!("{}", serde_json::to_string_pretty(&result).unwrap_or_default()))?;
    Ok(())
}

/// Most a control file may hold. The app writes under 100 bytes.
const CONTROL_FILE_MAX: u64 = 64 * 1024;

const CONTROL_FILE_ADVICE: &str =
    "Start the app with a control file in a folder only you can write, such as `pdfcraft --control ~/.pdfcraft-control.json`";

/// Read the file written by `pdfcraft --control FILE`.
///
/// It names the port that receives the token and every command, typed text included, so it must
/// be the user's own. In a shared folder such as `/tmp`, another local user can create the file
/// first; the app then can't write it, and the CLI would talk to the other user's listener.
/// Refused: a symbolic link, anything but a regular file, and on Unix a file owned by someone
/// else or open to other users (the app writes it with mode 600).
fn read_control_file(file: &str) -> Result<serde_json::Value, String> {
    use std::io::Read as _;
    let at_path = std::fs::symlink_metadata(file).map_err(|e| format!("{file}: {e}"))?;
    if at_path.file_type().is_symlink() {
        return Err(format!("{file}: is a symbolic link, which could point at another user's file. {CONTROL_FILE_ADVICE}"));
    }
    if !at_path.is_file() {
        return Err(format!("{file}: not a regular file. {CONTROL_FILE_ADVICE}"));
    }
    let f = std::fs::File::open(file).map_err(|e| format!("{file}: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Checked on the open file, so nothing swapped in after `symlink_metadata` gets through.
        let opened = f.metadata().map_err(|e| format!("{file}: {e}"))?;
        if (opened.dev(), opened.ino()) != (at_path.dev(), at_path.ino()) {
            return Err(format!("{file}: was replaced while being opened. {CONTROL_FILE_ADVICE}"));
        }
        if let Some(problem) = control_file_problem(opened.uid(), opened.mode(), current_uid()) {
            return Err(format!("{file}: {problem}. {CONTROL_FILE_ADVICE}"));
        }
    }
    let mut text = String::new();
    f.take(CONTROL_FILE_MAX.saturating_add(1)).read_to_string(&mut text).map_err(|e| format!("{file}: {e}"))?;
    if u64::try_from(text.len()).unwrap_or(u64::MAX) > CONTROL_FILE_MAX {
        return Err(format!("{file}: too large for a control file (over {} KiB)", CONTROL_FILE_MAX / 1024));
    }
    serde_json::from_str(&text).map_err(|e| format!("{file}: {e}"))
}

/// Why user `me` can't trust a control file with this owner and mode, if they can't.
#[cfg(any(test, unix))]
fn control_file_problem(owner: u32, mode: u32, me: u32) -> Option<String> {
    if owner != me {
        return Some(format!("owned by another user (uid {owner}; you are uid {me}), who may be the one listening for your commands"));
    }
    let permissions = mode & 0o7777;
    (permissions & 0o077 != 0).then(|| format!("other users have access to it (mode {permissions:o}; the app writes it with mode 600)"))
}

/// The effective user id: the owner of the files this process creates, and so of a control file
/// the app wrote for this user. std has no `geteuid` and this crate forbids `unsafe`; rustix's is
/// safe and can't fail.
#[cfg(unix)]
fn current_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

// ---- AI Interop & Batch CLI subcommands --------------------------------------------------------

/// Parse a 1-based page specification like `"1-3"`, `"1,3,5-7"`, or `"2"` into 0-based indices.
fn parse_page_spec(spec: &str) -> Result<Vec<usize>, String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("bad --pages {spec:?}: empty item"));
        }
        if let Some((a_str, b_str)) = part.split_once('-') {
            let a: usize = a_str.trim().parse().ok().filter(|&n| n >= 1).ok_or_else(|| format!("bad page number {a_str:?}"))?;
            let b: usize = b_str.trim().parse().ok().filter(|&n| n >= 1).ok_or_else(|| format!("bad page number {b_str:?}"))?;
            if b < a {
                return Err(format!("bad page range {part:?}: end precedes start"));
            }
            if b.saturating_sub(a) > 100_000 {
                return Err(format!("page range {part:?} is too large"));
            }
            for p in a..=b {
                if seen.insert(p - 1) {
                    out.push(p - 1);
                }
            }
        } else {
            let p: usize = part.parse().ok().filter(|&n| n >= 1).ok_or_else(|| format!("bad page number {part:?}"))?;
            if seen.insert(p - 1) {
                out.push(p - 1);
            }
        }
    }
    if out.is_empty() {
        return Err(format!("bad --pages {spec:?}: no pages specified"));
    }
    Ok(out)
}

/// `pdfcraft-cli search-folder <dir> <query> [--json] [--case-sensitive] [--whole-word] [--max-matches N] [--max-files N] [--max-depth N] [--glob PATTERN]`
fn search_folder_cmd(args: &[String]) -> Result<(), CliError> {
    validate_options("search-folder", args, SEARCH_FOLDER_OPTIONS)?;
    let pos = positional_with_specs(args, SEARCH_FOLDER_OPTIONS);
    let dir = *pos.first().ok_or("search-folder: missing <dir>")?;
    let query = *pos.get(1).ok_or("search-folder: missing <query>")?;
    if pos.len() > 2 {
        return Err(format!("search-folder: unexpected argument {:?}", pos[2]).into());
    }
    let mut opts = pdfcraft_automation::folder_search::FolderSearchOptions::new(query);
    opts.case_sensitive = has_flag(args, "--case-sensitive");
    opts.whole_word = has_flag(args, "--whole-word");
    if let Some(v) = flag(args, "--max-matches") {
        let n: usize = v.parse().map_err(|_| format!("bad --max-matches {v:?}"))?;
        if n == 0 || n > pdfcraft_automation::folder_search::MAX_ALLOWED_MATCHES {
            return Err(format!("--max-matches must be between 1 and {}", pdfcraft_automation::folder_search::MAX_ALLOWED_MATCHES).into());
        }
        opts.max_matches = n;
    }
    if let Some(v) = flag(args, "--max-files") {
        let n: usize = v.parse().map_err(|_| format!("bad --max-files {v:?}"))?;
        if n == 0 || n > pdfcraft_automation::folder_search::MAX_ALLOWED_FILES {
            return Err(format!("--max-files must be between 1 and {}", pdfcraft_automation::folder_search::MAX_ALLOWED_FILES).into());
        }
        opts.max_files = n;
    }
    if let Some(v) = flag(args, "--max-depth") {
        let n: usize = v.parse().map_err(|_| format!("bad --max-depth {v:?}"))?;
        if n > pdfcraft_automation::folder_search::MAX_ALLOWED_DEPTH {
            return Err(format!("--max-depth must be at most {}", pdfcraft_automation::folder_search::MAX_ALLOWED_DEPTH).into());
        }
        opts.max_depth = n;
    }
    if let Some(g) = flag(args, "--glob") {
        opts.glob = Some(g.to_owned());
    }
    let res = pdfcraft_automation::folder_search::search_folder(Path::new(dir), &opts).map_err(CliError::Message)?;
    if has_flag(args, "--json") {
        stdout_line(format_args!("{}", serde_json::to_string_pretty(&res.to_json()).unwrap_or_default()))?;
    } else {
        for m in &res.matches {
            stdout_line(format_args!(
                "{}:{} ({} match{}): {}",
                m.path,
                m.page,
                m.match_count,
                if m.match_count == 1 { "" } else { "es" },
                m.snippet
            ))?;
        }
        let _ = writeln!(
            std::io::stderr().lock(),
            "searched {}/{} PDF(s): {} total match(es) across {} page(s){}",
            res.files_searched,
            res.files_discovered,
            res.total_matches,
            res.matches.len(),
            if res.truncated { " (truncated)" } else { "" }
        );
    }
    Ok(())
}

/// `pdfcraft-cli extract-tables <file.pdf> [--pages 1-3] [--format json|csv|markdown] [--password PW]`
fn extract_tables_cmd(args: &[String]) -> Result<(), CliError> {
    validate_options("extract-tables", args, EXTRACT_TABLES_OPTIONS)?;
    let pos = positional_with_specs(args, EXTRACT_TABLES_OPTIONS);
    let path = *pos.first().ok_or("extract-tables: missing <file.pdf>")?;
    if pos.len() > 1 {
        return Err(format!("extract-tables: unexpected argument {:?}", pos[1]).into());
    }
    let pages = match flag(args, "--pages") {
        Some(spec) => Some(parse_page_spec(spec)?),
        None => None,
    };
    let format = match flag(args, "--format") {
        None => pdfcraft_automation::table_extract::TableFormat::Json,
        Some(f) => pdfcraft_automation::table_extract::TableFormat::parse(f)
            .ok_or_else(|| format!("extract-tables: unknown --format {f:?} (json, csv, markdown)"))?,
    };
    let mut opts = pdfcraft_automation::table_extract::TableExtractOptions::default();
    if let Some(v) = flag(args, "--min-rows") {
        opts.min_rows = v.parse::<usize>().ok().filter(|&n| (1..=100).contains(&n)).ok_or("bad --min-rows (1..=100)")?;
    }
    if let Some(v) = flag(args, "--min-cols") {
        opts.min_cols = v.parse::<usize>().ok().filter(|&n| (2..=50).contains(&n)).ok_or("bad --min-cols (2..=50)")?;
    }
    let bytes = read(path)?;
    let password = flag(args, "--password");
    let res = pdfcraft_automation::table_extract::extract_tables_from_bytes(bytes, password, pages.as_deref(), &opts).map_err(CliError::Message)?;
    match format {
        pdfcraft_automation::table_extract::TableFormat::Json => {
            stdout_line(format_args!("{}", serde_json::to_string_pretty(&res.to_json()).unwrap_or_default()))?;
        }
        pdfcraft_automation::table_extract::TableFormat::Csv => {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(res.to_csv().as_bytes()).and_then(|()| stdout.flush()).map_err(CliError::Stdout)?;
        }
        pdfcraft_automation::table_extract::TableFormat::Markdown => {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(res.to_markdown().as_bytes()).and_then(|()| stdout.flush()).map_err(CliError::Stdout)?;
        }
    }
    Ok(())
}

/// Collect PDFs and convertible images recursively under `root`, skipping symbolic links.
fn collect_scan_inputs(root: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        let mut subdirs = Vec::new();
        for p in children {
            let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                subdirs.push(p);
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let ext = p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
            let supported = matches!(ext.as_deref(), Some("pdf" | "png" | "jpg" | "jpeg" | "tif" | "tiff" | "bmp" | "gif"));
            if supported {
                let rel = p.strip_prefix(root).unwrap_or(&p).to_path_buf();
                out.push((p, rel));
            }
        }
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }
    out
}

/// Write `bytes` to `target` via a staging file in the same directory so partial writes never appear.
fn write_file_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "output".into());
    let tmp = target.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", target.display())
    })
}

/// `pdfcraft-cli batch-scan <input-dir> <output-dir> [--ocr] [--lang auto] [--bw] [--deskew] [--json]`
fn batch_scan_cmd(args: &[String]) -> Result<(), CliError> {
    validate_options("batch-scan", args, BATCH_SCAN_OPTIONS)?;
    let pos = positional_with_specs(args, BATCH_SCAN_OPTIONS);
    let in_dir_arg = *pos.first().ok_or("batch-scan: missing <input-dir>")?;
    let out_dir_arg = *pos.get(1).ok_or("batch-scan: missing <output-dir>")?;
    if pos.len() > 2 {
        return Err(format!("batch-scan: unexpected argument {:?}", pos[2]).into());
    }
    let in_dir = Path::new(in_dir_arg);
    if !in_dir.is_dir() {
        return Err(format!("batch-scan: {in_dir_arg}: not a directory").into());
    }
    let out_dir = Path::new(out_dir_arg);
    std::fs::create_dir_all(out_dir).map_err(|e| format!("batch-scan: {out_dir_arg}: {e}"))?;
    let in_canon = in_dir.canonicalize().map_err(|e| format!("batch-scan: {in_dir_arg}: {e}"))?;
    let out_canon = out_dir.canonicalize().map_err(|e| format!("batch-scan: {out_dir_arg}: {e}"))?;
    if in_canon == out_canon {
        return Err("batch-scan: <output-dir> must be different from <input-dir> to protect originals".into());
    }

    let run_ocr = has_flag(args, "--ocr");
    let bw = has_flag(args, "--bw");
    let deskew = has_flag(args, "--deskew");
    let json_out = has_flag(args, "--json");
    let lang = flag(args, "--lang").unwrap_or("auto");
    let normalized_lang = if lang.eq_ignore_ascii_case("auto") {
        pdfcraft_engine::ocr::AUTO.to_owned()
    } else {
        pdfcraft_engine::ocr::language_code(lang)
            .ok_or_else(|| format!("batch-scan: unknown --lang {lang:?} (use `auto` or an ISO code like en, de, fr, ja, zh)"))?
            .to_owned()
    };

    if run_ocr && !pdfcraft_engine::ocr::available() {
        return Err("batch-scan: --ocr requested, but OCR models are not installed (run `cargo xtask models` or use a release package)".into());
    }

    let inputs = collect_scan_inputs(&in_canon);
    let scan_settings = pdfcraft_engine::scan_clean::ScanCleanSettings {
        look: if bw { pdfcraft_engine::camera_clean::Look::BlackWhite } else { pdfcraft_engine::camera_clean::Look::Colour },
        level: if bw { 55 } else { 50 },
        remove_edge_shadows: true,
        sharpen: true,
        despeckle: true,
        deskew,
    };
    let ocr_settings = pdfcraft_engine::ocr::OcrSettings { language: normalized_lang, ..Default::default() };

    let mut succeeded = 0usize;
    let mut failed_count = 0usize;
    let mut report_rows = Vec::with_capacity(inputs.len());

    for (src_path, rel_path) in &inputs {
        let mut out_rel = rel_path.clone();
        out_rel.set_extension("pdf");
        let dst_path = out_canon.join(&out_rel);
        let name = src_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "scan.pdf".into());

        let outcome: Result<(usize, usize, usize, usize), String> = (|| {
            let raw = Arc::new(std::fs::read(src_path).map_err(|e| format!("{}: {e}", src_path.display()))?);
            let mut session = pdfcraft_engine::Session::new();
            let (_, pdf_bytes) = session.convert_to_pdf(&name, &raw).map_err(|e| e.to_string())?;
            let id = session.open(&name, None, pdf_bytes, None).map_err(|e| e.to_string())?;
            let pages = session.get(id).map_or(0, |d| d.info.pages.len());

            let job = session.scan_clean_job(id, &[], scan_settings).map_err(|e| e.to_string())?;
            let cleaned = job.run(|_, _| true).map_err(|e| e.to_string())?;
            let report = session.apply_scan_clean(id, cleaned).map_err(|e| e.to_string())?;

            let mut ocr_words = 0usize;
            if run_ocr {
                let ocr_pages = session.recognize_text(id, &[], ocr_settings.clone())?;
                ocr_words = ocr_pages.iter().map(|p| p.words.len()).sum();
            }

            let saved = session.save_full_bytes(id).map_err(|e| e.to_string())?;
            write_file_atomic(&dst_path, &saved)?;
            Ok((pages, report.pages_cleaned, report.images_cleaned, ocr_words))
        })();

        match outcome {
            Ok((pages, pages_cleaned, images_cleaned, ocr_words)) => {
                succeeded += 1;
                if !json_out {
                    stdout_line(format_args!(
                        "ok  {} -> {} ({pages}p, cleaned {pages_cleaned}p/{images_cleaned}img{})",
                        src_path.display(),
                        dst_path.display(),
                        if run_ocr { format!(", ocr {ocr_words} words") } else { String::new() }
                    ))?;
                }
                report_rows.push(serde_json::json!({
                    "input": src_path.to_string_lossy(),
                    "output": dst_path.to_string_lossy(),
                    "ok": true,
                    "pages": pages,
                    "pages_cleaned": pages_cleaned,
                    "images_cleaned": images_cleaned,
                    "ocr_words": ocr_words,
                }));
            }
            Err(err) => {
                failed_count += 1;
                if !json_out {
                    let _ = writeln!(std::io::stderr().lock(), "err {}: {err}", src_path.display());
                }
                report_rows.push(serde_json::json!({
                    "input": src_path.to_string_lossy(),
                    "ok": false,
                    "error": err,
                }));
            }
        }
    }

    if json_out {
        let summary = serde_json::json!({
            "input_dir": in_canon.to_string_lossy(),
            "output_dir": out_canon.to_string_lossy(),
            "total": inputs.len(),
            "succeeded": succeeded,
            "failed": failed_count,
            "ocr": run_ocr,
            "bw": bw,
            "deskew": deskew,
            "files": report_rows,
        });
        stdout_line(format_args!("{}", serde_json::to_string_pretty(&summary).unwrap_or_default()))?;
    } else {
        let _ = writeln!(std::io::stderr().lock(), "batch-scan complete: {succeeded}/{} succeeded, {failed_count} failed", inputs.len());
    }

    if failed_count == 0 { Ok(()) } else { Err(format!("batch-scan: {failed_count} file(s) failed").into()) }
}

/// Build the `mcpServers.pdfcraft` entry pointing to `cli_path`.
fn build_mcp_server_entry(cli_path: &str, compact: bool, root: Option<&str>) -> serde_json::Value {
    let mut mcp_args: Vec<String> = vec!["mcp".into()];
    if compact {
        mcp_args.push("--compact".into());
    }
    if let Some(dir) = root {
        mcp_args.push("--root".into());
        mcp_args.push(dir.to_owned());
    }
    serde_json::json!({
        "command": cli_path,
        "args": mcp_args,
    })
}

/// Resolve the default MCP client config path for `target`.
fn mcp_config_path_for_target(target: &str) -> Result<PathBuf, String> {
    let home = || -> Option<PathBuf> {
        #[cfg(windows)]
        {
            std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()).map(PathBuf::from)
        }
        #[cfg(not(windows))]
        {
            std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
        }
    };
    match target {
        "claude-desktop" => {
            #[cfg(windows)]
            {
                if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
                    return Ok(PathBuf::from(appdata).join("Claude").join("claude_desktop_config.json"));
                }
                home()
                    .map(|h| h.join("AppData").join("Roaming").join("Claude").join("claude_desktop_config.json"))
                    .ok_or_else(|| "could not determine APPDATA or USERPROFILE for claude-desktop".into())
            }
            #[cfg(target_os = "macos")]
            {
                home()
                    .map(|h| h.join("Library").join("Application Support").join("Claude").join("claude_desktop_config.json"))
                    .ok_or_else(|| "could not determine HOME for claude-desktop".into())
            }
            #[cfg(all(not(windows), not(target_os = "macos")))]
            {
                if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
                    return Ok(PathBuf::from(xdg).join("Claude").join("claude_desktop_config.json"));
                }
                home()
                    .map(|h| h.join(".config").join("Claude").join("claude_desktop_config.json"))
                    .ok_or_else(|| "could not determine HOME for claude-desktop".into())
            }
        }
        "claude-code" => home().map(|h| h.join(".claude.json")).ok_or_else(|| "could not determine HOME for claude-code".into()),
        "antigravity" => home()
            .map(|h| h.join(".gemini").join("antigravity").join("mcp_config.json"))
            .ok_or_else(|| "could not determine HOME for antigravity".into()),
        other => Err(format!("unknown --target {other:?} (expected: claude-desktop, claude-code, antigravity, print)")),
    }
}

/// Safely merge the `pdfcraft` entry into an existing MCP client JSON config without disturbing
/// any other top-level keys or MCP servers. Refuses malformed JSON or wrong root/container types.
fn merge_mcp_config(existing: Option<&str>, server_entry: serde_json::Value) -> Result<String, String> {
    let mut root: serde_json::Value = match existing {
        None => serde_json::json!({}),
        Some(raw) if raw.trim().is_empty() => serde_json::json!({}),
        Some(raw) => serde_json::from_str(raw).map_err(|e| format!("existing config is not valid JSON (refusing to overwrite): {e}"))?,
    };
    let root_obj = root.as_object_mut().ok_or_else(|| "existing config root must be a JSON object (refusing to overwrite)".to_string())?;
    let servers = root_obj.entry("mcpServers").or_insert_with(|| serde_json::json!({}));
    let servers_obj =
        servers.as_object_mut().ok_or_else(|| "existing \"mcpServers\" field is not a JSON object (refusing to overwrite)".to_string())?;
    servers_obj.insert("ferricpdf".to_owned(), server_entry);
    let mut rendered = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    rendered.push('\n');
    Ok(rendered)
}

/// Clean executable path string (stripping Windows `\\?\` verbatim prefix if present).
fn clean_exe_path(path: &Path) -> String {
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

/// `pdfcraft-cli install-mcp [--target claude-desktop|claude-code|antigravity|print] [--dry-run] [--config PATH] [--root DIR] [--full]`
fn install_mcp_cmd(args: &[String]) -> Result<(), CliError> {
    validate_options("install-mcp", args, INSTALL_MCP_OPTIONS)?;
    let pos = positional_with_specs(args, INSTALL_MCP_OPTIONS);
    if let Some(extra) = pos.first() {
        return Err(format!("install-mcp: unexpected argument {extra:?}").into());
    }
    let target = flag(args, "--target").unwrap_or("print");
    let dry_run = has_flag(args, "--dry-run");
    let compact = !has_flag(args, "--full");
    let root = flag(args, "--root");
    let config_override = flag(args, "--config");

    let exe_str = std::env::current_exe().ok().map(|p| clean_exe_path(&p.canonicalize().unwrap_or(p))).unwrap_or_else(|| "ferricpdf-cli".to_owned());
    let entry = build_mcp_server_entry(&exe_str, compact, root);

    if target == "print" && config_override.is_none() {
        let snippet = merge_mcp_config(None, entry)?;
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(snippet.as_bytes()).and_then(|()| stdout.flush()).map_err(CliError::Stdout)?;
        return Ok(());
    }

    let config_path = match config_override {
        Some(p) => PathBuf::from(p),
        None => mcp_config_path_for_target(target)?,
    };
    let existing =
        if config_path.exists() { Some(std::fs::read_to_string(&config_path).map_err(|e| format!("{}: {e}", config_path.display()))?) } else { None };
    let merged = merge_mcp_config(existing.as_deref(), entry)?;
    if dry_run {
        let _ = writeln!(std::io::stderr().lock(), "dry-run: would write {}", config_path.display());
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(merged.as_bytes()).and_then(|()| stdout.flush()).map_err(CliError::Stdout)?;
        return Ok(());
    }
    write_file_atomic(&config_path, merged.as_bytes())?;
    stdout_line(format_args!(
        "{}",
        serde_json::json!({
            "installed": true,
            "target": target,
            "config_path": config_path.to_string_lossy(),
            "compact": compact,
        })
    ))?;
    Ok(())
}

/// `ferricpdf-cli handwriting-extract <file.pdf> [--pages 1-3] [--dpi 240] [--format text|markdown|json] [--out-pdf searchable.pdf] [--out-ink ink.png] [--out-vector vec.pdf] [--no-rules] [--no-trocr]`
fn handwriting_extract_cmd(args: &[String]) -> Result<(), CliError> {
    use pdfcraft_engine::handwriting::{HandwritingExtractSettings, encode_ink_layer_png, export_vector_ink_pdf};

    validate_options("handwriting-extract", args, HANDWRITING_EXTRACT_OPTIONS)?;
    let pos = positional_with_specs(args, HANDWRITING_EXTRACT_OPTIONS);
    let path = *pos.first().ok_or("handwriting-extract: missing file")?;
    let bytes = read(path)?;
    let password = flag(args, "--password");
    let format = flag(args, "--format").unwrap_or("text");
    if !matches!(format, "text" | "markdown" | "json") {
        return Err(format!("handwriting-extract: unknown --format {format:?} (expected: text, markdown, json)").into());
    }
    let pages = match flag(args, "--pages") {
        Some(spec) => parse_page_spec(spec)?,
        None => Vec::new(),
    };
    let mut settings = HandwritingExtractSettings::default();
    if let Some(d) = flag(args, "--dpi") {
        settings.dpi = d.parse::<f32>().map_err(|_| format!("handwriting-extract: invalid --dpi {d:?}"))?.clamp(100.0, 450.0);
    }
    if has_flag(args, "--no-rules") {
        settings.options.suppress_rules = false;
    }
    if has_flag(args, "--no-trocr") {
        settings.options.use_trocr_fusion = false;
    }
    let out_pdf = flag(args, "--out-pdf");
    let out_ink = flag(args, "--out-ink");
    let out_vector = flag(args, "--out-vector");
    settings.apply_searchable_layer = out_pdf.is_some();
    settings.options.extract_ink_layer = out_ink.is_some();
    settings.options.vectorize_ink = out_vector.is_some();

    let mut session = pdfcraft_engine::Session::new();
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let id = session.open(name, Some(path.to_owned()), bytes, password).map_err(|e| format!("{path}: {e}"))?;
    let extracted = session.extract_handwriting(id, &pages, settings).map_err(|e| format!("handwriting-extract: {e}"))?;

    if let Some(pdf_out) = out_pdf {
        let saved = session.save_full_bytes(id).map_err(|e| format!("handwriting-extract: {e}"))?;
        write_file_atomic(Path::new(pdf_out), &saved)?;
    }
    if let Some(ink_out) = out_ink {
        for (i, ep) in extracted.iter().enumerate() {
            if let Some(ref layer) = ep.ink_layer {
                let png = encode_ink_layer_png(layer).map_err(|e| format!("handwriting-extract: {e}"))?;
                let target = if extracted.len() == 1 {
                    PathBuf::from(ink_out)
                } else {
                    PathBuf::from(format!("{}_p{}.png", ink_out.trim_end_matches(".png"), i + 1))
                };
                write_file_atomic(&target, &png)?;
            }
        }
    }
    if let Some(vec_out) = out_vector {
        let vpdf = export_vector_ink_pdf(&extracted).map_err(|e| format!("handwriting-extract: {e}"))?;
        write_file_atomic(Path::new(vec_out), &vpdf)?;
    }

    match format {
        "text" => {
            let joined = extracted.iter().map(|e| e.plain_text()).collect::<Vec<_>>().join("\n\n");
            stdout_line(format_args!("{joined}"))?;
        }
        "markdown" => {
            let joined = extracted.iter().map(|e| e.markdown()).collect::<Vec<_>>().join("\n\n---\n\n");
            stdout_line(format_args!("{joined}"))?;
        }
        "json" => {
            let pages_json: Vec<serde_json::Value> = extracted
                .iter()
                .map(|ep| {
                    serde_json::json!({
                        "page": ep.page + 1,
                        "mean_confidence": ep.mean_confidence,
                        "handwritten_lines": ep.handwritten_lines,
                        "printed_lines": ep.printed_lines,
                        "trocr_used": ep.trocr_used,
                        "rules_suppressed": ep.rules_suppressed,
                        "text": ep.plain_text(),
                        "markdown": ep.markdown(),
                        "error": ep.error,
                    })
                })
                .collect();
            let out = serde_json::json!({ "file": path, "pages_processed": extracted.len(), "pages": pages_json });
            stdout_line(format_args!("{}", serde_json::to_string_pretty(&out).unwrap_or_default()))?;
        }
        _ => {}
    }
    Ok(())
}

/// `ferricpdf-cli handwriting-edit <in.pdf> --page N --rect x0,y0,x1,y1 --text TEXT --out out.pdf [--mode match_writer|preset|typed] [--style Caveat]`
fn handwriting_edit_cmd(args: &[String]) -> Result<(), CliError> {
    use pdfcraft_engine::{Edit, HandwritingEditMode};

    validate_options("handwriting-edit", args, HANDWRITING_EDIT_OPTIONS)?;
    let pos = positional_with_specs(args, HANDWRITING_EDIT_OPTIONS);
    let path = *pos.first().ok_or("handwriting-edit: missing input file")?;
    let out_path = flag(args, "--out").ok_or("handwriting-edit: missing --out")?;
    let page_1: usize =
        flag(args, "--page").ok_or("handwriting-edit: missing --page")?.parse().map_err(|_| "handwriting-edit: --page must be a positive integer")?;
    if page_1 == 0 {
        return Err("handwriting-edit: --page is 1-based".into());
    }
    let rect_str = flag(args, "--rect").ok_or("handwriting-edit: missing --rect x0,y0,x1,y1")?;
    let nums: Vec<f64> = rect_str
        .split(',')
        .map(|s| s.trim().parse::<f64>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "handwriting-edit: --rect must be 4 comma-separated numbers (x0,y0,x1,y1)")?;
    let r = <[f64; 4]>::try_from(nums).map_err(|_| "handwriting-edit: --rect must have 4 numbers")?;
    let text = flag(args, "--text").ok_or("handwriting-edit: missing --text")?.to_owned();
    let mode = match flag(args, "--mode").unwrap_or("match_writer") {
        "match_writer" => HandwritingEditMode::MatchWriter,
        "preset" => HandwritingEditMode::StylePreset(flag(args, "--style").unwrap_or("Caveat").to_owned()),
        "typed" => HandwritingEditMode::ConvertToTyped { family: flag(args, "--style").map(str::to_owned) },
        other => return Err(format!("handwriting-edit: unknown --mode {other:?} (match_writer, preset, typed)").into()),
    };

    let bytes = read(path)?;
    let mut session = pdfcraft_engine::Session::new();
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let id = session.open(name, Some(path.to_owned()), bytes, flag(args, "--password")).map_err(|e| format!("{path}: {e}"))?;
    let page = page_1 - 1;
    let info =
        session.get(id).and_then(|d| d.info.pages.get(page)).cloned().ok_or_else(|| format!("handwriting-edit: page {page_1} out of range"))?;
    let a = info.view_to_user(r[0] as f32, r[1] as f32);
    let b = info.view_to_user(r[2] as f32, r[3] as f32);
    let user_box = [f64::from(a[0].min(b[0])), f64::from(a[1].min(b[1])), f64::from(a[0].max(b[0])), f64::from(a[1].max(b[1]))];

    session.apply(id, Edit::EditHandwriting { page, rect: user_box, text, mode }).map_err(|e| format!("handwriting-edit: {e}"))?;
    let saved = session.save_full_bytes(id).map_err(|e| format!("handwriting-edit: {e}"))?;
    write_file_atomic(Path::new(out_path), &saved)?;
    stdout_line(format_args!("{}", serde_json::json!({ "saved": out_path, "page": page_1, "bytes": saved.len() })))?;
    Ok(())
}

/// `ferricpdf-cli polish <in.pdf> --out clean.pdf [--maximum] [--keep-searchable-text] [--strip-bookmarks] [--keep-annotations] [--flatten-dpi 300] [--json]`
fn polish_cmd(args: &[String]) -> Result<(), CliError> {
    use pdfcraft_engine::polish::{PolishOptions, PolishSettings, polish_pdf_bytes};

    validate_options("polish", args, POLISH_OPTIONS)?;
    let pos = positional_with_specs(args, POLISH_OPTIONS);
    let path = *pos.first().ok_or("polish: missing input file")?;
    let out_path = flag(args, "--out").ok_or("polish: missing --out")?;
    let bytes = read(path)?;

    let mut options = if has_flag(args, "--maximum") { PolishOptions::maximum() } else { PolishOptions::default() };
    if has_flag(args, "--keep-searchable-text") {
        options.keep_searchable_text = true;
    }
    if has_flag(args, "--strip-bookmarks") {
        options.strip_bookmarks = true;
    }
    if has_flag(args, "--keep-annotations") {
        options.flatten_annotations_and_forms = false;
    }
    let uniform_flatten_dpi = match flag(args, "--flatten-dpi") {
        Some(v) => Some(v.parse::<f32>().map_err(|_| format!("polish: invalid --flatten-dpi {v:?}"))?.clamp(72.0, 600.0)),
        None => None,
    };
    let settings = PolishSettings { options, uniform_flatten_dpi, flatten_jpeg_quality: 92 };
    let outcome = polish_pdf_bytes(bytes, flag(args, "--password"), &settings).map_err(|e| format!("polish: {e}"))?;
    write_file_atomic(Path::new(out_path), &outcome.bytes)?;

    if has_flag(args, "--json") {
        let j = serde_json::json!({
            "saved": out_path,
            "bytes": outcome.bytes.len(),
            "passed": outcome.audit.passed,
            "report": {
                "info_entries_removed": outcome.report.info_entries_removed,
                "xmp_streams_removed": outcome.report.xmp_streams_removed,
                "private_data_removed": outcome.report.private_data_removed,
                "thumbnails_removed": outcome.report.thumbnails_removed,
                "editor_markers_removed": outcome.report.editor_markers_removed,
                "resources_normalized": outcome.report.resources_normalized,
                "pages_consolidated": outcome.report.pages_consolidated,
                "image_metadata_segments_removed": outcome.report.image_metadata_segments_removed,
                "hidden_items_removed": outcome.report.hidden_items_removed,
            },
            "audit": {
                "passed": outcome.audit.passed,
                "pages": outcome.audit.pages,
                "eof_count": outcome.audit.eof_count,
                "info_keys": outcome.audit.info_keys,
                "xmp_streams": outcome.audit.xmp_streams,
                "piece_info_count": outcome.audit.piece_info_count,
                "thumbnails_remaining": outcome.audit.thumbnails_remaining,
                "editor_markers": outcome.audit.editor_markers,
                "image_metadata_segments": outcome.audit.image_metadata_segments,
                "multi_stream_pages": outcome.audit.multi_stream_pages,
                "annotations_remaining": outcome.audit.annotations_remaining,
                "form_fields_remaining": outcome.audit.form_fields_remaining,
                "attachments_remaining": outcome.audit.attachments_remaining,
                "javascript_remaining": outcome.audit.javascript_remaining,
            }
        });
        stdout_line(format_args!("{}", serde_json::to_string_pretty(&j).unwrap_or_default()))?;
    } else {
        stdout_line(format_args!(
            "Clean Polish {}: {} ({} bytes, {} page(s), {} EOF, {} /Info, {} XMP, {} EXIF, {} markers)",
            if outcome.audit.passed { "VERIFIED" } else { "FAILED" },
            out_path,
            outcome.bytes.len(),
            outcome.audit.pages,
            outcome.audit.eof_count,
            outcome.audit.info_keys,
            outcome.audit.xmp_streams,
            outcome.audit.image_metadata_segments,
            outcome.audit.editor_markers,
        ))?;
    }
    if outcome.audit.passed { Ok(()) } else { Err("polish: post-write verification audit detected remaining traces".into()) }
}

#[cfg(test)]
mod tests {
    use super::{build_mcp_server_entry, control_file_problem, merge_mcp_config, parse_page_spec};

    #[test]
    fn a_control_file_must_be_yours_and_private() {
        // Regular file type bits (0o100000) don't matter, only the owner and the permission bits.
        assert_eq!(control_file_problem(1000, 0o100600, 1000), None);
        assert_eq!(control_file_problem(1000, 0o600, 1000), None);
        assert_eq!(control_file_problem(1000, 0o400, 1000), None);
        let other = control_file_problem(1001, 0o600, 1000).unwrap_or_default();
        assert!(other.contains("owned by another user") && other.contains("1001"), "{other}");
        // Root gets no exception: a file a user planted is still theirs.
        assert!(control_file_problem(1000, 0o600, 0).is_some_and(|p| p.contains("owned by another user")));
        for mode in [0o644, 0o640, 0o604, 0o660, 0o606, 0o620, 0o602, 0o610, 0o601, 0o100666] {
            let open = control_file_problem(1000, mode, 1000).unwrap_or_default();
            assert!(open.contains("other users"), "{mode:o}: {open}");
        }
        assert!(control_file_problem(1000, 0o100644, 1000).unwrap_or_default().contains("mode 644"));
    }

    #[test]
    fn page_spec_parses_single_pages_and_ranges() {
        assert_eq!(parse_page_spec("1-3").unwrap(), vec![0, 1, 2]);
        assert_eq!(parse_page_spec("1, 3, 5-7, 3").unwrap(), vec![0, 2, 4, 5, 6]);
        assert!(parse_page_spec("0").is_err());
        assert!(parse_page_spec("5-2").is_err());
        assert!(parse_page_spec("").is_err());
    }

    #[test]
    fn merge_mcp_config_preserves_existing_servers_and_refuses_corrupt_json() {
        let entry = build_mcp_server_entry("/usr/bin/ferricpdf-cli", true, Some("/docs"));
        assert_eq!(entry["command"], "/usr/bin/ferricpdf-cli");
        assert_eq!(entry["args"], serde_json::json!(["mcp", "--compact", "--root", "/docs"]));

        // Fresh config
        let fresh = merge_mcp_config(None, entry.clone()).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&fresh).unwrap();
        assert_eq!(parsed["mcpServers"]["ferricpdf"], entry);

        // Existing config with another server & custom keys stays intact
        let existing = r#"{ "theme": "dark", "mcpServers": { "github": { "command": "gh-mcp" } } }"#;
        let merged = merge_mcp_config(Some(existing), entry.clone()).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["mcpServers"]["github"]["command"], "gh-mcp");
        assert_eq!(parsed["mcpServers"]["ferricpdf"], entry);

        // Malformed JSON or non-object mcpServers is refused safely
        assert!(merge_mcp_config(Some("{ invalid json"), entry.clone()).is_err());
        assert!(merge_mcp_config(Some(r#"{ "mcpServers": [] }"#), entry).is_err());
    }
}
