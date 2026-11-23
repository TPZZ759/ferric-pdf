//! Scan & OCR ▸ Recognize text: render pages, read the words in them and add an invisible text
//! layer ([`Edit::AddOcrText`]), making scanned pages searchable and selectable.
//!
//! Recognition is slow (about a second a page), so it is split from the edit: [`Session::ocr_job`]
//! captures what it needs, [`OcrJob::run`] works anywhere (the UI runs it on a worker thread) and
//! [`Session::apply_ocr`] applies the result as one undoable step.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pdfcraft_render::{PageInfo, PageRenderer, RenderConfig, RenderRequest, RequestKind};

pub use pdfcraft_ocr::{
    AUTO, LANGUAGE_ALIASES, LANGUAGES, LOW_CONFIDENCE, Models, Ocr, OcrError, PlacedWord, Script, language_code, language_for, language_name, script,
};

use crate::{DocId, Edit, EditError, Session};

/// Recognize Text settings.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrSettings {
    /// Resolution pages are rendered at for recognition (Acrobat's "Downsample to" choices).
    pub dpi: f32,
    /// Language code from [`LANGUAGES`]: it picks the recognition model ([`pdfcraft_ocr::script`]).
    /// [`AUTO`] tells the script from the first page read surely and reads the rest of the pages
    /// with the same model, detecting it again on a page that model reads unsurely.
    pub language: String,
    /// Leave pages that already have text alone (Acrobat reports "page contains renderable
    /// text" and skips them). When `false`, such pages are read too (a picture on a page that
    /// also has text, #1028) and only the words that aren't already there are added.
    pub skip_text_pages: bool,
    /// Read with the larger, slower models (when installed: [`Models::accurate`]).
    pub accurate: bool,
}

/// A recognised word whose box is at least this much covered by the page's own text is that
/// text read again, not a word in a picture.
const ALREADY_ON_PAGE: f32 = 0.5;

/// With [`AUTO`], a later page read less surely than this in the script the first page settled
/// on is read again with the script detected afresh.
const RECHECK: f32 = 0.6;

/// How much of `word` the `text` boxes cover, from 0 to 1. Boxes are `[x0, y0, x1, y1]` in page
/// view space. Overlaps between the text boxes are counted twice (glyphs rarely overlap), so the
/// sum is capped at the whole word.
fn covered(word: [f32; 4], text: &[[f32; 4]]) -> f32 {
    // `max(0.0)` also turns a NaN side into 0: a degenerate box covers nothing.
    let area = |[x0, y0, x1, y1]: [f32; 4]| (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
    let total = area(word);
    if !total.is_finite() || total <= 0.0 {
        return 0.0;
    }
    let inside: f32 =
        text.iter().map(|g| area([word[0].max(g[0]), word[1].max(g[1]), word[2].min(g[2]), word[3].min(g[3])])).filter(|a| a.is_finite()).sum();
    (inside / total).min(1.0)
}

impl Default for OcrSettings {
    fn default() -> Self {
        OcrSettings { dpi: 300.0, language: "en".into(), skip_text_pages: true, accurate: false }
    }
}

/// What recognition found on one page.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrPage {
    pub page: usize,
    pub words: Vec<PlacedWord>,
    /// Words recognised but left out because the page's own text already has them there.
    pub already_on_page: usize,
    /// Why the page was not read, if it was skipped.
    pub skipped: Option<String>,
    /// The mean confidence of its words (0 to 1; 0 when none were read).
    pub confidence: f32,
    /// How many words were read with less than [`LOW_CONFIDENCE`]: worth checking.
    pub low_confidence_words: usize,
    /// The model that read it (for [`AUTO`], the one detected).
    pub script: Option<Script>,
}

impl OcrPage {
    pub fn text(&self) -> String {
        self.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
    }
}

/// The recogniser, loaded once (it takes a moment) and shared.
pub fn engine() -> Result<Arc<Ocr>, String> {
    static OCR: Mutex<Option<Arc<Ocr>>> = Mutex::new(None);
    let mut slot = OCR.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(o) = slot.as_ref() {
        return Ok(o.clone());
    }
    let o = Arc::new(Ocr::find().map_err(|e| e.to_string())?);
    *slot = Some(o.clone());
    Ok(o)
}

/// Whether the recognition models are installed.
pub fn available() -> bool {
    Models::find().is_some()
}

/// Everything recognition needs from a document, detached from the session.
pub struct OcrJob {
    bytes: Arc<Vec<u8>>,
    password: Option<String>,
    infos: Vec<PageInfo>,
    /// Per page: the render scale (pixels per point) that shows its images at their own
    /// resolution, if it has any.
    native: Vec<Option<f32>>,
    pub pages: Vec<usize>,
    pub settings: OcrSettings,
}

/// One pre-rendered page ready for OCR inference.
struct RenderedInput {
    page: usize,
    existing: Vec<[f32; 4]>,
    shot: Option<pdfcraft_render::RenderedPage>,
    skip_reason: Option<String>,
}

impl OcrJob {
    fn prepare_page(&self, page: usize, r: &mut PageRenderer) -> Option<RenderedInput> {
        let _info = self.infos.get(page)?;
        let existing: Vec<[f32; 4]> = r
            .render(RenderRequest { page, kind: RequestKind::Text, scale: 1.0, ..Default::default() })
            .text
            .map(|t| t.glyphs.iter().filter(|g| !g.text.trim().is_empty()).map(|g| g.rect).collect())
            .unwrap_or_default();
        if self.settings.skip_text_pages && !existing.is_empty() {
            return Some(RenderedInput { page, existing, shot: None, skip_reason: Some("the page already contains text".into()) });
        }
        let wanted = self.settings.dpi.clamp(72.0, 600.0) / 72.0;
        let scale = self.native.get(page).copied().flatten().map_or(wanted, |n| n.clamp(1.0, wanted));
        let shot = r.render(RenderRequest { page, scale, ..Default::default() });
        if let Some(e) = shot.error {
            return Some(RenderedInput { page, existing, shot: None, skip_reason: Some(e) });
        }
        Some(RenderedInput { page, existing, shot: Some(shot), skip_reason: None })
    }

    fn recognize_prepared(&self, input: RenderedInput, language: &mut String, ocr: &Ocr) -> Option<OcrPage> {
        let page = input.page;
        let info = self.infos.get(page)?;
        let skip = |why: String| OcrPage {
            page,
            words: Vec::new(),
            already_on_page: 0,
            skipped: Some(why),
            confidence: 0.0,
            low_confidence_words: 0,
            script: None,
        };
        if let Some(why) = input.skip_reason {
            return Some(skip(why));
        }
        let shot = input.shot?;
        let options = pdfcraft_ocr::Options { language: language.clone(), accurate: self.settings.accurate, ..Default::default() };
        let mut read = match ocr.recognize_page(&shot.rgba, shot.width, shot.height, &options) {
            Ok(p) => p,
            Err(e) => return Some(skip(e.to_string())),
        };
        if self.settings.language == AUTO && *language != AUTO && read.lines.iter().any(|l| !l.words.is_empty()) && read.confidence() < RECHECK {
            let again = pdfcraft_ocr::Options { language: AUTO.into(), ..options.clone() };
            if let Ok(p) = ocr.recognize_page(&shot.rgba, shot.width, shot.height, &again)
                && p.confidence() > read.confidence()
            {
                if let Some(s) = p.script {
                    *language = language_for(s).to_string();
                }
                read = p;
            }
        }
        if *language == AUTO
            && read.lines.iter().any(|l| !l.words.is_empty())
            && read.confidence() >= RECHECK
            && let Some(s) = read.script
        {
            *language = language_for(s).to_string();
        }
        let scale = shot.width as f32 / info.width.max(1e-3);
        let to_user = |x: f32, y: f32| {
            let [u, v] = info.view_to_user(x / scale, y / scale);
            [u as f64, v as f64]
        };
        let (fresh, already): (Vec<_>, Vec<_>) = read.words().partition(|w| covered(w.rect.map(|v| v / scale), &input.existing) < ALREADY_ON_PAGE);
        let words = fresh.into_iter().map(|w| PlacedWord::place_turned(w, to_user, read.orientation)).collect();
        Some(OcrPage {
            page,
            words,
            already_on_page: already.len(),
            skipped: None,
            confidence: read.confidence(),
            low_confidence_words: read.low_confidence_words(),
            script: read.script,
        })
    }

    /// Read the pages. `progress(done, total)` is called as pages complete; returning `false`
    /// stops (the pages read so far are returned). On multi-page desktop jobs, up to 4 workers
    /// process pages in parallel for near-linear multi-core speedup while keeping output in exact
    /// page order.
    pub fn run(self, ocr: &Ocr, mut progress: impl FnMut(usize, usize) -> bool) -> Vec<OcrPage> {
        let total = self.pages.len();
        if total == 0 {
            progress(0, 0);
            return Vec::new();
        }
        let config = RenderConfig { password: self.password.as_deref().map(Arc::from), ..Default::default() };
        let mut out: Vec<Option<OcrPage>> = vec![None; total];
        let mut language = self.settings.language.clone();
        let mut start = 0usize;

        #[cfg(target_arch = "wasm32")]
        let parallel_workers = 1usize;
        #[cfg(not(target_arch = "wasm32"))]
        let parallel_workers = if total >= 2 {
            // Cap at 4 workers (half logical cores min 2) to scale cleanly without oversubscribing RAM.
            (std::thread::available_parallelism().map(usize::from).unwrap_or(2) / 2).clamp(2, 4)
        } else {
            1
        };

        if parallel_workers == 1 || language == AUTO {
            let mut r = PageRenderer::new(self.bytes.clone(), config.clone());
            let end = if parallel_workers == 1 { total } else { 1 };
            for idx in 0..end {
                if !progress(idx, total) {
                    return out.into_iter().flatten().collect();
                }
                if let Some(prep) = self.prepare_page(self.pages[idx], &mut r)
                    && let Some(res) = self.recognize_prepared(prep, &mut language, ocr)
                {
                    out[idx] = Some(res);
                }
                start = idx + 1;
            }
        }

        if start < total {
            if !progress(start, total) {
                return out.into_iter().flatten().collect();
            }
            let next_idx = AtomicUsize::new(start);
            let cancelled = AtomicBool::new(false);
            let next_ref = &next_idx;
            let cancel_ref = &cancelled;
            let job_ref = &self;
            let lang_ref = &language;
            let cfg_ref = &config;
            let remaining = total - start;
            let workers = parallel_workers.min(remaining);
            let (tx, rx) = std::sync::mpsc::channel::<(usize, Option<OcrPage>)>();
            let mut done = start;

            std::thread::scope(|s| {
                for _ in 0..workers {
                    let tx = tx.clone();
                    s.spawn(move || {
                        let mut r = PageRenderer::new(job_ref.bytes.clone(), cfg_ref.clone());
                        loop {
                            if cancel_ref.load(Ordering::Relaxed) {
                                break;
                            }
                            let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                            if idx >= total {
                                break;
                            }
                            let mut local_lang = lang_ref.clone();
                            let res = job_ref
                                .prepare_page(job_ref.pages[idx], &mut r)
                                .and_then(|prep| job_ref.recognize_prepared(prep, &mut local_lang, ocr));
                            let _ = tx.send((idx, res));
                        }
                    });
                }
                drop(tx);
                while let Ok((idx, res)) = rx.recv() {
                    out[idx] = res;
                    done += 1;
                    if done < total && !progress(done, total) {
                        cancel_ref.store(true, Ordering::Relaxed);
                    }
                }
            });
            if !cancelled.load(Ordering::Relaxed) {
                progress(total, total);
            }
            return out.into_iter().flatten().collect();
        }

        progress(total, total);
        out.into_iter().flatten().collect()
    }
}

impl Session {
    /// Capture what recognising `pages` (0-based; empty = all) of document `id` needs.
    pub fn ocr_job(&self, id: DocId, pages: &[usize], settings: OcrSettings) -> Option<OcrJob> {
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
        Some(OcrJob { bytes: doc.bytes.clone(), password: doc.password.clone(), infos: doc.info.pages.clone(), native, pages, settings })
    }

    /// Add the words found by [`OcrJob::run`] as one undoable step. Returns the number of words.
    pub fn apply_ocr(&mut self, id: DocId, found: &[OcrPage]) -> Result<usize, EditError> {
        let edits: Vec<Edit> =
            found.iter().filter(|p| !p.words.is_empty()).map(|p| Edit::AddOcrText { page: p.page, words: p.words.clone() }).collect();
        let words = found.iter().map(|p| p.words.len()).sum();
        if !edits.is_empty() {
            self.apply(id, Edit::Batch { label: "Recognize text".into(), edits })?;
        }
        Ok(words)
    }

    /// Recognise text on `pages` and add it, in one call (the CLI and agents use this).
    pub fn recognize_text(&mut self, id: DocId, pages: &[usize], settings: OcrSettings) -> Result<Vec<OcrPage>, String> {
        let job = self.ocr_job(id, pages, settings).ok_or("no such document")?;
        if let Some(why) = self.get(id).and_then(|d| d.read_only_reason.clone()) {
            return Err(why);
        }
        let ocr = engine()?;
        let found = job.run(&ocr, |_, _| true);
        self.apply_ocr(id, &found).map_err(|e| e.to_string())?;
        Ok(found)
    }
}

/// What [`recognize_file`] did to one file.
#[derive(Clone, Debug, PartialEq)]
pub struct FileResult {
    /// The new file (incrementally saved), or the original when nothing was recognised.
    pub bytes: Arc<Vec<u8>>,
    pub pages: Vec<OcrPage>,
}

impl FileResult {
    pub fn words(&self) -> usize {
        self.pages.iter().map(|p| p.words.len()).sum()
    }
}

/// Recognize text in multiple files: one PDF's bytes in, the searchable PDF out. `progress`
/// works as for [`OcrJob::run`].
pub fn recognize_file(
    name: &str,
    bytes: Arc<Vec<u8>>,
    password: Option<&str>,
    settings: OcrSettings,
    ocr: &Ocr,
    progress: impl FnMut(usize, usize) -> bool,
) -> Result<FileResult, String> {
    let mut s = Session::new();
    let id = s.open(name, None, bytes.clone(), password).map_err(|e| e.to_string())?;
    if let Some(why) = s.get(id).and_then(|d| d.read_only_reason.clone()) {
        return Err(why);
    }
    let job = s.ocr_job(id, &[], settings).ok_or("the document could not be read")?;
    let pages = job.run(ocr, progress);
    if s.apply_ocr(id, &pages).map_err(|e| e.to_string())? == 0 {
        return Ok(FileResult { bytes, pages });
    }
    Ok(FileResult { bytes: s.save_bytes(id).map_err(|e| e.to_string())?, pages })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1028: a recognised word over the page's own text is that text again; one in an empty
    /// part of the page (a picture) is new.
    #[test]
    fn words_over_existing_text_count_as_already_there() {
        // Glyph em boxes of "Total" at 12 pt, five letters side by side.
        let glyphs: Vec<[f32; 4]> = (0..5).map(|i| [100.0 + 7.0 * i as f32, 50.0, 107.0 + 7.0 * i as f32, 62.0]).collect();
        // OCR's tight box around the same ink.
        assert!(covered([100.5, 52.0, 134.0, 61.0], &glyphs) >= ALREADY_ON_PAGE);
        // A word in a picture further down, and one beside the text on the same line.
        assert_eq!(covered([100.0, 200.0, 140.0, 212.0], &glyphs), 0.0);
        assert_eq!(covered([140.0, 52.0, 170.0, 61.0], &glyphs), 0.0);
        // Touching the text's last letter is not enough.
        assert!(covered([131.0, 52.0, 170.0, 61.0], &glyphs) < ALREADY_ON_PAGE);
        // A page without text has nothing to cover a word.
        assert_eq!(covered([100.5, 52.0, 134.0, 61.0], &[]), 0.0);
    }

    #[test]
    fn coverage_of_overlapping_or_broken_boxes_stays_between_zero_and_one() {
        // A glyph drawn twice (fake bold) does not cover more than the whole word.
        let twice = [[0.0, 0.0, 10.0, 10.0], [0.0, 0.0, 10.0, 10.0]];
        assert_eq!(covered([0.0, 0.0, 10.0, 10.0], &twice), 1.0);
        // Empty, inverted and non-finite boxes cover nothing and are covered by nothing.
        for word in [[5.0, 5.0, 5.0, 9.0], [9.0, 0.0, 1.0, 9.0], [f32::NAN, 0.0, 9.0, 9.0], [0.0, 0.0, f32::INFINITY, 9.0]] {
            assert_eq!(covered(word, &twice), 0.0, "{word:?}");
        }
        let broken = [[f32::NAN; 4], [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY]];
        let c = covered([0.0, 0.0, 10.0, 10.0], &broken);
        assert!((0.0..=1.0).contains(&c), "{c}");
    }
}
