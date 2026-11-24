//! 1-Click compression presets (`Email5Mb`, `Balanced150Dpi`, `Print300Dpi`), fast size
//! estimation, and adaptive email-target compression.

use std::sync::Arc;

use pdfcraft_cos::{Document, ObjRef, Object, SaveOptions, write_full};

use crate::{
    Compression, ImageSettings, OptimizeError, Settings, SpaceCategory, Stage, audit_space, effective_resolutions, images, optimize_with_progress,
};

/// Target byte ceiling for [`CompressionPreset::Email5Mb`] (5 MiB).
pub const EMAIL_TARGET_BYTES: usize = 5 * 1024 * 1024;

/// Adaptive `(dpi, jpeg_quality)` ladder used by [`CompressionPreset::Email5Mb`].
const EMAIL_ADAPTIVE_STEPS: [(f64, u8); 3] = [(150.0, 75), (120.0, 60), (96.0, 45)];

/// 1-click PDF compression presets for common workflows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompressionPreset {
    /// Target <= 5 MiB for email attachments: adaptive DPI (`150 -> 120 -> 96`) and JPEG quality
    /// (`75 -> 60 -> 45`), stripping document metadata, thumbnails, and redundant streams.
    Email5Mb,
    /// Balanced screen/sharing preset: 150 DPI, JPEG quality 78, lossless stream recompression.
    Balanced150Dpi,
    /// High-fidelity print preset: 300 DPI, JPEG quality 90, lossless stream cleanup only.
    Print300Dpi,
}

impl CompressionPreset {
    /// All presets in UI display order.
    pub const ALL: [CompressionPreset; 3] = [Self::Email5Mb, Self::Balanced150Dpi, Self::Print300Dpi];

    pub fn label(self) -> &'static str {
        match self {
            Self::Email5Mb => "Compress for Email (<= 5 MB)",
            Self::Balanced150Dpi => "Balanced (150 DPI)",
            Self::Print300Dpi => "High Quality Print (300 DPI)",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Email5Mb => "email-5mb",
            Self::Balanced150Dpi => "balanced-150dpi",
            Self::Print300Dpi => "print-300dpi",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        let lower = id.trim().to_ascii_lowercase();
        match lower.as_str() {
            "email-5mb" | "email" | "email5mb" => Some(Self::Email5Mb),
            "balanced-150dpi" | "balanced" | "150dpi" => Some(Self::Balanced150Dpi),
            "print-300dpi" | "print" | "300dpi" => Some(Self::Print300Dpi),
            _ => None,
        }
    }

    /// Optional byte size target enforced by adaptive stepping.
    pub fn target_bytes(self) -> Option<usize> {
        match self {
            Self::Email5Mb => Some(EMAIL_TARGET_BYTES),
            Self::Balanced150Dpi | Self::Print300Dpi => None,
        }
    }

    /// Initial target DPI for this preset.
    pub fn initial_dpi(self) -> f64 {
        match self {
            Self::Email5Mb => 150.0,
            Self::Balanced150Dpi => 150.0,
            Self::Print300Dpi => 300.0,
        }
    }

    /// Initial JPEG quality (1–100) for this preset.
    pub fn initial_quality(self) -> u8 {
        match self {
            Self::Email5Mb => 75,
            Self::Balanced150Dpi => 78,
            Self::Print300Dpi => 90,
        }
    }

    /// Whether this preset strips document metadata (`/Info`, `/Metadata` XMP, `/PieceInfo`).
    pub fn strips_metadata(self) -> bool {
        matches!(self, Self::Email5Mb)
    }

    /// Single-pass optimizer settings for the preset's initial `(dpi, quality)` tier.
    pub fn settings(self) -> Settings {
        settings_for_step(self, self.initial_dpi(), self.initial_quality())
    }
}

fn settings_for_step(preset: CompressionPreset, dpi: f64, quality: u8) -> Settings {
    let img = ImageSettings {
        downsample: true,
        target_ppi: dpi,
        above_ppi: match preset {
            CompressionPreset::Email5Mb => dpi * 1.05,
            CompressionPreset::Balanced150Dpi => dpi * 1.10,
            CompressionPreset::Print300Dpi => dpi * 1.10,
        },
        compression: Compression::Jpeg(quality),
    };
    match preset {
        CompressionPreset::Email5Mb => Settings {
            color: img,
            gray: img,
            discard_thumbnails: true,
            discard_alternate_images: true,
            discard_tags: false,
            discard_print_settings: true,
            flate_unencoded: true,
            remove_invalid_links: true,
            remove_unreferenced_dests: true,
        },
        CompressionPreset::Balanced150Dpi => Settings {
            color: img,
            gray: img,
            discard_thumbnails: true,
            discard_alternate_images: true,
            discard_tags: false,
            discard_print_settings: false,
            flate_unencoded: true,
            remove_invalid_links: true,
            remove_unreferenced_dests: true,
        },
        CompressionPreset::Print300Dpi => Settings {
            color: img,
            gray: img,
            discard_thumbnails: false,
            discard_alternate_images: false,
            discard_tags: false,
            discard_print_settings: false,
            flate_unencoded: true,
            remove_invalid_links: false,
            remove_unreferenced_dests: false,
        },
    }
}

/// Fast heuristic estimate returned by [`estimate_compressed_size`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetEstimate {
    pub original_size: usize,
    pub estimated_size: usize,
    pub image_bytes: u64,
    pub strip_bytes: u64,
    pub likely_meets_target: bool,
}

impl PresetEstimate {
    pub fn estimated_savings_bytes(&self) -> usize {
        self.original_size.saturating_sub(self.estimated_size)
    }

    pub fn estimated_reduction_percent(&self) -> f64 {
        if self.original_size == 0 { 0.0 } else { self.estimated_savings_bytes() as f64 * 100.0 / self.original_size as f64 }
    }
}

/// Output produced by [`compress_with_preset`].
#[derive(Clone, Debug, PartialEq)]
pub struct PresetResult {
    pub bytes: Vec<u8>,
    pub original_size: usize,
    pub final_size: usize,
    pub target_met: bool,
    pub achieved_dpi: f64,
    pub achieved_quality: u8,
}

fn strip_metadata_in_place(doc: &mut Document, pages: &[ObjRef]) -> Result<(), OptimizeError> {
    doc.trailer_mut().remove(b"Info");
    if let Some(root) = doc.root() {
        let _ = doc.update_dict(root, |cat| {
            cat.remove(b"Metadata");
            cat.remove(b"PieceInfo");
        });
    }
    for &p in pages {
        if doc.get(p).as_dict().is_some_and(|d| d.contains(b"Metadata") || d.contains(b"PieceInfo")) {
            doc.update_dict(p, |d| {
                d.remove(b"Metadata");
                d.remove(b"PieceInfo");
            })?;
        }
    }
    Ok(())
}

fn metadata_bytes(doc: &Document, pages: &[ObjRef]) -> u64 {
    let mut total = 0_u64;
    if let Some(info_ref) = doc.trailer().get(b"Info").and_then(Object::as_ref) {
        let mut buf = Vec::new();
        pdfcraft_cos::serialize(&doc.get(info_ref), &mut buf);
        total = total.saturating_add(buf.len() as u64);
    }
    let stream_bytes = |obj: &Object| -> u64 {
        match doc.resolve(obj).as_ref() {
            Object::Stream(s) => s.raw.len() as u64 + 64,
            other => {
                let mut buf = Vec::new();
                pdfcraft_cos::serialize(other, &mut buf);
                buf.len() as u64
            }
        }
    };
    if let Some(root) = doc.root()
        && let Some(cat) = doc.get(root).as_dict()
    {
        for key in [&b"Metadata"[..], b"PieceInfo"] {
            if let Some(v) = cat.get(key) {
                total = total.saturating_add(stream_bytes(v));
            }
        }
    }
    for &p in pages {
        if let Some(d) = doc.get(p).as_dict() {
            for key in [&b"Metadata"[..], b"PieceInfo"] {
                if let Some(v) = d.get(key) {
                    total = total.saturating_add(stream_bytes(v));
                }
            }
        }
    }
    total
}

fn estimate_step_size(
    doc: &Document,
    pages: &[ObjRef],
    original_size: usize,
    image_ppi: &std::collections::HashMap<ObjRef, f64>,
    thumbnails_bytes: u64,
    meta_bytes: u64,
    unencoded_stream_bytes: u64,
    preset: CompressionPreset,
    dpi: f64,
    quality: u8,
) -> (usize, u64) {
    let above_ppi = match preset {
        CompressionPreset::Email5Mb => dpi * 1.05,
        CompressionPreset::Balanced150Dpi | CompressionPreset::Print300Dpi => dpi * 1.10,
    };
    let mut saved_images = 0_u64;
    for (&obj_ref, &ppi) in image_ppi {
        let obj = doc.get(obj_ref);
        let Object::Stream(s) = obj.as_ref() else { continue };
        let raw_len = s.raw.len() as u64;
        if raw_len == 0 {
            continue;
        }
        let Some(was_dct) = images::is_dct_stream(s) else { continue };
        let area_scale = if ppi.is_finite() && ppi > above_ppi && dpi > 0.0 {
            let k = (dpi / ppi).clamp(0.05, 1.0);
            k * k
        } else {
            1.0
        };
        let q = f64::from(quality.clamp(1, 100));
        let codec_factor = if was_dct {
            // Re-encoding JPEG at lower quality saves roughly linearly below Q85.
            if quality >= 85 { 0.95 } else { (0.35 + 0.65 * (q / 85.0)).clamp(0.30, 0.95) }
        } else {
            // Uncompressed or Flate raster -> JPEG achieves substantial reduction.
            (0.08 + 0.24 * (q / 100.0)).clamp(0.08, 0.35)
        };
        let estimated_img = ((raw_len as f64) * area_scale * codec_factor).round() as u64;
        if estimated_img < raw_len {
            saved_images = saved_images.saturating_add(raw_len - estimated_img);
        }
    }
    let strip = (if preset != CompressionPreset::Print300Dpi { thumbnails_bytes } else { 0 }).saturating_add(if preset.strips_metadata() {
        meta_bytes
    } else {
        0
    });
    let flate_savings = (unencoded_stream_bytes as f64 * 0.45).round() as u64;
    let total_savings = saved_images.saturating_add(strip).saturating_add(flate_savings);
    let _ = pages;
    let floor = (original_size as u64 / 20).max(512).min(original_size as u64);
    let est = (original_size as u64).saturating_sub(total_savings).max(floor).min(original_size as u64);
    (est as usize, strip)
}

/// Fast heuristic estimate of the compressed size for `preset` without decoding image pixels.
pub fn estimate_compressed_size(bytes: &[u8], preset: CompressionPreset) -> Result<PresetEstimate, OptimizeError> {
    let original_size = bytes.len();
    let doc = Document::open(Arc::new(bytes.to_vec()))?;
    let pages = pdfcraft_annot::page_refs(&doc).map_err(|_| OptimizeError::NoPages)?;
    let audit = audit_space(&doc, original_size as u64);
    let image_bytes = audit.iter().find(|u| u.category == SpaceCategory::Images).map_or(0, |u| u.bytes);
    let thumbnails_bytes = audit.iter().find(|u| u.category == SpaceCategory::Thumbnails).map_or(0, |u| u.bytes);
    let meta_bytes = metadata_bytes(&doc, &pages);
    let image_ppi = effective_resolutions(&doc, &pages);

    let mut unencoded_stream_bytes = 0_u64;
    for num in doc.object_numbers() {
        let r = ObjRef::new(num, doc.generation(num));
        let obj = doc.get(r);
        if let Object::Stream(s) = obj.as_ref()
            && !s.dict.contains(b"Filter")
            && s.dict.name(b"Subtype") != Some(b"Image")
            && s.dict.name(b"Type") != Some(b"Metadata")
            && s.raw.len() >= 64
        {
            unencoded_stream_bytes = unencoded_stream_bytes.saturating_add(s.raw.len() as u64);
        }
    }

    let (estimated_size, strip_bytes, likely_meets_target) = match preset {
        CompressionPreset::Email5Mb => {
            let mut best_est = original_size;
            let mut best_strip = 0_u64;
            for (dpi, quality) in EMAIL_ADAPTIVE_STEPS {
                let (est, strip) = estimate_step_size(
                    &doc,
                    &pages,
                    original_size,
                    &image_ppi,
                    thumbnails_bytes,
                    meta_bytes,
                    unencoded_stream_bytes,
                    preset,
                    dpi,
                    quality,
                );
                best_est = best_est.min(est);
                best_strip = strip;
                if best_est <= EMAIL_TARGET_BYTES {
                    break;
                }
            }
            (best_est, best_strip, best_est <= EMAIL_TARGET_BYTES)
        }
        CompressionPreset::Balanced150Dpi | CompressionPreset::Print300Dpi => {
            let (est, strip) = estimate_step_size(
                &doc,
                &pages,
                original_size,
                &image_ppi,
                thumbnails_bytes,
                meta_bytes,
                unencoded_stream_bytes,
                preset,
                preset.initial_dpi(),
                preset.initial_quality(),
            );
            (est, strip, true)
        }
    };

    Ok(PresetEstimate { original_size, estimated_size, image_bytes, strip_bytes, likely_meets_target })
}

/// Compress PDF `bytes` using `preset`.
///
/// For [`CompressionPreset::Email5Mb`], adaptively steps through `(150 DPI, Q75) -> (120 DPI, Q60)
/// -> (96 DPI, Q45)` until the output is `<= 5 MiB` (or the final tier completes).
pub fn compress_with_preset(bytes: &[u8], preset: CompressionPreset) -> Result<PresetResult, OptimizeError> {
    compress_with_preset_progress(bytes, preset, &mut |_| true)
}

/// [`compress_with_preset`] with a progress/cancellation callback.
pub fn compress_with_preset_progress(
    bytes: &[u8],
    preset: CompressionPreset,
    progress: &mut dyn FnMut(Stage) -> bool,
) -> Result<PresetResult, OptimizeError> {
    compress_with_preset_target(bytes, preset, preset.target_bytes(), progress)
}

/// Compress using `preset` with an optional custom byte target (defaults to `preset.target_bytes()`).
pub fn compress_with_preset_target(
    bytes: &[u8],
    preset: CompressionPreset,
    target_bytes: Option<usize>,
    progress: &mut dyn FnMut(Stage) -> bool,
) -> Result<PresetResult, OptimizeError> {
    let original_size = bytes.len();
    let source_doc = Document::open(Arc::new(bytes.to_vec()))?;
    let pages = pdfcraft_annot::page_refs(&source_doc).map_err(|_| OptimizeError::NoPages)?;

    let steps: &[(f64, u8)] = match preset {
        CompressionPreset::Email5Mb => &EMAIL_ADAPTIVE_STEPS,
        CompressionPreset::Balanced150Dpi => &[(150.0, 78)],
        CompressionPreset::Print300Dpi => &[(300.0, 90)],
    };

    let mut best: Option<(Vec<u8>, f64, u8)> = None;
    for &(dpi, quality) in steps {
        let mut candidate = source_doc.clone();
        if preset.strips_metadata() {
            strip_metadata_in_place(&mut candidate, &pages)?;
        }
        let step_settings = settings_for_step(preset, dpi, quality);
        let _report = optimize_with_progress(&mut candidate, &step_settings, progress)?;
        let written = write_full(&candidate, &SaveOptions::default())?;
        let keep = match &best {
            None => true,
            Some((prev, _, _)) => written.len() < prev.len(),
        };
        if keep {
            best = Some((written, dpi, quality));
        }
        if let (Some(limit), Some((cur_bytes, _, _))) = (target_bytes, &best)
            && cur_bytes.len() <= limit
        {
            break;
        }
    }

    let (mut out_bytes, achieved_dpi, achieved_quality) = best.unwrap_or_else(|| (bytes.to_vec(), preset.initial_dpi(), preset.initial_quality()));

    // Non-stripping presets must never inflate a document beyond its original size.
    if !preset.strips_metadata() && out_bytes.len() > original_size {
        out_bytes = bytes.to_vec();
    }

    let final_size = out_bytes.len();
    let target_met = target_bytes.is_none_or(|limit| final_size <= limit);

    Ok(PresetResult { bytes: out_bytes, original_size, final_size, target_met, achieved_dpi, achieved_quality })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcraft_cos::{Dict, Stream};

    /// Build a synthetic PDF with an uncompressed RGB image drawn at `draw_w_pt × draw_h_pt`,
    /// optional `/Info` + `/Metadata`, optional page `/Thumb`, and an uncompressed content stream.
    fn synthetic_pdf(img_w: u32, img_h: u32, draw_pt: f64, with_metadata: bool) -> Vec<u8> {
        let mut doc = Document::new_empty();
        // Structured gradient + checkerboard pattern (non-trivial for JPEG & Flate).
        let mut pixels = Vec::with_capacity((img_w * img_h * 3) as usize);
        for y in 0..img_h {
            for x in 0..img_w {
                let r = ((x.wrapping_mul(7) ^ y.wrapping_mul(13)) & 0xff) as u8;
                let g = ((x.wrapping_add(y.wrapping_mul(3))) & 0xff) as u8;
                let b = ((y.wrapping_mul(5).wrapping_sub(x)) & 0xff) as u8;
                pixels.push(r);
                pixels.push(g);
                pixels.push(b);
            }
        }
        let mut img_dict = Dict::new();
        img_dict.set(b"Type".to_vec(), Object::name("XObject"));
        img_dict.set(b"Subtype".to_vec(), Object::name("Image"));
        img_dict.set(b"Width".to_vec(), Object::Int(img_w as i64));
        img_dict.set(b"Height".to_vec(), Object::Int(img_h as i64));
        img_dict.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
        img_dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        let img_ref = doc.add(Object::Stream(Stream::from_raw(img_dict, pixels)));

        let mut content = format!("q {draw_pt} 0 0 {draw_pt} 36 36 cm /Im1 Do Q\n");
        for _ in 0..20 {
            content.push_str("% repetitive uncompressed comment padding for stream compression test\n");
        }
        let content_ref = doc.add(Object::Stream(Stream::from_raw(Dict::new(), content.into_bytes())));

        let mut xobj = Dict::new();
        xobj.set(b"Im1".to_vec(), Object::Ref(img_ref));
        let mut res = Dict::new();
        res.set(b"XObject".to_vec(), Object::Dict(xobj));

        let pages_ref = doc.add(Object::Null);
        let mut page = Dict::new();
        page.set(b"Type".to_vec(), Object::name("Page"));
        page.set(b"Parent".to_vec(), Object::Ref(pages_ref));
        page.set(b"MediaBox".to_vec(), Object::Array([0.0, 0.0, 612.0, 792.0].into_iter().map(Object::Real).collect()));
        page.set(b"Resources".to_vec(), Object::Dict(res));
        page.set(b"Contents".to_vec(), Object::Ref(content_ref));
        if with_metadata {
            let mut thumb_d = Dict::new();
            thumb_d.set(b"Width".to_vec(), Object::Int(16));
            thumb_d.set(b"Height".to_vec(), Object::Int(16));
            thumb_d.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
            thumb_d.set(b"BitsPerComponent".to_vec(), Object::Int(8));
            let thumb_ref = doc.add(Object::Stream(Stream::from_raw(thumb_d, vec![128; 256])));
            page.set(b"Thumb".to_vec(), Object::Ref(thumb_ref));
        }
        let page_ref = doc.add(Object::Dict(page));

        let mut pages = Dict::new();
        pages.set(b"Type".to_vec(), Object::name("Pages"));
        pages.set(b"Kids".to_vec(), Object::Array(vec![Object::Ref(page_ref)]));
        pages.set(b"Count".to_vec(), Object::Int(1));
        doc.set(pages_ref, Object::Dict(pages));

        let mut cat = Dict::new();
        cat.set(b"Type".to_vec(), Object::name("Catalog"));
        cat.set(b"Pages".to_vec(), Object::Ref(pages_ref));
        if with_metadata {
            let mut xmp_d = Dict::new();
            xmp_d.set(b"Type".to_vec(), Object::name("Metadata"));
            xmp_d.set(b"Subtype".to_vec(), Object::name("XML"));
            let xmp_ref = doc.add(Object::Stream(Stream::from_raw(xmp_d, b"<x:xmpmeta>secret author</x:xmpmeta>".to_vec())));
            cat.set(b"Metadata".to_vec(), Object::Ref(xmp_ref));

            let mut info = Dict::new();
            info.set(b"Author".to_vec(), Object::String(pdfcraft_cos::PdfString::text("Author Name")));
            let info_ref = doc.add(Object::Dict(info));
            doc.trailer_mut().set(b"Info".to_vec(), Object::Ref(info_ref));
        }
        let root = doc.add(Object::Dict(cat));
        doc.trailer_mut().set(b"Root".to_vec(), Object::Ref(root));
        write_full(&doc, &SaveOptions::default()).unwrap()
    }

    #[test]
    fn preset_ids_and_metadata_properties() {
        for preset in CompressionPreset::ALL {
            assert_eq!(CompressionPreset::from_id(preset.id()), Some(preset));
        }
        assert_eq!(CompressionPreset::from_id("email"), Some(CompressionPreset::Email5Mb));
        assert_eq!(CompressionPreset::Email5Mb.target_bytes(), Some(EMAIL_TARGET_BYTES));
        assert_eq!(CompressionPreset::Balanced150Dpi.target_bytes(), None);
        assert_eq!(CompressionPreset::Print300Dpi.target_bytes(), None);
    }

    #[test]
    fn estimate_and_compress_all_three_presets() {
        // 600×600 RGB image drawn at 144×144 pt (= 2×2 inches => 300 PPI effective resolution).
        let raw = synthetic_pdf(600, 600, 144.0, true);
        assert!(raw.len() > 1_000_000, "raw uncompressed RGB PDF should exceed 1 MB: {}", raw.len());

        let est_email = estimate_compressed_size(&raw, CompressionPreset::Email5Mb).unwrap();
        let est_bal = estimate_compressed_size(&raw, CompressionPreset::Balanced150Dpi).unwrap();
        let est_print = estimate_compressed_size(&raw, CompressionPreset::Print300Dpi).unwrap();
        assert!(est_email.estimated_size < raw.len());
        assert!(est_email.estimated_size <= est_bal.estimated_size);
        assert!(est_bal.estimated_size <= est_print.estimated_size);
        assert!(est_email.likely_meets_target);

        let email = compress_with_preset(&raw, CompressionPreset::Email5Mb).unwrap();
        assert!(email.target_met);
        assert!(email.final_size < raw.len() / 5, "expected dramatic shrinkage: {} -> {}", raw.len(), email.final_size);
        assert_eq!((email.achieved_dpi, email.achieved_quality), (150.0, 75));

        // Verify Email5Mb stripped /Info, /Metadata, and /Thumb.
        let reopened = Document::open(Arc::new(email.bytes.clone())).unwrap();
        assert!(!reopened.trailer().contains(b"Info"));
        let cat = reopened.get(reopened.root().unwrap()).as_dict().cloned().unwrap();
        assert!(!cat.contains(b"Metadata"));
        let page0 = &pdfcraft_model::pages(&reopened)[0];
        assert!(!page0.dict.contains(b"Thumb"));

        let balanced = compress_with_preset(&raw, CompressionPreset::Balanced150Dpi).unwrap();
        assert!(balanced.target_met);
        assert!(balanced.final_size < raw.len() / 5);
        assert_eq!((balanced.achieved_dpi, balanced.achieved_quality), (150.0, 78));

        let print = compress_with_preset(&raw, CompressionPreset::Print300Dpi).unwrap();
        assert!(print.target_met);
        assert!(print.final_size < raw.len());
        assert_eq!((print.achieved_dpi, print.achieved_quality), (300.0, 90));
        // Print preset preserves metadata and thumbnails.
        let print_doc = Document::open(Arc::new(print.bytes)).unwrap();
        assert!(print_doc.trailer().contains(b"Info"));
    }

    #[test]
    fn email_preset_steps_down_adaptively_when_first_tier_exceeds_target() {
        let raw = synthetic_pdf(600, 600, 144.0, true);
        let first_tier = compress_with_preset(&raw, CompressionPreset::Email5Mb).unwrap();
        // Force a tighter target below the 150 DPI / Q75 output size so adaptive stepping kicks in.
        let tighter = first_tier.final_size.saturating_sub(512).max(1024);
        let stepped = compress_with_preset_target(&raw, CompressionPreset::Email5Mb, Some(tighter), &mut |_| true).unwrap();
        assert!(stepped.final_size < first_tier.final_size, "adaptive step must shrink further: {} vs {}", stepped.final_size, first_tier.final_size);
        assert!(stepped.achieved_dpi < 150.0, "expected adaptive step down to 120 or 96 DPI, got {}", stepped.achieved_dpi);
        assert!(stepped.achieved_quality < 75, "expected quality step down, got {}", stepped.achieved_quality);

        // An impossibly tiny target completes the 96 DPI / Q45 tier and reports target_met = false.
        let impossible = compress_with_preset_target(&raw, CompressionPreset::Email5Mb, Some(100), &mut |_| true).unwrap();
        assert!(!impossible.target_met);
        assert_eq!((impossible.achieved_dpi, impossible.achieved_quality), (96.0, 45));
    }
}
