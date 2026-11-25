//! Scan & OCR ▸ Enhance scanned file: clean scanned page images in place (background whitening,
//! edge/gutter shadow removal, auto-deskew, adaptive text sharpening, despeckle, Sauvola B&W)
//! while preserving existing OCR text layers, comments, bookmarks, links and form fields.
//!
//! Runs asynchronously via [`Session::scan_clean_job`] + [`ScanCleanJob::run`], then commits as a
//! single undoable step with [`Session::apply_scan_clean`].

use std::collections::HashSet;

use pdfcraft_cos::ObjRef;

use crate::camera_clean::{CleanOptions, Look, Pixels, clean_samples};
use crate::{DocId, EditError, Label, MAX_UNDO, Scope, Session, guard};

/// Settings for [`Session::scan_clean_job`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanCleanSettings {
    pub look: Look,
    pub level: u8,
    pub remove_edge_shadows: bool,
    pub sharpen: bool,
    pub despeckle: bool,
    pub deskew: bool,
}

impl Default for ScanCleanSettings {
    fn default() -> Self {
        let d = CleanOptions::default();
        Self {
            look: d.look,
            level: d.level,
            remove_edge_shadows: d.remove_edge_shadows,
            sharpen: d.sharpen,
            despeckle: d.despeckle,
            deskew: d.deskew,
        }
    }
}

impl From<ScanCleanSettings> for CleanOptions {
    fn from(s: ScanCleanSettings) -> Self {
        Self {
            look: s.look,
            level: s.level,
            remove_edge_shadows: s.remove_edge_shadows,
            sharpen: s.sharpen,
            despeckle: s.despeckle,
            deskew: s.deskew,
        }
    }
}

/// Summary of what [`ScanCleanJob::run`] cleaned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanCleanReport {
    pub pages_cleaned: usize,
    pub images_cleaned: usize,
    pub pages_without_scan: usize,
    pub images_skipped: usize,
}

/// Result ready to commit into the open document via [`Session::apply_scan_clean`].
pub struct ScanCleanResult {
    generation: u64,
    cos: pdfcraft_cos::Document,
    pub report: ScanCleanReport,
}

/// Detached background job that cleans scanned page images in place.
pub struct ScanCleanJob {
    generation: u64,
    cos: pdfcraft_cos::Document,
    targets: Vec<(usize, Vec<ObjRef>)>,
    pages_without_scan: usize,
    settings: ScanCleanSettings,
}

impl ScanCleanJob {
    /// Total number of unique scan images to process.
    pub fn total_images(&self) -> usize {
        let mut seen = HashSet::new();
        for (_, objs) in &self.targets {
            for &r in objs {
                seen.insert(r);
            }
        }
        seen.len()
    }

    /// Run enhancement on a worker thread. `progress(done, total)` is called before each image;
    /// returning `false` cancels cleanly with [`EditError::Cancelled`].
    pub fn run(self, mut progress: impl FnMut(usize, usize) -> bool) -> Result<ScanCleanResult, EditError> {
        guard(move || self.work(&mut progress)).map_err(EditError::Invalid)?
    }

    fn work(self, progress: &mut dyn FnMut(usize, usize) -> bool) -> Result<ScanCleanResult, EditError> {
        let ScanCleanJob { generation, mut cos, targets, pages_without_scan, settings } = self;
        let mut unique: Vec<ObjRef> = Vec::new();
        let mut seen = HashSet::new();
        for (_, objs) in &targets {
            for &r in objs {
                if seen.insert(r) {
                    unique.push(r);
                }
            }
        }
        let total = unique.len();
        let opts = CleanOptions::from(settings);
        let lossless = settings.look == Look::BlackWhite;
        let mut cleaned_refs: HashSet<ObjRef> = HashSet::new();
        let mut images_skipped = 0usize;

        for (done, obj) in unique.into_iter().enumerate() {
            if !progress(done, total) {
                return Err(EditError::Cancelled);
            }
            let Some(decoded) = pdfcraft_optimize::samples::decode_samples(&cos, obj) else {
                images_skipped += 1;
                continue;
            };
            let Some(cleaned) = clean_samples(&decoded.pixels, decoded.channels, decoded.width, decoded.height, opts) else {
                images_skipped += 1;
                continue;
            };
            let (out_bytes, out_channels) = match &cleaned {
                Pixels::Rgb(v) => (v.as_slice(), 3usize),
                Pixels::Grey(v) => (v.as_slice(), 1usize),
            };
            if pdfcraft_optimize::samples::encode_samples(
                &mut cos,
                obj,
                decoded.width,
                decoded.height,
                out_bytes,
                out_channels,
                decoded.was_dct,
                lossless,
            )
            .is_some()
            {
                cleaned_refs.insert(obj);
            } else {
                images_skipped += 1;
            }
        }
        progress(total, total);
        let pages_cleaned = targets.iter().filter(|(_, objs)| objs.iter().any(|r| cleaned_refs.contains(r))).count();
        let report = ScanCleanReport { pages_cleaned, images_cleaned: cleaned_refs.len(), pages_without_scan, images_skipped };
        Ok(ScanCleanResult { generation, cos, report })
    }
}

/// Find image objects on `page` that make up a scan (individual images >= 10% of the page whose
/// combined coverage is >= 45% of the page area).
pub(crate) fn scan_image_refs(doc: &crate::Document, page: usize) -> Vec<ObjRef> {
    let Some(info) = doc.info.pages.get(page) else { return Vec::new() };
    let page_area = (f64::from(info.width) * f64::from(info.height)).max(1.0);
    let mut covered = 0.0f64;
    let mut refs = Vec::new();
    for img in doc.page_images(page) {
        let Some(obj) = img.raster_object() else { continue };
        let w = (img.rect[2] - img.rect[0]).abs();
        let h = (img.rect[3] - img.rect[1]).abs();
        let share = (w * h) / page_area;
        if share >= 0.10 {
            covered += share;
            if !refs.contains(&obj) {
                refs.push(obj);
            }
        }
    }
    if covered >= 0.45 { refs } else { Vec::new() }
}

impl crate::Document {
    /// Monotonic edit revision counter for cheap UI cache invalidation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether `page` has raster image(s) covering at least 45% of the page (a scanned page).
    pub fn page_has_scan_image(&self, page: usize) -> bool {
        !scan_image_refs(self, page).is_empty()
    }
}

impl Session {
    /// Prepare a background job to enhance scanned pages (`pages` empty = all pages) in place.
    pub fn scan_clean_job(&self, id: DocId, pages: &[usize], settings: ScanCleanSettings) -> Result<ScanCleanJob, EditError> {
        let doc = self.get(id).ok_or(EditError::NoDocument)?;
        if let Some(why) = &doc.read_only_reason {
            return Err(EditError::ReadOnly(why.clone()));
        }
        let editor = doc.editor.as_ref().ok_or_else(|| EditError::ReadOnly(doc.read_only_reason.clone().unwrap_or_default()))?;
        if let Some(p) = editor.cos.permissions()
            && !p.modify()
        {
            return Err(EditError::NotPermitted("modifying page content"));
        }
        let all = doc.info.pages.len();
        let chosen: Vec<usize> = if pages.is_empty() { (0..all).collect() } else { pages.iter().copied().filter(|&p| p < all).collect() };
        let mut targets = Vec::new();
        let mut pages_without_scan = 0usize;
        for p in chosen {
            let refs = scan_image_refs(doc, p);
            if refs.is_empty() {
                pages_without_scan += 1;
            } else {
                targets.push((p, refs));
            }
        }
        Ok(ScanCleanJob { generation: doc.generation, cos: editor.cos.clone(), targets, pages_without_scan, settings })
    }

    /// Commit the enhanced scan images as a single undoable step (`"Enhance scanned file"`).
    /// Refuses stale results if the document was edited while the background job was running.
    pub fn apply_scan_clean(&mut self, id: DocId, result: ScanCleanResult) -> Result<ScanCleanReport, EditError> {
        let doc = self.doc_mut(id)?;
        if doc.generation != result.generation {
            return Err(EditError::Invalid("the document changed while scanning cleanup was running".into()));
        }
        if result.report.images_cleaned == 0 {
            return Ok(result.report);
        }
        let reason = doc.read_only_reason.clone().unwrap_or_default();
        let editor = doc.editor.as_mut().ok_or(EditError::ReadOnly(reason))?;
        let previous = std::mem::replace(&mut editor.cos, result.cos);
        let previous_keys = editor.keys.clone();
        editor.undo.push((Label::of("Enhance scanned file"), previous, previous_keys, Scope::Content));
        if editor.undo.len() > MAX_UNDO {
            editor.undo.remove(0);
        }
        editor.redo.clear();
        Self::adopt_keys(doc);
        if let Err(e) = guard(|| Self::refresh_content(doc, None)).unwrap_or_else(|m| Err(EditError::Reopen(m))) {
            if let Some(ed) = doc.editor.as_mut()
                && let Some((_, prev, keys, _)) = ed.undo.pop()
            {
                ed.cos = prev;
                ed.keys = keys;
                let _ = Self::refresh_content(doc, None);
            }
            return Err(e);
        }
        Ok(result.report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ImageResolution;

    #[test]
    fn enhances_a_scanned_pdf_in_place_and_supports_undo() {
        let mut s = Session::new().with_clock(|| 1_700_000_000);
        // Create a shadowed yellowed scanned image (320×420) with dark text lines.
        let (w, h) = (320u32, 420u32);
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            let light = 0.92 - 0.35 * (x as f32 / w as f32);
            let ink = (y / 14) % 3 == 1 && (30..290).contains(&x);
            if ink {
                image::Rgb([(30.0 * light) as u8, (30.0 * light) as u8, (35.0 * light) as u8])
            } else {
                image::Rgb([(245.0 * light) as u8, (235.0 * light) as u8, (195.0 * light) as u8])
            }
        });
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 90).encode(img.as_raw(), w, h, image::ExtendedColorType::Rgb8).unwrap();
        let pdf_bytes = s.create_from_images_with_resolution(&[("scan.jpg".into(), jpg)], ImageResolution::Dpi(150.0)).unwrap();
        let id = s.open("scan.pdf", None, pdf_bytes, None).unwrap();
        assert!(s.get(id).unwrap().page_has_scan_image(0));

        let job = s.scan_clean_job(id, &[], ScanCleanSettings::default()).unwrap();
        assert_eq!(job.total_images(), 1);
        let res = job.run(|_, _| true).unwrap();
        assert_eq!(res.report.images_cleaned, 1);
        assert_eq!(res.report.pages_cleaned, 1);
        let report = s.apply_scan_clean(id, res).unwrap();
        assert_eq!(report.images_cleaned, 1);
        assert_eq!(s.get(id).unwrap().undo_label().map(ToString::to_string).as_deref(), Some("Enhance scanned file"));

        // Undo reverts cleanly.
        s.undo(id).unwrap();
        assert!(s.get(id).unwrap().undo_label().is_none());
    }
}
