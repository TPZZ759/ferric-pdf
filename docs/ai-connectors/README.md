# PdfCraft AI Connectors (Claude Desktop, Claude Code & Antigravity)

PdfCraft keeps **zero in-app LLM**. Instead, external AI assistants (Claude Desktop, Claude Code, Google Antigravity, or any MCP client) connect natively to PdfCraft over:

1. **Headless PDF MCP Server (`pdfcraft-cli mcp --compact`)** — newline-delimited JSON-RPC 2.0 over `stdin`/`stdout` (no network port opened). Gives agents full offline access to search folders, extract structured tables, inspect/OCR/redact/edit/combine/split/sign PDFs, and render bounded page previews.
2. **Opt-In Live GUI Bridge (`pdfcraft --ai-bridge`)** — loopback-only (`127.0.0.1`) authenticated TCP channel protected by a per-session 128-bit random token written to a private control file (`%LOCALAPPDATA%\PdfCraft\control.json` on Windows, `$XDG_RUNTIME_DIR/pdfcraft-control.json` on Unix). Lets the agent open files directly in your live PdfCraft window, jump to pages/panels, run commands, capture bounded screenshots, and reload edited documents immediately after `doc_save`.

## 1-Command Setup

Use `pdfcraft-cli install-mcp` to print or safely merge the `pdfcraft` MCP entry into your client config without touching existing servers:

```powershell
# Preview the config snippet without modifying any file
pdfcraft-cli install-mcp --target print

# Install into Claude Desktop (supports --dry-run)
pdfcraft-cli install-mcp --target claude-desktop

# Install into Claude Code (~/.claude.json)
pdfcraft-cli install-mcp --target claude-code

# Install into Google Antigravity (~/.gemini/antigravity/mcp_config.json)
pdfcraft-cli install-mcp --target antigravity

# Optional: confine all file operations to one folder
pdfcraft-cli install-mcp --target antigravity --root "C:\Users\You\Documents\Contracts"
```

Ready-to-copy templates are also provided in:
- [`claude-desktop-mcp.json`](./claude-desktop-mcp.json)
- [`antigravity-mcp.json`](./antigravity-mcp.json)
- Agent Skill for Antigravity & Claude: [`pdfcraft-agent/SKILL.md`](./pdfcraft-agent/SKILL.md)

## Enabling Live GUI Navigation

Nothing listens on any port unless you explicitly opt in:

- Launch PdfCraft with `pdfcraft --ai-bridge` (or toggle **Enable local AI agent bridge** in **Settings**).
- Optionally specify a custom private control file path via `pdfcraft --control <path>` and set `PDFCRAFT_CONTROL_FILE=<path>` (or pass `control_file` to any `gui_*` tool).
- When PdfCraft is not running with the bridge enabled, `gui_status` cleanly reports `running: false` while all headless PDF tools continue to work normally.

## Core MCP Tools (`--compact` mode)

In `--compact` mode, PdfCraft exposes 22 high-signal core tools plus `tool_search` and `tool_call` (which discover and invoke all 100+ PdfCraft automation tools):

| Group | Core Tools |
| --- | --- |
| **Document I/O & Editing** | `doc_open`, `doc_info`, `doc_inspect`, `doc_save`, `doc_close`, `doc_combine`, `doc_split`, `edit_undo` |
| **Search, Text & Tables** | `folder_search`, `text_extract`, `text_find`, `table_extract`, `page_render`, `render_preview` |
| **Live GUI Navigation** | `gui_status`, `gui_open`, `gui_navigate`, `gui_screenshot`, `gui_reload_active` |
| **Command & Meta Tools** | `command_list`, `command_run`, `command_batch`, `tool_search`, `tool_call` |

Additional live GUI tools available via `tool_search` / `tool_call` (or directly in full mode): `gui_command`, `gui_inspect`, `gui_click`, `gui_type`.

## CLI Power Commands

Every AI-interop workflow is also available directly from the terminal:

```powershell
# Multi-threaded recursive search across a folder of PDFs
pdfcraft-cli search-folder "C:\Invoices" "ACME Corp" --json --max-matches 50

# Deterministic offline table extraction (JSON, CSV, or Markdown)
pdfcraft-cli extract-tables invoice.pdf --pages 1-3 --format markdown
pdfcraft-cli extract-tables statement.pdf --format csv > statement.csv

# Headless batch scan enhancement + optional offline OCR
pdfcraft-cli batch-scan "C:\RawScans" "C:\CleanPDFs" --deskew --bw --ocr --lang auto
```

## Security Model

- **Opt-in only**: MCP runs only when launched by your client on stdio; the GUI bridge runs only when enabled via `--ai-bridge` / `--control` / Settings.
- **Loopback + 128-bit auth token**: Control channel binds strictly to `127.0.0.1` on an ephemeral port and rejects any unauthenticated first message. Symlinked, oversized, or group/world-readable control files are refused before connecting.
- **Directory confinement (`--root`)**: Passing `--root DIR` restricts every file read, write, folder search, and GUI open path to stay inside `DIR`.
