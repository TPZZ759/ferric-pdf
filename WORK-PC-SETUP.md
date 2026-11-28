# Windows Verified Per-User Setup Guide (`TPZZ759/ferric-pdf`)

This guide sets up **FerricPDF** on Windows 10/11 (including locked-down work PCs) with **no admin rights**, full **SHA-256 + Windows Defender integrity checks**, bundled offline **66-language OCR models & look-alike fonts**, **Image Studio**, **Windows printing**, and the native 64-bit **Outlook & File Explorer PDF Previewer + Thumbnail Provider (`ferricpdf-preview.dll`)**.

---

## Security & Supply-Chain Verification

Before trusting or running the app, you can verify:
- **Zero `unsafe` in all PDF core & UI crates:** `Cargo.toml` sets `unsafe_code = "forbid"` across all PDF parsing, rendering, image editing, OCR, redaction, automation, and UI crates. Only the Windows COM shell-extension boundary (`apps/pdfcraft-preview/src/win32.rs`) uses minimal documented Win32/COM FFI for Outlook & File Explorer preview hosting, while its PDF rendering/layout/cache core (`apps/pdfcraft-preview/src/viewer.rs`) enforces `#![forbid(unsafe_code)]`.
- **Zero background network traffic or telemetry:** Update checks (`Help -> Check for updates`) are strictly opt-in and never run on startup. The local AI bridge (`--ai-bridge` / `--control`) and MCP server (`ferricpdf-cli mcp`) are opt-in and off by default.
- **SHA-256 verified models & assets:** All 243 offline OCR/font files (`.rten` pure-Rust tensor weights + OFL fonts; no Python/pickle execution) are SHA-256 pinned in `ATTRIBUTION.toml`.
- **Corporate EDR note:** Do not use *Create PDF from Office* on strict EDR machines (`crates/platform/src/office.rs` invokes PowerShell for Office COM automation; it never runs unless you explicitly trigger that menu item).

---

## Path A: Fast Verified Install from GitHub Release (~1 minute, no Rust required)

Works on any Windows 10/11 x64 PC with PowerShell (using `gh` CLI or direct HTTPS download from [GitHub Releases](https://github.com/TPZZ759/ferric-pdf/releases)).

```powershell
$ErrorActionPreference = 'Stop'
$stage = Join-Path $env:TEMP 'ferricpdf-setup'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null

# 1. Download latest clean GitHub-Actions-built Windows release + SHA256SUMS
$base = 'https://github.com/TPZZ759/ferric-pdf/releases/latest/download'
foreach ($f in @('FerricPDF-windows-x64-portable.zip', 'SHA256SUMS.txt', 'BUILD-INFO.txt')) {
    Invoke-WebRequest -Uri "$base/$f" -OutFile (Join-Path $stage $f)
}

# 2. Verify ZIP SHA-256 before extracting
$expected = @{}
Get-Content (Join-Path $stage 'SHA256SUMS.txt') | ForEach-Object {
    if ($_ -match '^([0-9a-fA-F]{64})\s+(.+)$') {
        $expected[$Matches[2].Trim()] = $Matches[1].ToLowerInvariant()
    }
}
$zipPath = Join-Path $stage 'FerricPDF-windows-x64-portable.zip'
$actualZip = (Get-FileHash $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
if ($actualZip -ne $expected['FerricPDF-windows-x64-portable.zip']) {
    throw "ZIP SHA-256 mismatch! Expected $($expected['FerricPDF-windows-x64-portable.zip']), got $actualZip"
}
Write-Host "ZIP SHA-256 verified: $actualZip"

# 3. Extract and verify ferricpdf.exe, ferricpdf-cli.exe, and ferricpdf-preview.dll SHA-256
$extract = Join-Path $stage 'unpacked'
Expand-Archive -Path $zipPath -DestinationPath $extract -Force
foreach ($bin in @('ferricpdf.exe', 'ferricpdf-cli.exe', 'ferricpdf-preview.dll')) {
    if (-not $expected.ContainsKey($bin)) { continue }
    $actual = (Get-FileHash (Join-Path $extract $bin) -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $expected[$bin]) {
        throw "$bin SHA-256 mismatch! Expected $($expected[$bin]), got $actual"
    }
    Write-Host "$bin SHA-256 verified: $actual"
}

# 4. Run Windows Defender scan + per-user install (Start Menu + .pdf + Outlook/Explorer previewer)
& (Join-Path $extract 'install-windows.ps1')

# 5. Clean up temporary download folder
Remove-Item -Recurse -Force $stage
```

### Verify the install (smoke test)
```powershell
$dir = Join-Path $env:LOCALAPPDATA 'Programs\FerricPDF'
Get-Item "$dir\ferricpdf.exe", "$dir\ferricpdf-cli.exe", "$dir\ferricpdf-preview.dll" | Select-Object Name, Length, LastWriteTime
Write-Host "Model files:" (Get-ChildItem "$dir\models" -File).Count
& "$dir\ferricpdf-cli.exe" --version
reg.exe query "HKCU\Software\Classes\CLSID\{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}\InprocServer32" /ve
```

---

## Path B: Build Locally from Audited Source (if corporate policy blocks downloaded binaries)

Requires Git, Rust (`rustup`, stable >= 1.95), and Visual Studio C++ Build Tools.

```powershell
$ErrorActionPreference = 'Stop'
$base = Join-Path $env:USERPROFILE 'Documents\ferricpdf-src'
New-Item -ItemType Directory -Force $base | Out-Null

# 1. Clone repo + pinned craft-fonts
git clone https://github.com/TPZZ759/ferric-pdf.git (Join-Path $base 'ferric-pdf')
git clone https://github.com/storytold/craft-fonts.git (Join-Path $base 'craft-fonts')
git -C (Join-Path $base 'craft-fonts') checkout 3d9ab3a132ed0eff457e424226a435a901da30d3

Set-Location (Join-Path $base 'ferric-pdf')

# 2. Verify all asset & model SHA-256 hashes
cargo xtask assets
cargo xtask models

# 3. Build gently (-j 2 keeps the PC responsive)
$env:CARGO_INCREMENTAL = '0'
$env:CRAFT_FONTS_DIR = (Join-Path $base 'craft-fonts')
$env:PDFCRAFT_MODELS = (Join-Path $base 'ferric-pdf\assets\models')
cargo build -j 2 --release -p pdfcraft -p pdfcraft-cli -p pdfcraft-preview

# 4. Scan with Windows Defender & install per-user (no admin needed)
& .\scripts\install-windows.ps1 `
  -SourceDir (Join-Path $base 'ferric-pdf\target\release') `
  -ModelsDir (Join-Path $base 'ferric-pdf\assets\models')
```

---

## Quick Usage Notes

- **Outlook & File Explorer Previewer (`ferricpdf-preview.dll`):** Installed automatically for 64-bit Classic Outlook and File Explorer's Preview Pane (isolated inside `prevhost.exe`) plus Explorer `.pdf` Cover Thumbnails. Supports smooth scroll, `Ctrl+Scroll` zoom, Rotate 90°, `Ctrl+F` inline search, `Ctrl+C` copy, and 1-click *Open in FerricPDF*. Restart Outlook after installing. *(If a specific Classic Outlook build requires machine-wide PreviewHandlers approval, run `install-windows.ps1` once as Administrator or run the 1-line `reg add` command it prints.)*
- **Connect Claude Desktop / Claude Code / Antigravity (MCP):**
  ```powershell
  & "$env:LOCALAPPDATA\Programs\FerricPDF\ferricpdf-cli.exe" install-mcp --target claude-desktop
  & "$env:LOCALAPPDATA\Programs\FerricPDF\ferricpdf-cli.exe" install-mcp --target claude-code
  & "$env:LOCALAPPDATA\Programs\FerricPDF\ferricpdf-cli.exe" install-mcp --target antigravity
  ```
- **Uninstall cleanly:**
  ```powershell
  & .\scripts\install-windows.ps1 -Uninstall
  ```
