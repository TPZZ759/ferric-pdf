//! Zero-Metadata Clean Polish & Document Export (engine façade).
//!
//! Combines deep COS/XMP/EXIF/editor-marker sanitization (`pdfcraft_redact::polish`), optional
//! uniform page-flattening at a chosen DPI (eliminating any visual, font, or compression seams
//! between original and edited content), garbage-collected single-revision serialization with
//! zero `/Info` and zero `/ModDate`, and mandatory post-write byte-level verification
//! ([`PolishAudit`]).

use std::sync::Arc;

use pdfcraft_cos::{Dict, Document as CosDoc, Object, SaveOptions, Stream, write_full};
use pdfcraft_render::{PageRenderer, RenderConfig, RenderRequest};

pub use pdfcraft_redact::{PolishAudit, PolishOptions, PolishReport, verify_polished_pdf};

use crate::{DocId, EditError, Session};

/// Settings for [`Session::polish_bytes`] and [`polish_pdf_bytes`].
#[derive(Clone, Debug, PartialEq)]
pub struct PolishSettings {
    /// Core zero-metadata sanitization & marker-stripping flags.
    pub options: PolishOptions,
    /// Optional uniform print/scan flatten DPI (e.g. `Some(200.0)` or `Some(300.0)`).
    /// When set, every page is rasterized uniformly into a clean single-image page so zero font,
    /// overlay, or mixed-compression seams exist anywhere in the output PDF.
    pub uniform_flatten_dpi: Option<f32>,
    /// JPEG quality (`75..=98`, default `92`) used when `uniform_flatten_dpi` is `Some`.
    pub flatten_jpeg_quality: u8,
}

impl Default for PolishSettings {
    fn default() -> Self {
        Self { options: PolishOptions::default(), uniform_flatten_dpi: None, flatten_jpeg_quality: 92 }
    }
}

impl PolishSettings {
    /// Strictest profile: strips all metadata, editor markers, EXIF, hidden text, bookmarks,
    /// forms, annotations, and revisions.
    pub fn maximum() -> Self {
        Self { options: PolishOptions::maximum(), uniform_flatten_dpi: None, flatten_jpeg_quality: 92 }
    }

    /// Strictest profile + 300 DPI uniform clean-page flatten (zero layer or compression seams).
    pub fn uniform_clean_300dpi() -> Self {
        Self { options: PolishOptions::maximum(), uniform_flatten_dpi: Some(300.0), flatten_jpeg_quality: 92 }
    }
}

/// Output of a clean polish export: verified zero-metadata PDF bytes + summary + audit receipt.
#[derive(Clone, Debug, PartialEq)]
pub struct PolishOutcome {
    pub bytes: Arc<Vec<u8>>,
    pub report: PolishReport,
    pub audit: PolishAudit,
}

/// Encode clean RGB pixels as baseline JPEG with zero EXIF / APP1 / COM metadata.
fn encode_clean_jpeg(rgb: &[u8], w: u32, h: u32, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(70, 98));
    enc.encode(rgb, w, h, image::ExtendedColorType::Rgb8).map_err(|e| format!("clean JPEG encoding failed: {e}"))?;
    let (clean, _) = pdfcraft_redact::polish::strip_jpeg_metadata(&out);
    Ok(clean)
}

/// Render every page of `pre_polished_bytes` uniformly at `dpi` and build a spotless, zero-trace
/// single-stream-per-page PDF, returning verified bytes + audit receipt.
fn uniform_flatten_pdf(
    pre_polished_bytes: Arc<Vec<u8>>,
    password: Option<&str>,
    dpi: f32,
    jpeg_quality: u8,
    base_report: PolishReport,
) -> Result<PolishOutcome, String> {
    let dpi = dpi.clamp(72.0, 600.0);
    let scale = dpi / 72.0;
    let info = pdfcraft_render::inspect(pre_polished_bytes.clone(), password).map_err(|e| e.to_string())?;
    let cfg = RenderConfig { password: password.map(Arc::from), ..Default::default() };
    let mut renderer = PageRenderer::new(pre_polished_bytes, cfg);

    let mut out_doc = CosDoc::new_empty();
    let pages_ref = out_doc
        .root()
        .and_then(|r| out_doc.get(r).as_dict().and_then(|d| d.reference(b"Pages")))
        .ok_or_else(|| "could not initialize clean PDF page tree".to_string())?;
    let mut kids = Vec::with_capacity(info.pages.len());

    for (pi, pinfo) in info.pages.iter().enumerate() {
        let shot = renderer.render(RenderRequest { page: pi, scale, ..Default::default() });
        if let Some(err) = shot.error {
            return Err(format!("uniform flatten failed on page {}: {err}", pi + 1));
        }
        let w = shot.width;
        let h = shot.height;
        if w == 0 || h == 0 || w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
            return Err(format!("page {} rendered to unsupported dimensions {w}x{h}", pi + 1));
        }
        // Composite RGBA onto crisp white paper and drop alpha.
        let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
        for px in shot.rgba.chunks_exact(4) {
            let a = u32::from(px[3]);
            let inv = 255 - a;
            rgb.push(((u32::from(px[0]) * a + 255 * inv + 127) / 255) as u8);
            rgb.push(((u32::from(px[1]) * a + 255 * inv + 127) / 255) as u8);
            rgb.push(((u32::from(px[2]) * a + 255 * inv + 127) / 255) as u8);
        }
        let jpeg = encode_clean_jpeg(&rgb, w, h, jpeg_quality)?;

        let mut img_dict = Dict::new();
        img_dict.set(b"Type".to_vec(), Object::name("XObject"));
        img_dict.set(b"Subtype".to_vec(), Object::name("Image"));
        img_dict.set(b"Width".to_vec(), Object::Int(i64::from(w)));
        img_dict.set(b"Height".to_vec(), Object::Int(i64::from(h)));
        img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
        img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        img_dict.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        img_dict.set(b"Length".to_vec(), Object::Int(jpeg.len() as i64));
        let img_ref = out_doc.add(Object::Stream(Stream { dict: img_dict, raw: jpeg.into() }));

        let pw = f64::from(pinfo.width).max(1.0);
        let ph = f64::from(pinfo.height).max(1.0);
        let content = format!("q\n{pw:.3} 0 0 {ph:.3} 0 0 cm\n/Im1 Do\nQ\n");
        let content_ref = out_doc.add(Object::Stream(Stream::flate(Dict::new(), content.as_bytes())));

        let mut xobjs = Dict::new();
        xobjs.set(b"Im1".to_vec(), Object::Ref(img_ref));
        let mut resources = Dict::new();
        resources.set(b"XObject".to_vec(), Object::Dict(xobjs));

        let mut page = Dict::new();
        page.set(b"Type".to_vec(), Object::name("Page"));
        page.set(b"Parent".to_vec(), Object::Ref(pages_ref));
        page.set(b"MediaBox".to_vec(), Object::Array(vec![Object::Int(0), Object::Int(0), Object::Real(pw), Object::Real(ph)]));
        page.set(b"Resources".to_vec(), Object::Dict(resources));
        page.set(b"Contents".to_vec(), Object::Ref(content_ref));
        let page_ref = out_doc.add(page);
        kids.push(Object::Ref(page_ref));
    }

    let _ = out_doc.update_dict(pages_ref, |d| {
        d.set(b"Count".to_vec(), Object::Int(kids.len() as i64));
        d.set(b"Kids".to_vec(), Object::Array(kids));
    });
    out_doc.trailer_mut().remove(b"Info");
    out_doc.trailer_mut().remove(b"ID");

    let seed = 0x243F_6A88_85A3_08D3u64 ^ (info.pages.len() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let save_opts = SaveOptions { mod_date: None, id_seed: seed, object_streams: true };
    let final_bytes = write_full(&out_doc, &save_opts).map_err(|e| e.to_string())?;
    let audit = verify_polished_pdf(&final_bytes).map_err(|e| e.to_string())?;
    Ok(PolishOutcome { bytes: Arc::new(final_bytes), report: base_report, audit })
}

/// Polish arbitrary raw PDF bytes offline (used by CLI `ferricpdf-cli polish`).
pub fn polish_pdf_bytes(bytes: Arc<Vec<u8>>, password: Option<&str>, settings: &PolishSettings) -> Result<PolishOutcome, String> {
    let cos = CosDoc::open_with_password(bytes, password).map_err(|e| e.to_string())?;
    let (polished, report, audit) = pdfcraft_redact::polish_and_write(&cos, &settings.options).map_err(|e| e.to_string())?;
    if let Some(dpi) = settings.uniform_flatten_dpi {
        return uniform_flatten_pdf(Arc::new(polished), None, dpi, settings.flatten_jpeg_quality, report);
    }
    Ok(PolishOutcome { bytes: Arc::new(polished), report, audit })
}

impl Session {
    /// Export a clean, zero-metadata, single-revision copy of open document `id` and verify it
    /// with a post-write byte-level [`PolishAudit`] receipt. Does not mutate the open tab's undo
    /// stack.
    pub fn polish_bytes(&self, id: DocId, settings: &PolishSettings) -> Result<PolishOutcome, EditError> {
        let doc = self.get(id).ok_or(EditError::NoDocument)?;
        if doc.is_signed() {
            return Err(EditError::Signed);
        }
        let editor = doc.editor.as_ref().ok_or_else(|| EditError::ReadOnly(doc.read_only_reason.clone().unwrap_or_default()))?;
        let (polished, report, audit) =
            pdfcraft_redact::polish_and_write(&editor.cos, &settings.options).map_err(|e| EditError::Write(e.to_string()))?;
        if let Some(dpi) = settings.uniform_flatten_dpi {
            return uniform_flatten_pdf(Arc::new(polished), None, dpi, settings.flatten_jpeg_quality, report).map_err(EditError::Write);
        }
        Ok(PolishOutcome { bytes: Arc::new(polished), report, audit })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polish_and_uniform_flatten_pass_zero_trace_audit() {
        let mut cos = CosDoc::new_empty();
        let pages_ref = cos.root().and_then(|r| cos.get(r).as_dict().and_then(|d| d.reference(b"Pages"))).unwrap();
        let stream = Stream::flate(Dict::new(), b"%PdfCraft\n/PCAdded << >> BDC\nBT /F1 18 Tf 72 700 Td (Clean Document) Tj ET\nEMC\n");
        let c_ref = cos.add(Object::Stream(stream));
        let mut font = Dict::new();
        font.set(b"Type".to_vec(), Object::name("Font"));
        font.set(b"Subtype".to_vec(), Object::name("Type1"));
        font.set(b"BaseFont".to_vec(), Object::name("Helvetica"));
        let f_ref = cos.add(font);
        let mut fonts = Dict::new();
        fonts.set(b"F1".to_vec(), Object::Ref(f_ref));
        let mut res = Dict::new();
        res.set(b"Font".to_vec(), Object::Dict(fonts));
        let mut page = Dict::new();
        page.set(b"Type".to_vec(), Object::name("Page"));
        page.set(b"Parent".to_vec(), Object::Ref(pages_ref));
        page.set(b"MediaBox".to_vec(), Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(300), Object::Int(200)]));
        page.set(b"Resources".to_vec(), Object::Dict(res));
        page.set(b"Contents".to_vec(), Object::Ref(c_ref));
        let p_ref = cos.add(page);
        let _ = cos.update_dict(pages_ref, |d| {
            d.set(b"Count".to_vec(), Object::Int(1));
            d.set(b"Kids".to_vec(), Object::Array(vec![Object::Ref(p_ref)]));
        });
        let mut info = Dict::new();
        info.set(b"Author".to_vec(), Object::String(pdfcraft_cos::PdfString::literal(b"Jane Doe")));
        info.set(b"Producer".to_vec(), Object::String(pdfcraft_cos::PdfString::literal(b"TestProducer")));
        let info_ref = cos.add(info);
        cos.trailer_mut().set(b"Info".to_vec(), Object::Ref(info_ref));
        let raw = Arc::new(write_full(&cos, &SaveOptions::default()).unwrap());

        // Standard polish
        let out = polish_pdf_bytes(raw.clone(), None, &PolishSettings::default()).unwrap();
        assert!(out.audit.passed, "standard polish audit failed: {:?}", out.audit);
        assert_eq!(out.audit.info_keys, 0);
        assert_eq!(out.audit.editor_markers, 0);

        // Uniform flatten polish (150 DPI)
        let flat = polish_pdf_bytes(
            raw,
            None,
            &PolishSettings { options: PolishOptions::maximum(), uniform_flatten_dpi: Some(150.0), flatten_jpeg_quality: 90 },
        )
        .unwrap();
        assert!(flat.audit.passed, "uniform flatten polish audit failed: {:?}", flat.audit);
        assert_eq!(flat.audit.pages, 1);
        assert_eq!(flat.audit.eof_count, 1);
        assert_eq!(flat.audit.info_keys, 0);
        assert_eq!(flat.audit.image_metadata_segments, 0);
    }
}
