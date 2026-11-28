//! Windows only: embed VERSIONINFO into `pdfcraft_preview.dll` (`pdfcraft-preview.dll`),
//! matching `apps/pdfcraft-cli/build.rs`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=PDFCRAFT_REQUIRE_WINRES");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rerun-if-changed=exports.def");
        println!("cargo:rerun-if-env-changed=CARGO_MANIFEST_DIR");
        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        let src_def = std::path::Path::new(&manifest_dir).join("exports.def");
        let def = match std::env::var("OUT_DIR") {
            Ok(out_dir) => {
                let staged = std::path::Path::new(&out_dir).join("exports.def");
                if std::fs::copy(&src_def, &staged).is_ok() { staged } else { src_def }
            }
            Err(_) => src_def,
        };
        println!("cargo:rustc-cdylib-link-arg=/DEF:{}", def.display());
    }
    let mut res = winresource::WindowsResource::new();
    res.set("ProductName", "FerricPDF")
        .set("FileDescription", "FerricPDF Preview Handler & Thumbnail Provider (Outlook & File Explorer)")
        .set("LegalCopyright", "Copyright (c) FerricPDF & PdfCraft contributors. MIT OR Apache-2.0.")
        .set("OriginalFilename", "ferricpdf-preview.dll")
        .set("InternalName", "ferricpdf-preview");
    if let Err(e) = res.compile() {
        if std::env::var_os("PDFCRAFT_REQUIRE_WINRES").is_some() {
            println!("cargo::error=embedding Windows resources failed: {e}");
            return;
        }
        println!("cargo:warning=pdfcraft-preview.dll built without version resources: {e}");
    }
}
