---
name: pdfcraft-agent
description: Search folders of PDFs, extract structured tables offline, inspect/OCR/edit/redact/combine PDFs, and navigate the live PdfCraft desktop window via MCP and pdfcraft-cli.
---

# PdfCraft Agent Skill

Use this skill whenever the user wants to find information across PDF folders, extract tables or text, OCR scanned documents, redact sensitive data, fill forms, reorganize pages, or open and navigate documents live in the PdfCraft desktop app.

## Prerequisites

- The `pdfcraft` MCP server is connected (`pdfcraft-cli mcp --compact`).
- For live desktop window navigation (`gui_*` tools), the user's PdfCraft app should be running with `--ai-bridge` (or **Settings ▸ Local AI agent bridge** enabled). Always call `gui_status` before assuming the GUI is live.

## Core Workflows

### 1. Search a Folder of PDFs and Jump Straight to the Match in PdfCraft

1. Call `folder_search` with `{ "folder": "<dir>", "query": "<phrase>" }` (optional: `glob`, `case_sensitive`, `whole_word`, `max_depth`, `max_matches`).
2. Review the ranked `{ path, file_name, page, snippet, match_count }` results.
3. Check `gui_status`. If `running: true`, call `gui_open` with `{ "path": match.path, "page": match.page, "fit": "width" }` — and optionally `gui_navigate` with `{ "find": "<phrase>", "panel": "search" }` so the exact match is highlighted live for the user!

### 2. Deterministic Offline Table Extraction (Invoices, Statements, Schedules)

1. Call `table_extract` with `{ "path": "<file.pdf>", "format": "markdown" }` (or `"csv"` / `"json"`, plus optional `pages: [1, 2]` or `rect: [x0, y0, x1, y1]`).
2. For an already-open headless session document, pass `"doc": <id>` instead of `"path"`.
3. For scanned PDFs without embedded text, run OCR first (see Workflow 3), then call `table_extract` on the resulting document id — OCR word bounding boxes feed directly into the table extractor!

### 3. Headless Inspect, Edit, OCR, Redact & Show Live Result

1. Open the file headlessly with `doc_open { "path": "<file.pdf>" }` to obtain `doc` id.
2. Discover specialized tools in compact mode with `tool_search` and execute them with `tool_call`:
   - **OCR**: `tool_search { "category": "ocr" }` -> `ocr_status`, `ocr_recognize`, `ocr_suspects`, `ocr_correct`.
   - **True Redaction** (permanently removes underlying text/images, not black boxes): `redact_mark` (by `pattern`: `email|phone|credit-card|ssn|date`, `find`, `words`, or `rect`), then `redact_apply`, then verify with `doc_audit_redactions`.
   - **Forms**: `form_fields`, `form_fill`, `form_detect_fields`, `doc_flatten`.
   - **Pages & Marks**: `page_rotate`, `page_delete`, `page_move`, `page_extract`, `doc_combine`, `doc_split`, `doc_watermark`, `doc_header_footer`, `doc_optimize`.
3. Every edit is undoable (`edit_undo`) in memory until you call `doc_save { "doc": <id> }` (or pass `"path"` for Save As).
4. If the file is currently open in PdfCraft (`gui_status` shows `running: true`), call `gui_reload_active` (or `gui_open { "path": saved_path }`) so the user sees the updated PDF live immediately, then optionally verify the visual result with `gui_screenshot { "max_side": 1280 }` (or headless `render_preview`).

### 4. Driving the Live PdfCraft Desktop GUI

- **Check state**: `gui_status` returns open tabs (`documents`), `active` doc/page/zoom, `mode`, `left_panel`, `right_panel`, and `window` size.
- **Open & jump**: `gui_open { "path": "...", "page": 4, "zoom": 125, "panel": "bookmarks" }`.
- **Navigate**: `gui_navigate` switches `tab` (0-based index or filename substring), jumps to `page` (1-based), sets `zoom` or `fit` (`width|page|visible|actual`), `layout`, opens `panel` (`search|pages|bookmarks|comments|fields|layers|attachments|signatures|accessibility|tags|compare|none`), switches `mode` (`all|read|edit|convert|sign`), or triggers `find`.
- **Visual check**: `gui_screenshot` returns a bounded `image/png` block of the whole window or a `[x0, y0, x1, y1]` region.
- **Advanced UI interaction** (via `tool_call`): `gui_command` executes any registered command id, `gui_inspect` queries the AccessKit widget tree, and `gui_click` / `gui_type` interact with specific widgets.

## Safety Rules

- Never overwrite a user's original PDF without either confirming or saving to a new output path when performing destructive edits (`redact_apply`, `page_delete`, `doc_flatten`).
- `gui_reload_active` refuses to close a tab that has unsaved GUI edits (`dirty: true`); ask the user to save or discard their GUI changes first, or open the newly saved copy alongside it.
- Page numbers are always **1-based** across every MCP tool and CLI command.
- Respect `--root` directory confinement when active.
