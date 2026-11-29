---
name: ferricpdf-agent
description: Search folders of PDFs, extract structured tables offline, extract and edit handwriting offline (hybrid TrOCR + PP-OCRv6, style-matched editing, direct ink ops), clean-polish PDFs with zero metadata, inspect/OCR/edit/redact/combine PDFs, edit embedded images, and navigate the live FerricPDF desktop window via MCP and ferricpdf-cli.
---

# FerricPDF Agent Skill

Use this skill whenever the user wants to find information across PDF folders, extract tables or text, extract or edit handwritten PDFs offline, clean-polish PDFs to zero metadata/EXIF/editor traces, OCR scanned documents, inspect/enhance/edit embedded PDF images, redact sensitive data, fill forms, reorganize pages, or open and navigate documents live in the FerricPDF desktop app.

## Prerequisites

- The `ferricpdf` MCP server is connected (`ferricpdf-cli mcp --compact`).
- For live desktop window navigation (`gui_*` tools), the user's FerricPDF app should be running with `--ai-bridge` (or **Settings ▸ Local AI agent bridge** enabled). Always call `gui_status` before assuming the GUI is live.

## Core Workflows

### 1. Search a Folder of PDFs and Jump Straight to the Match in FerricPDF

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
4. If the file is currently open in FerricPDF (`gui_status` shows `running: true`), call `gui_reload_active` (or `gui_open { "path": saved_path }`) so the user sees the updated PDF live immediately, then optionally verify the visual result with `gui_screenshot { "max_side": 1280 }` (or headless `render_preview`).

### 4. Image Studio & Embedded PDF Image Editing

FerricPDF supports direct raster Image XObjects **and** single-image Form XObjects (exported by Word, PowerPoint, Figma, Canva, Chrome, and InDesign):

1. Inspect images on a page with `tool_call { "name": "page_images", "arguments": { "doc": <id>, "page": 1 } }`. Each entry returns `image` (1-based), `rect`, `visible_rect`, `kind`, `pixels`, `has_inner_raster`, `effective_dpi`, and `dpi_rating` (`low_res | acceptable | sharp | oversized`).
2. Edit any image with `tool_call { "name": "image_edit", "arguments": { "doc": <id>, "page": 1, "image": 1, "action": "<action>", ... } }`:
   - **Geometry & Crop**: `move` (`rect`), `rotate` (`quarters` or `degrees`), `flip_horizontal`, `flip_vertical`, `crop` (`rect`, clip-only), `crop_pixels` (`rect`, discards hidden pixels), `duplicate` (`dx`, `dy`, default 18 pt).
   - **Style & Frame**: `opacity` (`opacity: 0.0..1.0`), `border` (`width` in pt, `color` hex/name/`[r,g,b]`).
   - **Image Studio Pixel Processing (`action: "adjust"`)**: `brightness` / `contrast` / `saturation` / `exposure` (`-1..1`), `sharpen` (`0..1`), `auto_enhance`, `greyscale`, `bw_sauvola`, `invert`, `remove_white_bg` (with `bg_tolerance`, `bg_feather`, `bg_border_flood`), `corner_radius_pct` (`0..50`, `50` = circle/oval), and `target_max_dpi` (downscale oversized images cleanly).
   - **Replace / Extract / Delete**: `replace` (`path`), `delete`, or extract to disk via `image_save { "doc": <id>, "page": 1, "image": 1, "path": "<out.png>" }`.
3. Every `image_edit` call is a single undoable step (`edit_undo`). Save with `doc_save` and call `gui_reload_active` if open in the desktop app.

### 5. Offline Handwriting Studio & Zero-Metadata Clean Polish

1. **Extract Handwriting (`handwriting_extract`)**: Call `handwriting_extract { "doc": <id>, "pages": [1], "dpi": 240, "suppress_rules": true, "enhance_chromatic_ink": true, "use_trocr_fusion": true, "apply_searchable_layer": true, "out_ink_png": "ink.png", "out_vector_pdf": "vector.pdf" }`. Returns per-line text, Markdown, script classification (`handwritten | printed`), pen ink hex, slant, stroke width, and optional transparent RGBA ink PNG + even-odd cubic Bézier vector PDF.
2. **Analyze Writer Style (`handwriting_analyze_style`)**: Call `tool_call { "name": "handwriting_analyze_style", "arguments": { "doc": <id>, "page": 1, "rect": [x0, y0, x1, y1] } }` to inspect pen RGB, paper RGB, nib width, slant, optical blur, detected ruled lines, and best-matching OFL handwriting face.
3. **In-Place Style-Matched Handwriting Edit (`handwriting_edit`)**: Call `handwriting_edit { "doc": <id>, "page": 1, "rect": [x0, y0, x1, y1], "text": "$4,150.00", "mode": "match_writer" }` (modes: `match_writer`, `preset` with `style` from `Caveat | Kalam | Patrick Hand | Architects Daughter | Indie Flower | Shadows Into Light Two | Dancing Script`, or `typed`). Preserves shadowed paper gradients and reconstructs ruled lines seamlessly. Undoable.
4. **Direct Ink Operations (`handwriting_ink_op`)**: Call `tool_call { "name": "handwriting_ink_op", "arguments": { "doc": <id>, "page": 1, "op": "recolor | erase | transform | move | weight_clean | vectorize | freehand_pen", ... } }` using `rect`, freeform `lasso` polygon, `brush_points`, or `strokes` — zero OCR required, undoable.
5. **Zero-Metadata Clean Polish & Export (`doc_polish`)**: Call `doc_polish { "doc": <id>, "out": "clean.pdf", "maximum": true, "uniform_flatten_dpi": 300 }` (or pass `"path"` for a file on disk). Strips all `/Info`, `/ModDate`, XMP, `/PieceInfo`, thumbnails, JPEG/JP2 EXIF/IPTC/COM, internal editor markers, consolidates content streams into a single revision (`1 %%EOF`), and returns a mandatory byte-level `audit` receipt (`audit.passed == true`).

### 6. Driving the Live FerricPDF Desktop GUI

- **Check state**: `gui_status` returns open tabs (`documents`), `active` doc/page/zoom, `mode`, `left_panel`, `right_panel`, and `window` size.
- **Open & jump**: `gui_open { "path": "...", "page": 4, "zoom": 125, "panel": "bookmarks" }`.
- **Navigate**: `gui_navigate` switches `tab` (0-based index or filename substring), jumps to `page` (1-based), sets `zoom` or `fit` (`width|page|visible|actual`), `layout`, opens `panel` (`search|pages|bookmarks|comments|fields|layers|attachments|signatures|accessibility|tags|compare|none`), switches `mode` (`all|read|edit|convert|sign`), or triggers `find`.
- **Visual check**: `gui_screenshot` returns a bounded `image/png` block of the whole window or a `[x0, y0, x1, y1]` region.
- **Advanced UI interaction** (via `tool_call`): `gui_command` executes any registered command id, `gui_inspect` queries the AccessKit widget tree, `gui_click` / `gui_type` interact with widgets, and control options `select-image` (0-based index on current page) and `image-crop` (`on|off`) select an image or activate on-canvas visual crop mode directly.

## Safety Rules

- Never overwrite a user's original PDF without either confirming or saving to a new output path when performing destructive edits (`redact_apply`, `page_delete`, `doc_flatten`).
- `gui_reload_active` refuses to close a tab that has unsaved GUI edits (`dirty: true`); ask the user to save or discard their GUI changes first, or open the newly saved copy alongside it.
- Page numbers are always **1-based** across every MCP tool and CLI command.
- Respect `--root` directory confinement when active.
