<p align="center">
  <img src="assets/app-icon/hicolor/256x256/apps/ai.storyteller.pdfcraft.png" alt="FerricPDF App Icon" width="108" height="108">
</p>

<h1 align="center">FerricPDF</h1>

<p align="center">
  <b>A clean-room, pure-Rust professional PDF workstation built on <a href="https://github.com/storytold/pdfcraft">PdfCraft</a>.</b><br>
  Image Studio · Offline Handwriting Studio (TrOCR + PP-OCRv6) · Zero-Metadata Clean Polish · Font-Matched Text Editing · 66-Language OCR · Smart Redaction · Windows 11 &amp; Outlook Previewer · Agent-Native MCP
</p>

<p align="center">
  <img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-1d76db">
  <img alt="Written in Rust" src="https://img.shields.io/badge/written%20in-Rust%20(unsafe%20forbidden%20in%20core)-d9532f">
  <img alt="Zero Subscriptions · Zero Telemetry" src="https://img.shields.io/badge/telemetry-zero%20%C2%B7%20100%25%20offline-0f766e">
  <img alt="Built on PdfCraft" src="https://img.shields.io/badge/built%20on-storytold%2Fpdfcraft-334155">
  <img alt="MCP Ready" src="https://img.shields.io/badge/MCP-Claude%20%C2%B7%20Antigravity-6366f1">
</p>

> [!NOTE]
> **Built on Open-Source Upstream [PdfCraft (`storytold/pdfcraft`)](https://github.com/storytold/pdfcraft).**
> **FerricPDF** is an independent, clean-room workstation fork built directly on the pure-Rust PDF engine, renderer, CLI, and `egui` shell created by the **ArtCraft / PdfCraft open-source contributors** (dual-licensed under `MIT OR Apache-2.0`). FerricPDF is not affiliated with or endorsed by ArtCraft; all upstream trademark assets have been removed from this repository while preserving full open-source attribution in [Architecture, Credits, License & Upstream Attribution](#11-architecture-credits-license--upstream-attribution), [NOTICE](NOTICE), and [ATTRIBUTION.md](ATTRIBUTION.md).

<p align="center">
  <img src="docs/images/showcase/01-hero-workstation.png" alt="FerricPDF showing an executive project brief in Midnight Navy theme with Fluent Blue accent, crisp white page canvas, contextual tool bar, and All Tools dock" width="100%">
  <br>
  <sub><b>Executive Workstation</b> — Midnight Navy chrome with Fluent Blue accent and crisp white pages, displaying a multi-page architectural brief.</sub>
</p>

<p align="center">
  <a href="#1-what-ferricpdf-is">Overview</a> ·
  <a href="#2-flagship-pdf-image-editing--image-studio">Image Studio</a> ·
  <a href="#3-9-curated-viewer-themes--7-accent-colours--crisp-white-pages-always">Themes</a> ·
  <a href="#4-high-fidelity-font-matched-text-editing--inline-format-bar">Text Editing</a> ·
  <a href="#5-world-class-offline-66-language-ocr--in-place-scan-enhancement">OCR &amp; Scans</a> ·
  <a href="#5b-offline-handwriting-studio--zero-metadata-clean-polish">Handwriting &amp; Clean Polish</a> ·
  <a href="#6-multi-document--light-table-power-workflows">Split &amp; Search</a> ·
  <a href="#7-signing-printing-compression--verified-smart-redaction">Sign &amp; Redact</a> ·
  <a href="#8-deep-windows-11--64-bit-classic-outlook-integration">Windows &amp; Outlook</a> ·
  <a href="#9-agent-native-control-for-claude--antigravity-zero-in-app-llm-bloat">MCP &amp; Agents</a> ·
  <a href="#10-installation-1-click-self-updater--profile-sync">Install &amp; Sync</a> ·
  <a href="#11-architecture-credits-license--upstream-attribution">Credits</a>
</p>

---

## 1. What FerricPDF Is

**FerricPDF** is a fast, local-first, pure-Rust PDF editor, viewer, image studio, OCR workbench, and Windows shell suite engineered for serious daily Windows 11, Classic Outlook, and AI-assisted document workflows — with zero subscriptions, zero accounts, zero telemetry, and zero bloated in-app LLM sidebars.

| Design Principle | What It Means in Practice |
|---|---|
| **Zero subscriptions, zero cloud, zero telemetry** | Every render, edit, OCR pass, redaction, signature, table extraction, and image adjustment executes 100% locally on your CPU/GPU. No background network calls at startup. |
| **Memory-safe clean-room Rust core** | Workspace-wide `unsafe_code = "forbid"` across all PDF parsing, rendering, editing, OCR, redaction, signing, and UI crates (only the thin Win32 COM shell boundary in `ferricpdf-preview.dll` uses documented FFI, while its rendering core forbids `unsafe`). |
| **Fearless atomic & incremental saves** | Standard edits append clean incremental updates leaving original bytes untouched; atomic temp-file swaps, deep multi-step undo/redo across saves, and crash recovery keep documents safe. |
| **Zero in-app AI bloat — Agent-Native instead** | Rather than embedding proprietary cloud LLMs inside your PDF reader, FerricPDF exposes an opt-in stdio **MCP server** (`ferricpdf-cli mcp --compact`) and an authenticated loopback **Live GUI Bridge** (`ferricpdf --ai-bridge`) for **Claude Desktop**, **Claude Code**, and **Google Antigravity**. |
| **Built for daily Windows 11 & Classic Outlook work** | Ships with a native 64-bit COM Preview Handler (`ferricpdf-preview.dll`) for Outlook & File Explorer, Explorer cover thumbnails, right-click PDF actions, Outlook temp-cache save protection, and 1-click *Email This PDF*. |

---

## 2. Flagship PDF Image Editing & Image Studio

Most PDF editors treat embedded images as static boxes you can barely nudge or delete. FerricPDF turns **Edit a PDF** into a real **Image Studio** operating directly on native PDF raster XObjects and nested Form XObjects (from Word, PowerPoint, Canva, Figma, Chrome, and InDesign).

<p align="center">
  <img src="docs/images/showcase/02-image-studio.png" alt="Flagship Image Studio showing an architectural hero photo selected with 8 resize handles, top rotation knob, floating contextual action bar, live DPI quality badge, and Image Studio left panel" width="100%">
  <br>
  <sub><b>Flagship Image Studio</b> — 1st-click selection with 8 resize handles, top rotation knob, floating contextual toolbar, and real-time Image Studio side panel showing native resolution &amp; DPI sharpness badge.</sub>
</p>

### Direct On-Canvas Manipulation
- **Smart 1st-Click Selection:** Click any embedded photo, logo, chart, or pasted image to select it immediately whenever the click does not land on editable text above it. Full-page scanned backgrounds and vector templates stay safely locked behind <kbd>Alt</kbd>+Click so clicking margins never drags the page background.
- **Nested Form XObject Transparency:** Word, PowerPoint, Figma, Canva, and Chrome routinely wrap images inside single-image **Form XObjects**. FerricPDF inspects nested streams and exposes their inner raster seamlessly for **Replace**, **Save As**, **Image Studio adjustments**, **Remove White BG**, **Crop**, and **DPI diagnostics** without touching sibling placements or other pages.
- **8 Resize Handles + Top Rotation Knob:** Corner handles lock aspect ratio by default (hold <kbd>Shift</kbd> to unlock free stretch); edge midpoint pills scale cleanly along one axis. Drag the top rotation knob smoothly to any angle (hold <kbd>Shift</kbd> for `15°` snap increments).
- **Live Pixel Texture Preview & Magnetic Snap Guides:** Dragging, resizing, or rotating renders the real bitmap pixels live alongside a floating size/DPI or angle pill and magnetic alignment guides to page edges, centres, `0.5 in` margins, and sibling objects (hold <kbd>Alt</kbd> to bypass snapping).
- **Floating Contextual Action Bar:** Hovers directly above any selected image with 1-click **Crop**, **Adjust**, **Remove White BG**, **Rotate 90° CCW/CW**, **Flip H/V**, **Arrange Z-Order**, **Duplicate**, **Copy Image**, **Replace**, **Save As**, and **Delete**.

### Interactive On-Canvas Visual Crop Mode

<p align="center">
  <img src="docs/images/showcase/03-image-interactive-crop.png" alt="Interactive On-Canvas Crop Mode in Obsidian Dark with Emerald Teal accent showing dimmed outer mask, crisp white corner L-brackets, rule-of-thirds guides, and floating aspect-ratio & Apply/Discard control bar" width="100%">
  <br>
  <sub><b>Interactive On-Canvas Crop Mode</b> — White L-bracket corners, rule-of-thirds guides, aspect-ratio presets (<code>Free</code>, <code>Original</code>, <code>1:1</code>, <code>4:3</code>, <code>16:9</code>), and non-destructive <b>Apply</b> vs destructive <b>Discard</b> pixel trim.</sub>
</p>

- **Non-Destructive Clip (`Apply`):** Writes a clean PDF clip path so hidden pixels remain recoverable and original XObjects stay intact.
- **Destructive Pixel Trim (`Discard`):** Physically crops the raster bitmap and embeds a smaller image to permanently strip hidden borders and shrink PDF size — without affecting other placements of the same XObject.

### Real Engine Before & After: Feathered `/SMask` Background Removal, Auto-Enhance & Rounded Corners

<p align="center">
  <img src="docs/images/showcase/04-image-bg-removal-before-after.png" alt="Side-by-side real engine render comparing original embedded white-box emblem and hazy square photo against feathered /SMask transparent background removal, Auto-Enhance, and 12% rounded corners" width="100%">
  <br>
  <sub><b>Genuine Engine Output</b> — Rendered directly via <code>ferricpdf-cli</code> before and after a single <code>ImageEdit::Adjust</code> pass: solid white square removed via feathered PDF <code>/SMask</code>, plus 1st–99th percentile Auto-Enhance, sharpening, saturation lift, and antialiased rounded corners.</sub>
</p>

### Image Studio Panel, Clipboard & Keyboard Shortcuts

| Category | Capabilities |
|---|---|
| **DPI & Resolution Card** | Live native pixels, physical dimensions, effective DPI, colour-coded tier (`Low res` / `Acceptable` / `Sharp` / `Oversized`), plus 1-click **Optimize 150 DPI** when an image exceeds 300 DPI. |
| **Quick Magic** | **Auto-Enhance** (1st–99th percentile histogram auto-levels + clarity), **Remove White BG** (edge-flood or global with tolerance, edge feathering, target colour & real `/SMask`), **Greyscale**, **B&W Scan** (Sauvola adaptive threshold), and **Invert**. |
| **Tone, Clarity & Style** | Brightness, Contrast, Saturation, Exposure, Sharpness, live **Opacity (`5–100%`)**, antialiased **Corner Radius (`0–50%`, circle/oval mask at 50%)**, and vector **Border** (point width + RGB colour). |
| **Clipboard & Drag-and-Drop** | <kbd>Ctrl</kbd>+<kbd>V</kbd> pastes OS clipboard screenshots directly onto the page; <kbd>Ctrl</kbd>+<kbd>C</kbd> copies the selected image's real RGBA bitmap to paste into Outlook/Word/Slack; <kbd>Ctrl</kbd>+<kbd>D</kbd> duplicates (`+18 pt` offset); <kbd>Arrow</kbd> nudges `1 pt` (<kbd>Shift</kbd>+<kbd>Arrow</kbd> `10 pt`); drag-and-drop `PNG/JPG/WebP/TIFF/GIF/BMP/JP2` straight onto any open page. |

See [docs/editing-images.md](docs/editing-images.md) for the full technical reference and automation schema.

---

## 3. 9 Curated Viewer Themes × 7 Accent Colours — Crisp White Pages Always

Long document sessions demand comfortable viewer chrome **without corrupting the colours of the PDF pages themselves**. FerricPDF ships **9 curated viewer themes** paired with **7 WCAG AA-verified accent colours** (**63 verified combinations**) — and syncs the native Windows 11 DWM title bar automatically.

<p align="center">
  <img src="docs/images/showcase/05-themes-picker.png" alt="Live Viewer Theme and Accent Colour popover showing 5 Dark themes, 4 Light themes, 7 accent swatches with Midnight Navy and Warm Amber active, and the Pages stay white guarantee" width="100%">
  <br>
  <sub><b>Viewer Theme &amp; Accent Switcher</b> — 5 Dark themes, 4 Light themes, and 7 accents with instant live preview and the <b>Pages stay white</b> guarantee (optional Reading Colours remain separately controllable).</sub>
</p>

| Dark Themes (`5`) | Light Themes (`4`) | Accent Colours (`7` WCAG AA-Verified) |
|---|---|---|
| **Obsidian Dark** — Modern Fluent 11 deep charcoal | **Porcelain Slate** — Crisp Fluent cool porcelain | **Fluent Blue** · **Royal Indigo** |
| **Midnight Navy** — Executive deep sapphire-navy | **Classic Silver** — Colour-neutral print-proofing grey | **Emerald Teal** · **Forest Green** |
| **Graphite Pro** — Neutral studio grey (zero blue tint) | **Warm Alabaster** — Soft daytime paper-warm chrome | **Warm Amber** · **Crimson Ruby** |
| **Pure Pitch (OLED)** — True deep black focus mode | **Nordic Frost** — Cool airy mist-blue workspace | **Monochrome Slate** |
| **Warm Charcoal** — Low-blue-light espresso charcoal | | |

---

## 4. High-Fidelity Font-Matched Text Editing & Inline Format Bar

Editing existing PDF text normally fails by substituting mismatched system fonts, corrupting spacing, or mangling neighbouring glyphs. FerricPDF rewrites inline text directly in the **document's own fonts** and renders live drafts through the real PDF engine so what you see while typing matches what gets saved.

- **Measured Fidelity:** **`98.9%`** retype fidelity on the real-world `pdf.js` corpus, **`99.0%`** on generated multi-font documents, and **`100.0%`** pixel identity on every untouched pixel of the page.
- **Scanned-Word Inline Editing (`91.1%` measured):** Recognises covered OCR text layers (including Microsoft Lens and scanner PDFs) and edits the underlying scanned photo cleanly without colliding with adjacent words.
- **Live Document-Font Preview & Format Panel:** Shows the page's real active font, weight, size, colour, and alignment in the inline Format bar; forced-justified lines absorb longer edits into natural word gaps while preserving right margins; restricted documents clearly explain which permission flags forbid modification.
- **Find & Replace:** Document-wide search and inline replacement with full single-step undo/redo.

---

## 5. World-Class Offline 66-Language OCR & In-Place Scan Enhancement

Scanned contracts, receipts, and crooked multi-page invoices become razor-sharp, deskewed, searchable PDFs in one click — **100% offline** using SHA-256 verified `.rten` pure-Rust PP-OCR tensor models (zero Python runtime, zero cloud uploads).

<p align="center">
  <img src="docs/images/showcase/09-scan-enhance-ocr.png" alt="Auto-detected scan banner at top and Enhance Scanned File modal dialog showing Colour/Greyscale/B&W modes, Clean-up strength, Auto-deskew, border shadow removal, text sharpening, and despeckling" width="100%">
  <br>
  <sub><b>Auto-Detected Scan Banner &amp; Enhance Scanned File</b> — Automatically detects image-only scanned PDFs and offers 1-click deskew, copier border shadow removal, Sauvola adaptive B&amp;W, sharpening, and searchable OCR.</sub>
</p>

- **66-Language Parallel Offline OCR:** Multi-worker parallel PP-OCR engine with high-resolution **small-print footnote recovery** and multilingual script support (`cargo xtask models` fetches all SHA-256 pinned models; release bundles ship them pre-installed).
- **ABBYY-Style 2.5× Zoomed OCR Suspect Strip:** Review low-confidence OCR words rapidly at 2.5× magnified context crop and correct them inline before saving.
- **In-Place Scan Enhancement:** Auto-deskew crooked pages, strip dark scanner margins & binding shadows, sharpen text edges, despeckle dust, or convert to crisp **Sauvola adaptive B&W** while preserving existing text layers, links, and comments.
- **Unattended Batch Processing:**
  ```powershell
  ferricpdf-cli batch-scan "C:\RawScans" "C:\CleanPDFs" --deskew --bw --ocr --lang auto --json
  ```

---

## 5b. Offline Handwriting Studio & Zero-Metadata Clean Polish

FerricPDF v1.1 introduces a **100% offline pure-Rust Handwriting Studio** (zero Python, zero cloud APIs, `#![forbid(unsafe_code)]`) paired with a **Zero-Metadata Clean Polish & Export** privacy pipeline backed by a mandatory byte-level verification audit.

<p align="center">
  <img src="docs/images/showcase/12-handwriting-studio-and-polish.png" alt="Real FerricPDF engine output showing dirty shadowed yellow legal pad PDF transformed via style-matched in-place handwriting editing, ink recoloring, rule-preserving ink erasing, transparent foreground ink PNG, scalable even-odd cubic Bezier vector ink PDF, and 0-trace Clean Polish verification" width="100%">
  <br>
  <sub><b>Genuine Engine Output</b> — Rendered directly via <code>ferricpdf-cli</code>: hybrid offline TrOCR + PP-OCRv6 handwriting extraction (<b>3.20% CER</b> on real human IAM lines, <b>144/145 chars</b> on shadowed ruled pad), rule-preserving in-place handwriting edits, ink recoloring, transparent ink PNG, scalable cubic Bézier vector ink PDF, and verified <b>0-metadata / 0-EXIF / 0-marker</b> Clean Polish export.</sub>
</p>

### Offline Hybrid Handwriting Extraction (`Scan & OCR ▸ Extract handwriting`)
- **Hybrid PP-OCRv6 + TrOCR-small-handwritten Fusion:** Runs chromatic ink enhancement (boosting blue/red/green/purple ballpoint & gel pen on cream/yellow paper), descender-preserving horizontal & vertical ruled-line suppression, handwriting-tuned DBNet detection, and Needleman-Wunsch word-aligned fusion between PP-OCRv6 (exact word boxes + rock-solid numbers/currency/codes) and compact Microsoft `TrOCR-small-handwritten` (FP16 ViT encoder + INT8 KV-cached decoder, `80.5 MB` total, MIT license) — achieving **`3.20% CER`** on real human IAM handwriting on CPU.
- **Multi-Format Export & 2.5× Review:** Writes an invisible searchable PDF text layer, exports clean Markdown / plain text / JSON, extracts a **Transparent Foreground Ink PNG** (with ruled lines & paper shadows stripped), or traces ink into a **Scalable Cubic Bézier Vector Ink PDF** (half-edge outer + inner hole contours filled via PDF `f*` even-odd rule so every counter stays razor-open).

### In-Place Style-Matched Handwriting Editing & Direct Ink Studio (`Edit a PDF ▸ Edit handwriting` / `Handwriting ink studio`)
- **Ruled-Line & Lighting-Gradient Preserving Inpainting:** Fits a per-channel least-squares `PaperPlane` across uneven scanner/desk shadows, protects both rule cores and anti-aliased rule fringes, and reconstructs horizontal notebook lines & vertical margins seamlessly across erased strokes.
- **Match Writer / 7 OFL Handwriting Faces / Convert to Typed:** Harvests untouched character allographs from the same page when available, fills missing letters from 7 pinned OFL-1.1 handwriting faces (`Caveat`, `Kalam`, `Patrick Hand`, `Architects Daughter`, `Indie Flower`, `Shadows Into Light Two`, `Dancing Script`) with measured pen RGB, cross-run nib width, residual slant, crisp edge blur, and natural wrist-wave baseline flow — or converts handwritten notes to clean typed text in 1 click.
- **Direct Ink Tools (Zero OCR Required):** Box or freeform **Lasso** selection to **Lift & Move / Scale / Rotate / Duplicate** ink, **Recolor** pen ink (preserving pen pressure & ruled lines), **Thicken / Thin / Clean Smudges**, **Rule-Preserving Erase**, **Vectorize to PDF Paths**, or write directly on pages with a tapered **Freehand Pen** baked into scan paper grain.

### Zero-Metadata Clean Polish & Export (`File ▸ Clean polish & export…`)
- **Deep Privacy Sanitization:** Strips ALL `/Info` keys & suppresses `/ModDate`, recursively removes every XMP `/Metadata` stream (Catalog, Pages, XObjects, Images, Fonts), strips `/PieceInfo`, `/LastModified`, `/Thumb`, internal editor comments & marked-content tags, normalizes internal resource/font names, consolidates multi-stream `/Contents` into one compressed stream per page, losslessly strips embedded JPEG (`APP1` EXIF/XMP, `APP3..13` IPTC/Photoshop, `COM` — preserving JFIF & ICC profiles) and JP2 metadata, flattens annotations & form fields, and forces a garbage-collected single-revision full rewrite (`1 %%EOF`).
- **Optional Uniform Clean Flatten (`200 / 300 / 600 DPI`) + Mandatory Verification Receipt:** Optionally flattens every page cleanly at uniform DPI to eliminate mixed-font or compression seams, then runs an independent post-write byte audit (`verify_polished_pdf`) confirming `0 /Info`, `0 XMP`, `0 EXIF`, `0 editor markers`, and `1 %%EOF`.

---

## 6. Multi-Document & Light-Table Power Workflows

Built for reviewing multi-document packs side-by-side, searching entire project folders, and reorganizing pages effortlessly across tabs.

<p align="center">
  <img src="docs/images/showcase/06-split-view.png" alt="Horizontal Dual-Pane Split View displaying independent page navigation, zoom, scroll sync, swap, and pop-out controls on the right pane" width="100%">
  <br>
  <sub><b>Dual-Pane Split View (<kbd>Ctrl</kbd>+<kbd>\</kbd>)</b> — Compare clauses, appendices, or two different open PDFs side-by-side (horizontal or vertical) with optional scroll sync, swap, or 1-click <b>Open in New Window</b>.</sub>
</p>

<table>
<tr>
<td width="50%" valign="top">
  <img src="docs/images/showcase/07-folder-search.png" alt="3-Scope Cross-Folder Search Inspector panel showing This file, Open tabs, and recursive Folder search scopes" width="100%">
  <br>
  <sub><b>3-Scope Search</b> — Switch seamlessly between <b>This file</b>, <b>Open tabs</b>, and multi-threaded recursive <b>Folder</b> search with whole-word and case-sensitive filters.</sub>
</td>
<td width="50%" valign="top">
  <img src="docs/images/showcase/08-pages-lighttable.png" alt="Light-Table Pages Inspector panel in Graphite Pro + Warm Amber showing 100% thumbnail zoom slider and crisp previews of all 3 pages" width="100%">
  <br>
  <sub><b>Light-Table Pages Panel</b> — Live thumbnail zoom slider (<code>50–150%</code>), drag-and-drop page reordering <b>within or across tabs</b>, and 1-click <b>Extract to Desktop</b>.</sub>
</td>
</tr>
</table>

- **Keyboard & Workspace Flow:** <kbd>Ctrl</kbd>+<kbd>\</kbd> toggles Split View; <kbd>Ctrl</kbd>+<kbd>K</kbd> opens the instant Command Palette; <kbd>Ctrl</kbd>+<kbd>F</kbd> searches the current document; panels can be docked, tabbed, split, or floated anywhere inside the window and persist across restarts.
- **Lossless Organize / Combine / Split / Extract:** Combining or extracting pages preserves bookmarks (nested automatically per source file), links, named destinations, interactive AcroForm fields, optional content layers, and file attachments — rendering pixel-identical to the originals.

---

## 7. Signing, Printing, Compression & Verified Smart Redaction

Everything needed to execute, optimize, redact, and dispatch finished PDFs without switching apps.

<table>
<tr>
<td width="50%" valign="top">
  <img src="docs/images/showcase/10-compress-email.png" alt="PDF Optimizer dialog displaying Quick Presets (Email <= 5 MB, Balanced 150 DPI, Print 300 DPI) with real-time estimated size savings from 2.1 MB down to 827.8 KB" width="100%">
  <br>
  <sub><b>PDF Optimizer Quick Presets</b> — 1-click <b>Email (≤ 5 MB)</b>, <b>Balanced (150 DPI)</b>, and <b>Print (300 DPI)</b> presets with live output size estimation and green <code>Email-ready</code> verification badge.</sub>
</td>
<td width="50%" valign="top">
  <img src="docs/images/showcase/11-smart-redaction.png" alt="Redact a PDF tool panel displaying Smart Patterns quick chips for Emails, Phones/AU, Credit Cards, ABN/ACN, Dates, and SSN/TFN alongside permanent redaction actions" width="100%">
  <br>
  <sub><b>Smart Pattern Redaction</b> — Instant 1-click PII detection across Emails, AU Phones, Luhn-validated Credit Cards, Mod-89 verified AU ABN/ACN, Dates, and SSN/TFN, followed by true structural removal.</sub>
</td>
</tr>
</table>

- **Toolbar Sign & Send Quick-Vault:** Store reusable drawn, typed, or phone-scanned handwritten signatures (up to **20 MiB / 32 MP** phone photos with ink-sensitivity background stripping) and initials, stamp auto-dated office stamps (`APPROVED`, `RECEIVED`, `DRAFT`, custom stamps), click **Flatten & Save Signed Copy** to bake all signatures/annotations/forms into static page streams, or click **Email This PDF (Outlook)** to attach directly to a new Outlook draft.
- **Reliable Native Windows Printing (<kbd>Ctrl</kbd>+<kbd>P</kbd>):** Features TrueType spooler font isolation, selective GDI transparency flattening (so transparent stamps and signatures never print as black boxes), searchable printer selector, Fit / Actual / Custom scale, N-up, Booklet, Poster, and a **Print as image** fallback for legacy drivers.
- **True Structural Redaction + Verification Receipt:** Unlike unsafe "black box" overlays, FerricPDF physically strips underlying text, vector strokes, and clipped image pixels under redaction regions and outputs a **0-residual-match Verification Receipt**. Validate any PDF from the terminal with `ferricpdf-cli audit <file.pdf>` to catch faux redactions.
- **Complete PDF Security:** Full ISO 32000 standard security handler (RC4-40/128, AES-128, AES-256, revisions 2–6, Unicode SASLprep passwords, crypt filters, attachment-only encryption) plus Metadata Sanitizer.

---

## 8. Deep Windows 11 & 64-Bit Classic Outlook Integration

Engineered specifically to eliminate the daily friction of reading and processing PDFs inside Windows 11 and 64-bit Classic Outlook:

- **Native 64-Bit COM Preview Handler (`ferricpdf-preview.dll`):**
  - Renders PDFs directly inside **Classic Outlook's Reading Pane** and **Windows File Explorer's Preview Pane** using FerricPDF's own engine, safely isolated inside `prevhost.exe` (zero `unsafe` inside the renderer/layout/cache core).
  - Features **asynchronous background page rendering** (instant scroll responsiveness), full **HiDPI crispness**, inline mini-toolbar with **Rotate 90°**, **Zoom** (`Ctrl+Scroll`, `Ctrl++`/`-`/`0`), **Find (<kbd>Ctrl</kbd>+<kbd>F</kbd>)**, **Copy text (<kbd>Ctrl</kbd>+<kbd>C</kbd>)**, and 1-click **Open in FerricPDF**.
- **Explorer Cover Thumbnails (`IThumbnailProvider`):** Displays sharp page-1 PDF cover previews directly in Windows File Explorer icon & tile views.
- **Per-User Explorer Context Menu (No Admin Required):** Registers clean HKCU right-click actions on `.pdf` files — **Combine in FerricPDF**, **Make Searchable (OCR) in FerricPDF**, and **Compress for Email in FerricPDF**.
- **Outlook Temp-Cache Save-As Safety Guard:** Detects when a PDF was opened from Outlook's ephemeral `Content.Outlook` / `OLK*` temporary attachment cache and automatically steers <kbd>Ctrl</kbd>+<kbd>S</kbd> into a safe **Save As** dialog so edits are never silently lost when Outlook purges its cache.

---

## 9. Agent-Native Control for Claude & Antigravity (Zero In-App LLM Bloat)

FerricPDF contains **zero embedded LLMs**. Instead, external AI assistants (**Claude Desktop**, **Claude Code**, **Google Antigravity**, or any MCP client) connect cleanly over two strictly opt-in interfaces:

1. **Headless Offline MCP Server (`ferricpdf-cli mcp --compact`):**
   - Communicates over `stdin`/`stdout` (opens **no network port**), terminating automatically when the client disconnects.
   - `--compact` exposes **27 high-signal tools** (25 core tools + `tool_search` and `tool_call`, including `handwriting_extract`, `handwriting_edit`, and `doc_polish`) to keep agent context lean while unlocking all **183** automation tools (including `handwriting_analyze_style`, `handwriting_ink_op`, `page_images`, `image_edit`, `image_save`, `folder_search`, `table_extract`, `ocr`, `redact`, `sign`, `forms`, `comments`, `optimize`, and `doc_combine`/`split`).
   - Supports `--root <DIR>` to strictly confine every file read, write, folder search, and GUI open path to one directory.
2. **Opt-In Live GUI Bridge (`ferricpdf --ai-bridge`):**
   - Disabled by default. When enabled via `--ai-bridge` or **Settings**, binds strictly to loopback (`127.0.0.1`) with a per-session 128-bit random auth token stored in a private control file.
   - Enables agents to call `gui_status`, `gui_open`, `gui_navigate`, `gui_screenshot`, and `gui_reload_active` to visually inspect, navigate, and live-reload documents right in your open desktop window.

### 1-Command MCP Setup & Bundled Agent Skill

```powershell
# Merge FerricPDF MCP config cleanly into Claude Desktop, Claude Code, or Antigravity
ferricpdf-cli install-mcp --target claude-desktop
ferricpdf-cli install-mcp --target claude-code
ferricpdf-cli install-mcp --target antigravity

# Confine agent file access to one working directory
ferricpdf-cli install-mcp --target antigravity --root "C:\Users\You\Documents\PDFs"

# Preview the generated JSON without modifying any file
ferricpdf-cli install-mcp --target print
```

### Offline CLI Power Commands

```powershell
# Multi-threaded recursive folder search across hundreds of PDFs
ferricpdf-cli search-folder "C:\Contracts" "indemnity" --json --max-matches 50

# Deterministic offline structured table extraction (JSON, CSV, or Markdown)
ferricpdf-cli extract-tables statement.pdf --pages 1-3 --format markdown
ferricpdf-cli extract-tables invoice.pdf --format csv > invoice.csv

# Headless Image Studio edits (remove white BG, auto-enhance, rounded corners, resize, crop)
ferricpdf-cli run --script image_cleanup.json --root "C:\Work"

# Batch deskew, adaptive B&W cleanup & offline OCR
ferricpdf-cli batch-scan "C:\RawScans" "C:\SearchablePDFs" --deskew --bw --ocr --lang auto

# Offline hybrid handwriting extraction (text/Markdown/JSON + searchable PDF + ink PNG + vector ink PDF)
ferricpdf-cli handwriting-extract notes.pdf --format markdown --out-pdf searchable.pdf --out-ink ink.png --out-vector vector.pdf

# In-place style-matched handwriting editing (preserves paper shadows & ruled lines)
ferricpdf-cli handwriting-edit notes.pdf --page 1 --rect 126,65,199,83 --text "$4,150.00" --mode match_writer --out updated.pdf

# Zero-metadata Clean Polish & Export with mandatory byte-level verification receipt
ferricpdf-cli polish updated.pdf --out clean_release.pdf --maximum --flatten-dpi 300 --json

# Audit any PDF for fake visual-only redactions
ferricpdf-cli audit redacted_release.pdf
```

See [docs/ai-connectors/README.md](docs/ai-connectors/README.md) and the bundled Agent Skill at [docs/ai-connectors/pdfcraft-agent/SKILL.md](docs/ai-connectors/pdfcraft-agent/SKILL.md) for complete setup templates and recipes.

---

## 10. Installation, 1-Click Self-Updater & Profile Sync

- **Per-User Windows Install (Zero Admin Rights):** Download **`FerricPDF-windows-x64-portable.zip`** and **`SHA256SUMS.txt`** from [GitHub Releases](https://github.com/TPZZ759/ferric-pdf/releases) and run `install-windows.ps1` (or follow our SHA-256 + Windows Defender deployment guide in [WORK-PC-SETUP.md](WORK-PC-SETUP.md)) to install `ferricpdf.exe`, `ferricpdf-cli.exe`, `ferricpdf-preview.dll`, offline OCR/font models, Start Menu shortcuts, `.pdf` file association, Explorer context menu, and Outlook/Explorer previewers cleanly into `%LOCALAPPDATA%\Programs\FerricPDF`.
- **SHA-256 Verified 1-Click Self-Updater:** Click **Help → Check for updates** (strictly on-demand — zero background checks at startup). Downloads the release zip + `SHA256SUMS.txt` from GitHub Releases, verifies every binary's SHA-256 checksum, and stages a clean in-place update.
- **Home ↔ Work Portable Profile Sync:** Open **Settings → Export Profile… / Import Profile…** to transfer your curated theme, accent colour, quick-vault signatures, custom stamps, pinned folders, panel docking layout, and preferences between machines via a single portable JSON bundle.

### Building from Source (Rust 1.95+)

```powershell
git clone https://github.com/TPZZ759/ferric-pdf.git
cd ferric-pdf

# Verify all SHA-256 asset records and fetch offline OCR + look-alike edit fonts
cargo xtask assets
cargo xtask models

# Build desktop app, CLI/MCP server, and 64-bit Windows Outlook/Explorer previewer
cargo build -j 2 --release -p pdfcraft -p pdfcraft-cli -p pdfcraft-preview

# Run the desktop workstation
cargo run --release -p pdfcraft --bin ferricpdf -- path\to\document.pdf
```

> To include optional Japanese & Arabic interface/edit fonts from upstream [`storytold/craft-fonts`](https://github.com/storytold/craft-fonts), set `CRAFT_FONTS_DIR` before building (see [WORK-PC-SETUP.md](WORK-PC-SETUP.md) for the pinned commit).

---

## 11. Architecture, Credits, License & Upstream Attribution

### Layered Cargo Workspace

The workspace preserves upstream's clean crate boundaries (`pdfcraft-*` internal package names retained for clean upstream diffing) while shipping user-facing `ferricpdf`, `ferricpdf-cli`, and `ferricpdf-preview` binaries:

| Crate / App | Responsibility |
|---|---|
| `pdfcraft-cos`, `pdfcraft-filters`, `pdfcraft-crypt` | Tolerant PDF object parsing, repair, streams/filters, RC4/AES-256 standard security, copy-on-write incremental & full writer |
| `pdfcraft-render`, `pdfcraft-fonts`, `pdfcraft-model` | High-fidelity page rendering, text extraction in reading order, font metrics & subsetting |
| `pdfcraft-edit`, `pdfcraft-content`, `pdfcraft-organize` | Font-matched inline text rewriting, Image Studio pixel/XObject/`/SMask` ops, page organize/combine/split/extract |
| `pdfcraft-ocr`, `pdfcraft-optimize`, `pdfcraft-redact`, `pdfcraft-audit` | 66-language offline PP-OCR, scan enhancement & Sauvola B&W, PDF compression presets, verified structural redaction & faux-redaction audit |
| `pdfcraft-annot`, `pdfcraft-forms`, `pdfcraft-xfa`, `pdfcraft-sign`, `pdfcraft-print` | Threaded comments, interactive AcroForms + sandboxed JS, digital signatures & visual signing, reliable Windows/cross-platform printing |
| `pdfcraft-engine`, `pdfcraft-automation`, `apps/pdfcraft-cli` (`ferricpdf-cli`) | Unified session/undo façade, 178 JSON-Schema automation tools, `table_extract`, `folder_search`, `batch-scan`, opt-in MCP server & live GUI bridge |
| `pdfcraft-ui-egui`, `apps/pdfcraft` (`ferricpdf`), `apps/pdfcraft-preview` (`ferricpdf-preview.dll`) | Cross-platform `egui`/`wgpu` workstation shell and native 64-bit Windows COM Outlook & Explorer Previewer + `IThumbnailProvider` |

### Upstream Credit & Open-Source Attribution

FerricPDF stands on the shoulders of an extraordinary clean-room open-source project:

- **Upstream Foundation:** [**PdfCraft (`storytold/pdfcraft`)**](https://github.com/storytold/pdfcraft) — created by the **ArtCraft Team and the PdfCraft open-source contributors**. Their clean-room Rust architecture, ISO 32000 object engine, `egui` workbench, corpus testing discipline, and permissive dual licensing (`MIT OR Apache-2.0`) made every workflow in FerricPDF possible.
- **Third-Party Assets, Fonts, Icons & Models:** Every bundled icon (Lucide ISC), font (OFL-1.1), OCR model (`.rten`), and screenshot in this repository is hash-verified and attributed with its author, source, and license in **[ATTRIBUTION.md](ATTRIBUTION.md)** (generated from `ATTRIBUTION.toml` and verified by `cargo xtask assets`).

### License & Trademark Notice

- **Code License:** Dual-licensed under [**MIT**](LICENSE-MIT) or [**Apache-2.0**](LICENSE-APACHE), at your option. Required upstream copyright notices are preserved in [NOTICE](NOTICE).
- **Trademarks:** All ArtCraft trademark assets from upstream have been removed from this fork in accordance with upstream's trademark terms. Adobe, Acrobat, Windows, and Outlook are trademarks of their respective owners; FerricPDF is independent and not affiliated with or endorsed by Adobe Inc., Microsoft Corp., or ArtCraft.
