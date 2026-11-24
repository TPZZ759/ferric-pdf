//! Transparency detection and raster-fallback guards for Windows GDI (v3) printers.
//!
//! Signed and edited PDFs frequently contain transparent photo signatures (PNG/alpha `/SMask`
//! images), semi-transparent highlight/markup overlays (`/ca` or `/CA` < 1.0), or non-Normal blend
//! modes (`/BM /Multiply`). Windows' XPS-to-GDI bridge used by legacy v3 printer drivers can render
//! these as solid black boxes, dark halos, or dropped signatures.
//!
//! This module inspects pages (including Form XObjects and printable annotation appearances) so
//! callers can selectively raster-flatten affected sheets before spooling while leaving pure vector
//! pages sharp.

use std::collections::HashSet;

use pdfcraft_cos::{Dict, Document, ObjRef, Object};

/// Maximum depth when recursing into nested Form XObjects or Patterns.
const MAX_RESOURCE_DEPTH: usize = 16;

/// Maximum raster pixels per side for Windows Direct2D/GDI print bitmap safety.
pub const MAX_SAFE_RASTER_EDGE_PX: f64 = 16_000.0;

/// Maximum total raster megapixels per sheet for Windows spooler safety (~80 MP).
pub const MAX_SAFE_RASTER_PIXELS: f64 = 80_000_000.0;

/// Why a page requires transparency flattening on GDI (v3) drivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransparencyReason {
    /// An Image XObject carries a soft mask (`/SMask` stream) — e.g. transparent PNG photo signatures.
    SoftMaskImage,
    /// An Image XObject carries inline alpha channel data (`/SMaskInData > 0`).
    SoftMaskInData,
    /// An `/ExtGState` sets a soft mask dictionary (`/SMask << ... >>`).
    SoftMaskGraphicsState,
    /// An `/ExtGState` sets stroke or fill opacity (`/CA` or `/ca`) below `1.0`.
    AlphaBelowOne,
    /// An `/ExtGState` selects a blend mode (`/BM`) other than `/Normal` or `/Compatible`.
    BlendMode,
}

/// Transparency audit for a single page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageTransparency {
    /// 0-based page index.
    pub page: usize,
    /// Whether the page actively paints transparent content (excluding inert transparency groups).
    pub uses_transparency: bool,
    /// Whether an image with an alpha soft mask (such as a photo signature or transparent stamp) was found.
    pub has_alpha_image: bool,
    /// Distinct transparency features detected on this page.
    pub reasons: Vec<TransparencyReason>,
}

/// Decision produced by [`should_raster_fallback_for_printer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RasterFallbackDecision {
    /// Whether the caller should rasterize / flatten transparent sheets before spooling.
    pub rasterize: bool,
    /// 0-based page indices from the requested set that contain transparency.
    pub transparent_pages: Vec<usize>,
    /// Whether the target printer appears to be a physical/GDI queue rather than a known XPS/PDF virtual printer.
    pub suspected_gdi_driver: bool,
    /// Human-readable diagnostic summary of why the decision was made.
    pub reason: &'static str,
}

fn push_reason(report: &mut PageTransparency, reason: TransparencyReason) {
    report.uses_transparency = true;
    if matches!(reason, TransparencyReason::SoftMaskImage | TransparencyReason::SoftMaskInData) {
        report.has_alpha_image = true;
    }
    if !report.reasons.contains(&reason) {
        report.reasons.push(reason);
    }
}

fn inherited_resources(doc: &Document, page_dict: &Dict) -> Dict {
    if let Some(res) = page_dict.get(b"Resources").and_then(|r| doc.resolve(r).as_dict().cloned()) {
        return res;
    }
    let mut parent = page_dict.reference(b"Parent");
    for _ in 0..64 {
        let Some(p_ref) = parent else { break };
        let Some(p_dict) = doc.get(p_ref).as_dict().cloned() else { break };
        if let Some(res) = p_dict.get(b"Resources").and_then(|r| doc.resolve(r).as_dict().cloned()) {
            return res;
        }
        parent = p_dict.reference(b"Parent");
    }
    Dict::new()
}

fn is_normal_blend_mode(doc: &Document, obj: &Object) -> bool {
    let resolved = doc.resolve(obj);
    match resolved.as_ref() {
        Object::Name(n) => matches!(n.as_slice(), b"Normal" | b"Compatible"),
        Object::Array(arr) => arr.iter().all(|item| matches!(doc.resolve(item).as_name(), Some(b"Normal" | b"Compatible"))),
        _ => true,
    }
}

fn inspect_extgstate(doc: &Document, gs: &Dict, report: &mut PageTransparency) {
    for key in [&b"CA"[..], b"ca"] {
        if let Some(alpha) = gs.get(key).and_then(|v| doc.resolve(v).as_f64())
            && alpha.is_finite()
            && alpha < 0.9999
        {
            push_reason(report, TransparencyReason::AlphaBelowOne);
        }
    }
    if let Some(bm) = gs.get(b"BM")
        && !is_normal_blend_mode(doc, bm)
    {
        push_reason(report, TransparencyReason::BlendMode);
    }
    if let Some(smask) = gs.get(b"SMask")
        && doc.resolve(smask).as_dict().is_some()
    {
        push_reason(report, TransparencyReason::SoftMaskGraphicsState);
    }
}

fn inspect_resources(doc: &Document, res: &Dict, depth: usize, seen: &mut HashSet<ObjRef>, report: &mut PageTransparency) {
    if depth > MAX_RESOURCE_DEPTH {
        return;
    }

    if let Some(gs_dict) = res.get(b"ExtGState").and_then(|o| doc.resolve(o).as_dict().cloned()) {
        for (_, val) in gs_dict.iter() {
            if let Some(gs) = doc.resolve(val).as_dict() {
                inspect_extgstate(doc, gs, report);
            }
        }
    }

    if let Some(xobjects) = res.get(b"XObject").and_then(|o| doc.resolve(o).as_dict().cloned()) {
        for (_, val) in xobjects.iter() {
            if let Some(r) = val.as_ref()
                && !seen.insert(r)
            {
                continue;
            }
            let obj = doc.resolve(val);
            let Object::Stream(stream) = obj.as_ref() else { continue };
            match stream.dict.name(b"Subtype") {
                Some(b"Image") => {
                    if let Some(smask) = stream.dict.get(b"SMask")
                        && matches!(doc.resolve(smask).as_ref(), Object::Stream(_))
                    {
                        push_reason(report, TransparencyReason::SoftMaskImage);
                    }
                    if stream.dict.get(b"SMaskInData").and_then(|v| doc.resolve(v).as_int()).is_some_and(|v| v > 0) {
                        push_reason(report, TransparencyReason::SoftMaskInData);
                    }
                }
                Some(b"Form") => {
                    // A bare `/Group << /S /Transparency >>` on its own does not paint transparently
                    // (Word/Office emits one on every opaque page); only inspect the form's actual resources.
                    if let Some(inner_res) = stream.dict.get(b"Resources").and_then(|r| doc.resolve(r).as_dict().cloned()) {
                        inspect_resources(doc, &inner_res, depth + 1, seen, report);
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(patterns) = res.get(b"Pattern").and_then(|o| doc.resolve(o).as_dict().cloned()) {
        for (_, val) in patterns.iter() {
            if let Some(r) = val.as_ref()
                && !seen.insert(r)
            {
                continue;
            }
            if let Object::Stream(stream) = doc.resolve(val).as_ref()
                && let Some(inner_res) = stream.dict.get(b"Resources").and_then(|r| doc.resolve(r).as_dict().cloned())
            {
                inspect_resources(doc, &inner_res, depth + 1, seen, report);
            }
        }
    }
}

fn inspect_annotation_appearances(doc: &Document, page_dict: &Dict, seen: &mut HashSet<ObjRef>, report: &mut PageTransparency) {
    const HIDDEN: i64 = 2;
    const PRINT: i64 = 4;
    let annots = page_dict.get(b"Annots").and_then(|a| doc.resolve(a).as_array().cloned()).unwrap_or_default();
    for annot_obj in annots {
        let Some(annot) = doc.resolve(&annot_obj).as_dict().cloned() else { continue };
        let flags = annot.get(b"F").and_then(|f| doc.resolve(f).as_int()).unwrap_or(0);
        if flags & PRINT == 0 || flags & HIDDEN != 0 {
            continue;
        }
        // Check annotation constant opacity (`/CA < 1.0`) commonly set on highlights and stamps.
        if let Some(ca) = annot.get(b"CA").and_then(|v| doc.resolve(v).as_f64())
            && ca.is_finite()
            && ca < 0.9999
        {
            push_reason(report, TransparencyReason::AlphaBelowOne);
        }
        let Some(ap_dict) = annot.get(b"AP").and_then(|o| doc.resolve(o).as_dict().cloned()) else { continue };
        let Some(normal) = ap_dict.get(b"N") else { continue };
        let normal_stream = match doc.resolve(normal).as_ref() {
            Object::Stream(_) => Some(normal.clone()),
            Object::Dict(states) => annot.name(b"AS").and_then(|state| states.get(state).cloned()),
            _ => None,
        };
        if let Some(stream_obj) = normal_stream {
            if let Some(r) = stream_obj.as_ref()
                && !seen.insert(r)
            {
                continue;
            }
            if let Object::Stream(stream) = doc.resolve(&stream_obj).as_ref()
                && let Some(inner_res) = stream.dict.get(b"Resources").and_then(|r| doc.resolve(r).as_dict().cloned())
            {
                inspect_resources(doc, &inner_res, 1, seen, report);
            }
        }
    }
}

/// Inspect a single page dictionary for real transparency usage.
///
/// Unlike strict PDF/A checks, a bare `/Group << /S /Transparency >>` with only opaque content
/// returns `false`, avoiding needless rasterization of ordinary office documents.
pub fn page_uses_transparency(doc: &Document, page_dict: &Dict) -> bool {
    let mut report = PageTransparency::default();
    let mut seen = HashSet::new();
    let res = inherited_resources(doc, page_dict);
    inspect_resources(doc, &res, 0, &mut seen, &mut report);
    inspect_annotation_appearances(doc, page_dict, &mut seen, &mut report);
    report.uses_transparency
}

/// Detailed transparency audit for 0-based page `page`.
pub fn inspect_page_transparency(doc: &Document, page: usize) -> PageTransparency {
    let mut report = PageTransparency { page, ..PageTransparency::default() };
    let pages = pdfcraft_model::pages(doc);
    let Some(p) = pages.get(page) else { return report };
    let mut seen = HashSet::new();
    let res = inherited_resources(doc, &p.dict);
    inspect_resources(doc, &res, 0, &mut seen, &mut report);
    inspect_annotation_appearances(doc, &p.dict, &mut seen, &mut report);
    report
}

/// Audit transparency across the given 0-based `pages` (empty = all pages).
pub fn inspect_transparency(doc: &Document, pages: &[usize]) -> Vec<PageTransparency> {
    let total = pdfcraft_model::pages(doc).len();
    let indices: Vec<usize> = if pages.is_empty() { (0..total).collect() } else { pages.iter().copied().filter(|&p| p < total).collect() };
    indices.into_iter().map(|p| inspect_page_transparency(doc, p)).collect()
}

/// Return the 0-based page indices among `pages` (empty = all) that paint transparent overlays or
/// alpha-masked images (such as photo signatures) and should be flattened for GDI v3 printers.
pub fn pages_needing_raster_fallback(doc: &Document, pages: &[usize]) -> Vec<usize> {
    inspect_transparency(doc, pages).into_iter().filter(|r| r.uses_transparency).map(|r| r.page).collect()
}

/// Heuristic identifying known virtual XPS/PDF printers whose vector transparency path is native
/// and does not go through Windows' XPS-to-GDI v3 conversion.
pub fn is_likely_xps_virtual_printer(printer_name: &str) -> bool {
    let lower = printer_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    const VIRTUAL_MARKERS: [&str; 7] =
        ["microsoft print to pdf", "microsoft xps document writer", "save as pdf", "adobe pdf", "pdfcreator", "foxit pdf", "onenote"];
    VIRTUAL_MARKERS.iter().any(|m| lower.contains(m))
}

/// Determine whether a print job should fall back to raster flattening to avoid garbled output or
/// black boxes around transparent overlays / photo signatures on Windows GDI printers.
pub fn should_raster_fallback_for_printer(doc: &Document, pages: &[usize], printer_name: Option<&str>, force_raster: bool) -> RasterFallbackDecision {
    let transparent_pages = pages_needing_raster_fallback(doc, pages);
    if force_raster {
        return RasterFallbackDecision {
            rasterize: true,
            transparent_pages,
            suspected_gdi_driver: printer_name.is_some_and(|p| !is_likely_xps_virtual_printer(p)),
            reason: "explicit print-as-image requested",
        };
    }
    if transparent_pages.is_empty() {
        return RasterFallbackDecision {
            rasterize: false,
            transparent_pages,
            suspected_gdi_driver: false,
            reason: "no transparent overlays or alpha images detected",
        };
    }
    let suspected_gdi = match printer_name {
        Some(name) => !is_likely_xps_virtual_printer(name),
        None => cfg!(windows),
    };
    if suspected_gdi {
        RasterFallbackDecision {
            rasterize: true,
            transparent_pages,
            suspected_gdi_driver: true,
            reason: "transparent overlays or photo signatures detected on likely GDI printer",
        }
    } else {
        RasterFallbackDecision {
            rasterize: false,
            transparent_pages,
            suspected_gdi_driver: false,
            reason: "virtual XPS/PDF printer handles native vector transparency",
        }
    }
}

/// Clamp `requested_dpi` so rasterizing a sheet of `sheet_size_pt` (width, height in points) stays
/// within Windows Direct2D/GDI bitmap edge (`16,000 px`) and area (`80 MP`) safety bounds.
pub fn safe_raster_dpi(sheet_size_pt: (f64, f64), requested_dpi: f64) -> f64 {
    let dpi = if requested_dpi.is_finite() && requested_dpi > 0.0 { requested_dpi.clamp(72.0, 600.0) } else { 300.0 };
    let (w_pt, h_pt) = sheet_size_pt;
    if !(w_pt.is_finite() && h_pt.is_finite() && w_pt > 0.0 && h_pt > 0.0) {
        return dpi;
    }
    let (w_in, h_in) = (w_pt / 72.0, h_pt / 72.0);
    let max_edge_dpi = (MAX_SAFE_RASTER_EDGE_PX / w_in).min(MAX_SAFE_RASTER_EDGE_PX / h_in);
    let max_area_dpi = (MAX_SAFE_RASTER_PIXELS / (w_in * h_in)).sqrt();
    dpi.min(max_edge_dpi).min(max_area_dpi).max(36.0)
}
