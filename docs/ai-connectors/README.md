# FerricPDF AI Connectors (Claude Desktop, Claude Code & Antigravity)

FerricPDF keeps **zero in-app LLM**. Instead, external AI assistants (Claude Desktop, Claude Code, Google Antigravity, or any MCP client) connect natively to FerricPDF over:

1. **Headless PDF MCP Server (`ferricpdf-cli mcp --compact`)** — newline-delimited JSON-RPC 2.0 over `stdin`/`stdout` (no network port opened). Gives agents full offline access to search folders, extract structured tables, inspect/OCR/redact/edit/combine/split/sign PDFs, run Image Studio operations, and render bounded page previews.
2. **Opt-In Live GUI Bridge (`ferricpdf --ai-bridge`)** — loopback-only (`127.0.0.1`) authenticated TCP channel protected by a per-session 128-bit random token written to a private control file (`%LOCALAPPDATA%\FerricPDF\control.json` on Windows, `$XDG_RUNTIME_DIR/ferricpdf-control.json` on Unix). Lets the agent open files directly in your live FerricPDF window, jump to pages/panels, run commands, capture bounded screenshots, and reload edited documents immediately after `doc_save`.

## 1-Command Setup

Use `ferricpdf-cli install-mcp` to print or safely merge the `ferricpdf` MCP entry into your client config without touching existing servers:

```powershell
# Preview the config snippet without modifying any file
ferricpdf-cli install-mcp --target print

# Install into Claude Desktop (supports --dry-run)
ferricpdf-cli install-mcp --target claude-desktop

# Install into Claude Code (~/.claude.json)
ferricpdf-cli install-mcp --target claude-code

# Install into Google Antigravity (~/.gemini/antigravity/mcp_config.json)
ferricpdf-cli install-mcp --target antigravity

# Optional: confine all file operations to one folder
ferricpdf-cli install-mcp --target antigravity --root "C:\Users\You\Documents\Contracts"
```

Ready-to-copy templates are also provided in:
- [`claude-desktop-mcp.json`](./claude-desktop-mcp.json)
- [`antigravity-mcp.json`](./antigravity-mcp.json)
- Agent Skill for Antigravity & Claude: [`pdfcraft-agent/SKILL.md`](./pdfcraft-agent/SKILL.md)

## Enabling Live GUI Navigation

Nothing listens on any port unless you explicitly opt in:

- Launch FerricPDF with `ferricpdf --ai-bridge` (or toggle **Enable local AI agent bridge** in **Settings**).
- Optionally specify a custom private control file path via `ferricpdf --control <path>` and set `PDFCRAFT_CONTROL_FILE=<path>` (or pass `control_file` to any `gui_*` tool).
- When FerricPDF is not running with the bridge enabled, `gui_status` cleanly reports `running: false` while all headless PDF tools continue to work normally.

## Core MCP Tools (`--compact` mode)

In `--compact` mode, FerricPDF exposes 22 high-signal core tools plus `tool_search` and `tool_call` (which discover and invoke all 178 FerricPDF automation tools):

| Group | Core Tools |
| --- | --- |
| **Document I/O & Editing** | `doc_open`, `doc_info`, `doc_inspect`, `doc_save`, `doc_close`, `doc_combine`, `doc_split`, `edit_undo` |
| **Search, Text & Tables** | `folder_search`, `text_extract`, `text_find`, `table_extract`, `page_render`, `render_preview` |
| **Live GUI Navigation** | `gui_status`, `gui_open`, `gui_navigate`, `gui_screenshot`, `gui_reload_active` |
| **Command & Meta Tools** | `command_list`, `command_run`, `command_batch`, `tool_search`, `tool_call` |

Additional live GUI & Image Studio tools available via `tool_search` / `tool_call` (or directly in full mode): `page_images`, `image_edit`, `image_save`, `gui_command`, `gui_inspect`, `gui_click`, `gui_type`.

## CLI Power Commands

Every AI-interop workflow is also available directly from the terminal:

```powershell
# Multi-threaded recursive search across a folder of PDFs
ferricpdf-cli search-folder "C:\Invoices" "ACME Corp" --json --max-matches 50

# Deterministic offline table extraction (JSON, CSV, or Markdown)
ferricpdf-cli extract-tables invoice.pdf --pages 1-3 --format markdown
ferricpdf-cli extract-tables statement.pdf --format csv > statement.csv

# Headless batch scan enhancement + optional offline OCR
ferricpdf-cli batch-scan "C:\RawScans" "C:\CleanPDFs" --deskew --bw --ocr --lang auto
```

## Security Model

- **Opt-in only**: MCP runs only when launched by your client on stdio; the GUI bridge runs only when enabled via `--ai-bridge` / `--control` / Settings.
- **Loopback + 128-bit auth token**: Control channel binds strictly to `127.0.0.1` on an ephemeral port and rejects any unauthenticated first message. Symlinked, oversized, or group/world-readable control files are refused before connecting.
- **Directory confinement (`--root`)**: Passing `--root DIR` restricts every file read, write, folder search, and GUI open path to stay inside `DIR`.
