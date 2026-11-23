# Work PC Setup Guide (`TPZZ759/rust-pdf-editor`)

This guide sets up **PdfCraft (dev)** on a Windows 10/11 work PC with **no admin rights**, full **integrity / malware checks**, bundled offline **OCR models & look-alike fonts**, **photo signatures**, **Windows printing**, and our **native 64-bit Outlook & File Explorer PDF Previewer (`pdfcraft-preview.dll`)**.

> **For Claude on the work PC:** Follow **Path A** first (downloads the clean Microsoft-hosted GitHub Actions build and verifies SHA-256 + Windows Defender). If corporate policy blocks downloaded unsigned `.exe`/`.dll` files or no release is published yet, fall back to **Path B** (compiles directly from audited source on the work PC).

---

## Security & Supply-Chain Verification

Before trusting or running the app, verify:
- **Zero `unsafe` in all PDF core crates:** `Cargo.toml` sets `unsafe_code = "forbid"` (0 `unsafe` blocks in all PDF parsing, rendering, editing, OCR, and UI crates). Only the Windows COM shell-extension boundary (`apps/pdfcraft-preview/src/win32.rs`) uses minimal documented Win32/COM FFI for Outlook & File Explorer preview hosting, while its entire PDF rendering/layout/cache core (`apps/pdfcraft-preview/src/viewer.rs`) enforces `#![forbid(unsafe_code)]`.
- **No background network traffic or telemetry:** The only outbound HTTP code (`apps/pdfcraft/src/updates.rs`) runs only when you manually click *Help -> Check for updates*. Control channel (`--control`) and MCP (`pdfcraft-cli mcp`) are off by default.
- **SHA-256 verified models & assets:** All 243 OCR/font model files (`.rten` pure-Rust tensor weights + OFL fonts; no Python/pickle execution) are SHA-256 pinned in `ATTRIBUTION.toml`.
- **Corporate EDR note:** Do not use *Create PDF from Office* on strict EDR machines (`crates/platform/src/office.rs` invokes `powershell -ExecutionPolicy Bypass` for Office COM automation; it never runs unless you explicitly invoke that feature).

---

## Path A: Fast Verified Install from GitHub Release (~1 minute, no Rust required)

Requires `gh` CLI signed into GitHub account `TPZZ759` (with access to private repo `TPZZ759/rust-pdf-editor`).

```powershell
$ErrorActionPreference = 'Stop'
$stage = Join-Path $env:TEMP 'pdfcraft-work-setup'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null

# 1. Download latest clean GitHub-Actions-built Windows release + SHA256SUMS
gh release download --repo TPZZ759/rust-pdf-editor `
  --pattern "PdfCraft-windows-x64-portable.zip" `
  --pattern "SHA256SUMS.txt" `
  --pattern "BUILD-INFO.txt" `
  --dir $stage

# 2. Verify ZIP SHA-256 before extracting
$expected = @{}
Get-Content (Join-Path $stage 'SHA256SUMS.txt') | ForEach-Object {
    if ($_ -match '^([0-9a-fA-F]{64})\s+(.+)$') {
        $expected[$Matches[2].Trim()] = $Matches[1].ToLowerInvariant()
    }
}
$zipPath = Join-Path $stage 'PdfCraft-windows-x64-portable.zip'
$actualZip = (Get-FileHash $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
if ($actualZip -ne $expected['PdfCraft-windows-x64-portable.zip']) {
    throw "ZIP SHA-256 mismatch! Expected $($expected['PdfCraft-windows-x64-portable.zip']), got $actualZip"
}
Write-Host "ZIP SHA-256 verified: $actualZip"

# 3. Extract and verify pdfcraft.exe, pdfcraft-cli.exe, and pdfcraft-preview.dll SHA-256
$extract = Join-Path $stage 'unpacked'
Expand-Archive -Path $zipPath -DestinationPath $extract -Force
foreach ($bin in @('pdfcraft.exe', 'pdfcraft-cli.exe', 'pdfcraft-preview.dll')) {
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
$dir = Join-Path $env:LOCALAPPDATA 'Programs\PdfCraftDev'
Get-Item "$dir\pdfcraft.exe", "$dir\pdfcraft-cli.exe", "$dir\pdfcraft-preview.dll" | Select-Object Name, Length, LastWriteTime
Write-Host "Model files:" (Get-ChildItem "$dir\models" -File).Count
$help = & "$dir\pdfcraft-cli.exe" --help
$help | Select-Object -First 5
reg.exe query "HKCU\Software\Classes\CLSID\{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}\InprocServer32" /ve
```

---

## Path B: Build Locally from Audited Source (if corporate policy blocks downloaded binaries)

Requires Git, Rust (`rustup`, stable >= 1.95), and Visual Studio C++ Build Tools.

```powershell
$ErrorActionPreference = 'Stop'
$base = Join-Path $env:USERPROFILE 'Documents\pdfcraft-src'
New-Item -ItemType Directory -Force $base | Out-Null

# 1. Clone private repo + pinned craft-fonts
git clone https://github.com/TPZZ759/rust-pdf-editor.git (Join-Path $base 'rust-pdf-editor')
git clone https://github.com/storytold/craft-fonts.git (Join-Path $base 'craft-fonts')
git -C (Join-Path $base 'craft-fonts') checkout 3d9ab3a132ed0eff457e424226a435a901da30d3

Set-Location (Join-Path $base 'rust-pdf-editor')

# 2. Verify all asset & model SHA-256 hashes
cargo xtask assets
cargo xtask models

# 3. Build gently (-j 2 keeps the work PC responsive)
$env:CARGO_INCREMENTAL = '0'
$env:CRAFT_FONTS_DIR = (Join-Path $base 'craft-fonts')
$env:PDFCRAFT_MODELS = (Join-Path $base 'rust-pdf-editor\assets\models')
cargo build -j 2 --release -p pdfcraft -p pdfcraft-cli -p pdfcraft-preview

# 4. Scan with Windows Defender & install per-user (no admin needed)
& .\scripts\install-windows.ps1 `
  -SourceDir (Join-Path $base 'rust-pdf-editor\target\release') `
  -ModelsDir (Join-Path $base 'rust-pdf-editor\assets\models')
```

---

## Quick Usage Notes: Outlook Previewer, Photo Signatures & Printing

- **Outlook & File Explorer PDF Previewer (`pdfcraft-preview.dll`):** Installed automatically for 64-bit Classic Outlook and File Explorer's Preview Pane (powered by PdfCraft's own renderer, isolated inside `prevhost.exe`). Supports mouse-wheel scroll, scrollbar drag, `PgUp`/`PgDn`/`Home`/`End`, and **`Ctrl+Scroll`** (`Ctrl++`/`Ctrl+-`/`Ctrl+0`) to zoom. Restart Outlook after installing. *(If a specific Classic Outlook build requires machine-wide PreviewHandlers approval, run `install-windows.ps1` once as Administrator or run the 1-line `reg add` command it prints.)*
- **Photo of a handwritten signature on paper:** Open **Fill & Sign -> Sign -> Scan**, pick your PNG/JPEG phone photo (up to **20 MiB** / 32 MP), adjust the crop frame and **Ink sensitivity** slider to strip paper/shadows into transparent ink, then save & place.
- **Pre-cropped signature PNG/JPEG:** Open **Fill & Sign -> Sign -> Image** (up to 4 MiB, transparency preserved).
- **Printing (`Ctrl+P`):** Supports native Windows printers, Fit / Actual size / Custom scale, Multiple pages per sheet, Booklet, and Poster. If a particular GDI printer driver has trouble with transparent overlays or signatures, enable **Print as image** in the Print dialog as a reliable fallback.
- **Set as default PDF viewer (optional):** Windows *Settings -> Apps -> Default apps -> `.pdf` -> PdfCraft (dev)*.
