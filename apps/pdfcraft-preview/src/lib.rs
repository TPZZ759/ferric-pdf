//! PdfCraft Windows COM PDF Preview Handler (`pdfcraft-preview.dll`).
//!
//! Renders PDF attachments directly inside 64-bit Classic Outlook and Windows File Explorer's
//! Preview Pane using `pdfcraft-render`, with zero dependency on Edge or Adobe Acrobat.
//!
//! All PDF loading, page layout, scrolling, zooming, pixel conversion and bounded caching live in
//! [`viewer`], which enforces `#![forbid(unsafe_code)]`. Only [`win32`] (`#[cfg(windows)]`)
//! touches the Win32 COM / GDI ABI boundary, with every `unsafe` block documented and every entry
//! point guarded against unwinding.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![deny(unsafe_code)]

pub mod viewer;

#[cfg(windows)]
pub mod win32;

/// Canonical COM CLSID for `PdfCraft PDF Previewer` (`{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}`).
///
/// Must match `scripts/install-windows.ps1`.
pub const CLSID_STR: &str = "{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}";
