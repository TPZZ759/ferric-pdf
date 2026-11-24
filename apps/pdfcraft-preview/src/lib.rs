//! PdfCraft Windows COM PDF Preview Handler & Thumbnail Provider (`pdfcraft-preview.dll`).
//!
//! Renders PDF attachments directly inside 64-bit Classic Outlook and Windows File Explorer's
//! Preview Pane, and provides PDF page-1 cover thumbnails via `IThumbnailProvider`, powered by
//! `pdfcraft-render` with zero dependency on Edge or Adobe Acrobat.
//!
//! All PDF loading, async background rendering, page layout, HiDPI metrics, rotation, inline text
//! search, thumbnail rendering, and bounded caching live in [`viewer`], which enforces
//! `#![forbid(unsafe_code)]`. Only [`win32`] (`#[cfg(windows)]`) touches the Win32 COM / GDI ABI
//! boundary, with every `unsafe` block documented and every entry point guarded against unwinding.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![deny(unsafe_code)]

pub mod viewer;

#[cfg(windows)]
pub mod win32;

/// Canonical COM CLSID for `PdfCraft PDF Previewer` (`{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}`).
///
/// Must match `scripts/install-windows.ps1`.
pub const CLSID_STR: &str = "{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}";

/// Canonical COM CLSID for `PdfCraft PDF Thumbnail Provider` (`{A8F3D4B1-9E2C-4A7F-8B51-3E6D4C2A9F10}`).
///
/// Must match `scripts/install-windows.ps1`.
pub const THUMBNAIL_CLSID_STR: &str = "{A8F3D4B1-9E2C-4A7F-8B51-3E6D4C2A9F10}";

/// Serializes tests that touch global COM lifecycle / worker-thread counters (`DllCanUnloadNow`).
#[cfg(test)]
pub(crate) static COM_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
