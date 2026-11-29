//! Handwriting Studio (engine façade):
//! - Detached background [`HandwritingJob`] for multi-page offline hybrid PP-OCRv6 + TrOCR
//!   handwriting extraction, handwritten-vs-printed classification, transparent ink PNG export,
//!   and smooth cubic Bézier Vector Ink PDF export.
//! - Direct access to handwriting style analysis, style-matched in-place handwriting editing,
//!   and direct ink-stroke manipulation (`Lift/Move/Resize/Rotate/Recolor/Weight/Erase/Vectorize/Pen`).

use std::sync::Arc;

use pdfcraft_cos::{Dict, Document as CosDoc, Object, SaveOptions, Stream, write_full};
use pdfcraft_ocr::{HandwritingLine, HandwritingOptions, HandwritingPage, InkLayer, PlacedWord, VectorInkContour};
use pdfcraft_render::{PageInfo, PageRenderer, RenderConfig, RenderRequest};

pub use pdfcraft_edit::{FreehandStroke, HandwritingEditMode, HandwritingEditResult, HandwritingStyle, InkOp, InkOpReport, InkSelection};
pub use pdfcraft_ocr::{HandwritingOptions as ExtractHandwritingOptions, ScriptKind};

use crate::{DocId, Edit, EditError, Session};

/// Settings for [`Session::handwriting_job`] and [`Session::extract_handwriting`].
#[derive(Clone, Debug, PartialEq)]
pub struct HandwritingExtractSettings {
    /// Target render resolution in DPI (`150..=450`, default `300.0`).
    pub dpi: f32,
    /// Core HTR options (chromatic enhancement, ruled-line suppression, TrOCR hybrid fusion,
    /// transparent ink layer extraction, vector contour tracing).
    pub options: HandwritingOptions,
    /// Also embed recognized words as an invisible searchable PDF text layer on the pages.
    pub apply_searchable_layer: bool,
}

impl Default for HandwritingExtractSettings {
    fn default() -> Self {
        Self { dpi: 300.0, options: HandwritingOptions::default(), apply_searchable_layer: true }
    }
}

/// Extracted handwriting data for one PDF page (both structured lines and placed PDF words).
#[derive(Clone, Debug, PartialEq)]
pub struct ExtractedHandwritingPage {
    pub page: usize,
    pub width_pt: f32,
    pub height_pt: f32,
    pub lines: Vec<HandwritingLine>,
    pub placed_words: Vec<PlacedWord>,
    pub mean_confidence: f32,
    pub handwritten_lines: usize,
    pub printed_lines: usize,
    pub trocr_used: bool,
    pub rules_suppressed: usize,
    pub ink_layer: Option<InkLayer>,
    pub vector_contours: Vec<VectorInkContour>,
    pub px_width: u32,
    pub px_height: u32,
    pub error: Option<String>,
}

impl ExtractedHandwritingPage {
    pub fn plain_text(&self) -> String {
        self.lines.iter().map(|l| l.line.text()).collect::<Vec<_>>().join("\n")
    }

    pub fn markdown(&self) -> String {
        let hp = HandwritingPage {
            lines: self.lines.clone(),
            width: self.px_width,
            height: self.px_height,
            trocr_used: self.trocr_used,
            rules_suppressed: self.rules_suppressed,
            ink_layer: None,
            vector_contours: Vec::new(),
        };
        hp.to_markdown()
    }
}

/// Detached handwriting extraction job (runs cleanly on a background worker thread).
pub struct HandwritingJob {
    bytes: Arc<Vec<u8>>,
    password: Option<String>,
    infos: Vec<PageInfo>,
    native: Vec<Option<f32>>,
    pub pages: Vec<usize>,
    pub settings: HandwritingExtractSettings,
}

impl HandwritingJob {
    pub fn run(self, ocr: &pdfcraft_ocr::Ocr, mut progress: impl FnMut(usize, usize) -> bool) -> Vec<ExtractedHandwritingPage> {
        let total = self.pages.len();
        if total == 0 {
            progress(0, 0);
            return Vec::new();
        }
        let cfg = RenderConfig { password: self.password.as_deref().map(Arc::from), ..Default::default() };
        let mut renderer = PageRenderer::new(self.bytes.clone(), cfg);
        let mut out = Vec::with_capacity(total);
        let wanted = self.settings.dpi.clamp(150.0, 450.0) / 72.0;

        for (idx, &page) in self.pages.iter().enumerate() {
            if !progress(idx, total) {
                break;
            }
            let Some(info) = self.infos.get(page) else { continue };
            let scale = self.native.get(page).copied().flatten().map_or(wanted, |n| n.clamp(1.5, wanted));
            let shot = renderer.render(RenderRequest { page, scale, ..Default::default() });
            if let Some(err) = shot.error {
                out.push(ExtractedHandwritingPage {
                    page,
                    width_pt: info.width,
                    height_pt: info.height,
                    lines: Vec::new(),
                    placed_words: Vec::new(),
                    mean_confidence: 0.0,
                    handwritten_lines: 0,
                    printed_lines: 0,
                    trocr_used: false,
                    rules_suppressed: 0,
                    ink_layer: None,
                    vector_contours: Vec::new(),
                    px_width: 0,
                    px_height: 0,
                    error: Some(err),
                });
                continue;
            }

            match ocr.recognize_handwriting(&shot.rgba, shot.width, shot.height, &self.settings.options) {
                Ok(hp) => {
                    let s = shot.width as f32 / info.width.max(1e-3);
                    let to_user = |x: f32, y: f32| {
                        let [u, v] = info.view_to_user(x / s, y / s);
                        [f64::from(u), f64::from(v)]
                    };
                    let placed_words: Vec<PlacedWord> =
                        hp.lines.iter().flat_map(|hl| hl.line.words.iter()).map(|w| PlacedWord::place_turned(w, to_user, 0)).collect();
                    let mean_confidence = hp.mean_confidence();
                    let handwritten_lines = hp.handwritten_line_count();
                    let printed_lines = hp.printed_line_count();
                    out.push(ExtractedHandwritingPage {
                        page,
                        width_pt: info.width,
                        height_pt: info.height,
                        lines: hp.lines,
                        placed_words,
                        mean_confidence,
                        handwritten_lines,
                        printed_lines,
                        trocr_used: hp.trocr_used,
                        rules_suppressed: hp.rules_suppressed,
                        ink_layer: hp.ink_layer,
                        vector_contours: hp.vector_contours,
                        px_width: shot.width,
                        px_height: shot.height,
                        error: None,
                    });
                }
                Err(e) => {
                    out.push(ExtractedHandwritingPage {
                        page,
                        width_pt: info.width,
                        height_pt: info.height,
                        lines: Vec::new(),
                        placed_words: Vec::new(),
                        mean_confidence: 0.0,
                        handwritten_lines: 0,
                        printed_lines: 0,
                        trocr_used: false,
                        rules_suppressed: 0,
                        ink_layer: None,
                        vector_contours: Vec::new(),
                        px_width: shot.width,
                        px_height: shot.height,
                        error: Some(e.to_string()),
                    });
                }
            }
        }
        progress(total, total);
        out
    }
}

/// Encode an extracted transparent foreground [`InkLayer`] as an RGBA PNG.
pub fn encode_ink_layer_png(layer: &InkLayer) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, layer.width, layer.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| format!("PNG header failed: {e}"))?;
    writer.write_image_data(&layer.rgba).map_err(|e| format!("PNG data failed: {e}"))?;
    drop(writer);
    Ok(out)
}

/// Build a clean, zero-metadata, resolution-independent Vector Ink PDF containing smooth cubic
/// Bézier ink contours traced from one or more handwritten pages.
pub fn export_vector_ink_pdf(pages: &[ExtractedHandwritingPage]) -> Result<Vec<u8>, String> {
    let mut doc = CosDoc::new_empty();
    let pages_ref = doc
        .root()
        .and_then(|r| doc.get(r).as_dict().and_then(|d| d.reference(b"Pages")))
        .ok_or_else(|| "could not build Vector Ink PDF page tree".to_string())?;
    let mut kids = Vec::new();

    for p in pages {
        let pw = f64::from(p.width_pt).max(1.0);
        let ph = f64::from(p.height_pt).max(1.0);
        let sx = pw / f64::from(p.px_width.max(1));
        let sy = ph / f64::from(p.px_height.max(1));
        let mut ops = Vec::new();
        ops.extend_from_slice(b"q\n");
        // Group outer + inner hole contours by quantized pen colour so every bucket fills cleanly
        // with PDF even-odd rule (`f*`), keeping letter counters (`o`, `e`, `0`, `8`, `9`, `D`) open!
        let mut buckets: std::collections::BTreeMap<[u8; 3], Vec<&pdfcraft_ocr::VectorInkContour>> = std::collections::BTreeMap::new();
        for c in &p.vector_contours {
            if c.segments.is_empty() {
                continue;
            }
            let key = [c.ink_rgb[0] & 0xE0, c.ink_rgb[1] & 0xE0, c.ink_rgb[2] & 0xE0];
            buckets.entry(key).or_default().push(c);
        }
        for group in buckets.values() {
            let n = group.len().max(1) as u64;
            let r_avg = group.iter().map(|c| u64::from(c.ink_rgb[0])).sum::<u64>() / n;
            let g_avg = group.iter().map(|c| u64::from(c.ink_rgb[1])).sum::<u64>() / n;
            let b_avg = group.iter().map(|c| u64::from(c.ink_rgb[2])).sum::<u64>() / n;
            ops.extend_from_slice(format!("{:.4} {:.4} {:.4} rg\n", r_avg as f64 / 255.0, g_avg as f64 / 255.0, b_avg as f64 / 255.0).as_bytes());
            for c in group {
                let x0 = f64::from(c.start[0]) * sx;
                let y0 = ph - f64::from(c.start[1]) * sy;
                ops.extend_from_slice(format!("{x0:.2} {y0:.2} m\n").as_bytes());
                for seg in &c.segments {
                    let c1x = f64::from(seg.c1[0]) * sx;
                    let c1y = ph - f64::from(seg.c1[1]) * sy;
                    let c2x = f64::from(seg.c2[0]) * sx;
                    let c2y = ph - f64::from(seg.c2[1]) * sy;
                    let tx = f64::from(seg.to[0]) * sx;
                    let ty = ph - f64::from(seg.to[1]) * sy;
                    ops.extend_from_slice(format!("{c1x:.2} {c1y:.2} {c2x:.2} {c2y:.2} {tx:.2} {ty:.2} c\n").as_bytes());
                }
                ops.extend_from_slice(b"h\n");
            }
            ops.extend_from_slice(b"f*\n");
        }
        ops.extend_from_slice(b"Q\n");
        let content_ref = doc.add(Object::Stream(Stream::flate(Dict::new(), &ops)));
        let mut page_dict = Dict::new();
        page_dict.set(b"Type".to_vec(), Object::name("Page"));
        page_dict.set(b"Parent".to_vec(), Object::Ref(pages_ref));
        page_dict.set(b"MediaBox".to_vec(), Object::Array(vec![Object::Int(0), Object::Int(0), Object::Real(pw), Object::Real(ph)]));
        page_dict.set(b"Contents".to_vec(), Object::Ref(content_ref));
        kids.push(Object::Ref(doc.add(page_dict)));
    }
    let _ = doc.update_dict(pages_ref, |d| {
        d.set(b"Count".to_vec(), Object::Int(kids.len() as i64));
        d.set(b"Kids".to_vec(), Object::Array(kids));
    });
    doc.trailer_mut().remove(b"Info");
    write_full(&doc, &SaveOptions { mod_date: None, ..SaveOptions::default() }).map_err(|e| e.to_string())
}

impl Session {
    /// Capture everything needed to run offline Handwriting Extraction in the background.
    pub fn handwriting_job(&self, id: DocId, pages: &[usize], settings: HandwritingExtractSettings) -> Option<HandwritingJob> {
        let doc = self.get(id)?;
        let all = doc.info.pages.len();
        let pages: Vec<usize> = if pages.is_empty() { (0..all).collect() } else { pages.iter().copied().filter(|p| *p < all).collect() };
        let native = (0..all)
            .map(|p| {
                if !pages.contains(&p) {
                    return None;
                }
                doc.page_images(p)
                    .iter()
                    .filter(|i| i.width > 1 && i.height > 1)
                    .map(|i| {
                        let m = i.matrix;
                        let (w, h) = (m[0].hypot(m[1]), m[2].hypot(m[3]));
                        (i.width as f64 / w.max(1e-6)).max(i.height as f64 / h.max(1e-6)) as f32
                    })
                    .reduce(f32::max)
            })
            .collect();
        Some(HandwritingJob { bytes: doc.bytes.clone(), password: doc.password.clone(), infos: doc.info.pages.clone(), native, pages, settings })
    }

    /// Apply extracted handwriting words as an invisible searchable PDF text layer in one undoable step.
    pub fn apply_handwriting_layer(&mut self, id: DocId, pages: &[ExtractedHandwritingPage]) -> Result<usize, EditError> {
        let edits: Vec<Edit> =
            pages.iter().filter(|p| !p.placed_words.is_empty()).map(|p| Edit::AddOcrText { page: p.page, words: p.placed_words.clone() }).collect();
        let total: usize = pages.iter().map(|p| p.placed_words.len()).sum();
        if !edits.is_empty() {
            self.apply(id, Edit::Batch { label: "Extract handwriting".into(), edits })?;
        }
        Ok(total)
    }

    /// Synchronously extract handwriting on `pages` (and optionally add the searchable text layer).
    pub fn extract_handwriting(
        &mut self,
        id: DocId,
        pages: &[usize],
        settings: HandwritingExtractSettings,
    ) -> Result<Vec<ExtractedHandwritingPage>, String> {
        let apply_layer = settings.apply_searchable_layer;
        let job = self.handwriting_job(id, pages, settings).ok_or("no such document")?;
        let ocr = crate::ocr::engine()?;
        let found = job.run(&ocr, |_, _| true);
        if apply_layer {
            self.apply_handwriting_layer(id, &found).map_err(|e| e.to_string())?;
        }
        Ok(found)
    }

    /// Inspect handwriting pen style, ink colour, stroke width, slant, optical blur, detected
    /// ruled lines, and closest matching OFL handwriting face inside user-space `rect` on `page`.
    pub fn analyze_handwriting(&self, id: DocId, page: usize, rect: [f64; 4]) -> Result<HandwritingStyle, EditError> {
        let doc = self.get(id).ok_or(EditError::NoDocument)?;
        let editor = doc.editor.as_ref().ok_or_else(|| EditError::ReadOnly(doc.read_only_reason.clone().unwrap_or_default()))?;
        pdfcraft_edit::analyze_handwriting_region(&editor.cos, page, rect).map_err(EditError::Edit)
    }
}
