//! Batch folder scan, enhancement, OCR, and compression pipeline.
//!
//! [`BatchScanJob`] processes a list of input PDF and raster image files (JPG/PNG/TIFF) — or
//! discovers them from an input folder — writing clean searchable PDFs into an output directory
//! without overwriting original files unless explicitly opted in.
//!
//! Designed to be driven identically from both the GUI (background worker thread + live progress
//! channel) and the CLI, with cooperative cancellation via `Arc<AtomicBool>`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use pdfcraft_create::ImageResolution;
use pdfcraft_optimize::{CompressionPreset, PresetResult, compress_with_preset_progress};

use crate::ocr::{Ocr, OcrSettings};
use crate::scan_clean::{ScanCleanReport, ScanCleanSettings};
use crate::{EditError, Session};

/// Alias matching UI/CLI terminology for scan-enhancement options (deskew, border shadow removal,
/// Clean / Sauvola B&W look, sharpening, despeckle).
pub type ScanCleanOptions = ScanCleanSettings;

/// File extensions accepted by [`BatchScanJob`] and [`discover_input_files`].
pub const SUPPORTED_EXTENSIONS: [&str; 6] = ["pdf", "jpg", "jpeg", "png", "tif", "tiff"];

/// Stage of processing for the current file in a batch scan job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchStage {
    Queued,
    ConvertingImage,
    CleaningScan,
    RunningOcr,
    Compressing,
    WritingOutput,
    Completed,
    Failed,
    Cancelled,
}

/// Per-file structured progress event emitted over `mpsc::Sender<BatchProgress>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchProgress {
    /// 0-based index of the current file in the batch.
    pub index: usize,
    /// Total number of input files in the batch.
    pub total: usize,
    /// Display basename of the current file.
    pub file_name: String,
    /// Active pipeline stage for this file.
    pub stage: BatchStage,
    /// Count of files completed successfully so far.
    pub succeeded: usize,
    /// Count of files that failed so far.
    pub failed: usize,
}

/// Configuration for [`BatchScanJob`].
#[derive(Clone, Debug, PartialEq)]
pub struct BatchScanOptions {
    /// Destination directory where processed PDFs are written.
    pub output_dir: PathBuf,
    /// When `false` (default), never overwrites existing files or source PDFs — appends a unique
    /// `_processed` suffix instead.
    pub overwrite_existing: bool,
    /// Resolution (DPI) used when wrapping raw raster images (JPG/PNG/TIFF) as PDF pages.
    pub image_dpi: f32,
    /// Optional scan enhancement settings (deskew, shadow removal, Clean/B&W, sharpen). `None` skips cleanup.
    pub scan_clean: Option<ScanCleanOptions>,
    /// Whether to run parallel OCR and embed a searchable text layer.
    pub run_ocr: bool,
    /// OCR settings used when `run_ocr` is `true`.
    pub ocr: OcrSettings,
    /// Optional 1-click compression preset applied to the finished PDF.
    pub compress: Option<CompressionPreset>,
}

impl Default for BatchScanOptions {
    fn default() -> Self {
        Self {
            output_dir: PathBuf::new(),
            overwrite_existing: false,
            image_dpi: 300.0,
            scan_clean: Some(ScanCleanOptions::default()),
            run_ocr: true,
            ocr: OcrSettings::default(),
            compress: None,
        }
    }
}

/// Per-file result recorded in [`BatchSummary`].
#[derive(Clone, Debug, PartialEq)]
pub struct BatchFileOutcome {
    pub input_path: PathBuf,
    pub output_path: Option<PathBuf>,
    pub original_bytes: usize,
    pub output_bytes: usize,
    pub scan_clean: Option<ScanCleanReport>,
    pub ocr_words: usize,
    pub compressed: Option<PresetResult>,
    pub error: Option<String>,
}

/// Aggregate result returned by [`BatchScanJob::run`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BatchSummary {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub cancelled: bool,
    pub outcomes: Vec<BatchFileOutcome>,
}

/// Returns `true` if `path` has a supported batch-scan extension (`.pdf`, `.jpg`, `.jpeg`, `.png`, `.tif`, `.tiff`).
pub fn is_supported_input(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
        let lower = ext.to_ascii_lowercase();
        SUPPORTED_EXTENSIONS.contains(&lower.as_str())
    })
}

fn is_image_input(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "tif" | "tiff"))
}

/// Discover all supported PDF and image files inside `dir`, sorted deterministically by path.
pub fn discover_input_files(dir: &Path, recursive: bool) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    collect_dir(dir, recursive, 0, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_dir(dir: &Path, recursive: bool, depth: usize, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if depth > 32 {
        return Ok(());
    }
    let entries = std::fs::read_dir(dir).map_err(|e| format!("cannot read folder {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read directory entry in {}: {e}", dir.display()))?;
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_dir() {
            if recursive {
                collect_dir(&path, true, depth + 1, out)?;
            }
        } else if meta.is_file() && is_supported_input(&path) {
            out.push(path);
        }
    }
    Ok(())
}

fn same_location(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    let norm = |p: &Path| p.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    norm(a) == norm(b)
}

/// Resolve the destination `.pdf` path inside `output_dir` for `input`.
///
/// When `overwrite_existing` is `false`, ensures the returned path neither collides with an
/// existing file nor overwrites `input` itself by appending `_processed` (or `_processed_N`).
pub fn resolve_output_path(input: &Path, output_dir: &Path, overwrite_existing: bool) -> PathBuf {
    let stem = input.file_stem().and_then(|s| s.to_str()).filter(|s| !s.trim().is_empty()).unwrap_or("document");
    let primary = output_dir.join(format!("{stem}.pdf"));
    if overwrite_existing {
        return primary;
    }
    if !primary.exists() && !same_location(&primary, input) {
        return primary;
    }
    let candidate = output_dir.join(format!("{stem}_processed.pdf"));
    if !candidate.exists() && !same_location(&candidate, input) {
        return candidate;
    }
    for n in 2..=10_000_usize {
        let numbered = output_dir.join(format!("{stem}_processed_{n}.pdf"));
        if !numbered.exists() && !same_location(&numbered, input) {
            return numbered;
        }
    }
    output_dir.join(format!("{stem}_processed_final.pdf"))
}

/// Cancellable batch folder scan, enhancement, OCR, and compression job.
pub struct BatchScanJob {
    inputs: Vec<PathBuf>,
    options: BatchScanOptions,
    cancel: Arc<AtomicBool>,
}

impl BatchScanJob {
    /// Construct a batch job from an explicit list of input PDF/image paths.
    pub fn from_paths(inputs: Vec<PathBuf>, options: BatchScanOptions, cancel: Arc<AtomicBool>) -> Self {
        Self { inputs, options, cancel }
    }

    /// Scan `input_dir` for supported PDF/image files and construct a batch job.
    pub fn from_folder(input_dir: &Path, recursive: bool, options: BatchScanOptions, cancel: Arc<AtomicBool>) -> Result<Self, String> {
        let inputs = discover_input_files(input_dir, recursive)?;
        Ok(Self { inputs, options, cancel })
    }

    /// Handle to the cooperative cancellation flag (`store(true, Ordering::Relaxed)` stops the job).
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// Number of input files queued in this job.
    pub fn input_count(&self) -> usize {
        self.inputs.len()
    }

    /// Execute the batch pipeline synchronously (intended for a worker thread or CLI), lazily
    /// initializing the shared OCR engine only if `options.run_ocr` is `true`.
    pub fn run(self, progress_tx: Option<mpsc::Sender<BatchProgress>>) -> BatchSummary {
        self.run_with_ocr(None, progress_tx)
    }

    /// Execute the batch pipeline with an optional pre-loaded OCR engine handle.
    pub fn run_with_ocr(self, mut ocr_engine: Option<Arc<Ocr>>, progress_tx: Option<mpsc::Sender<BatchProgress>>) -> BatchSummary {
        let total = self.inputs.len();
        let mut summary = BatchSummary { total, ..BatchSummary::default() };
        if total == 0 {
            return summary;
        }

        let emit = |index: usize, file_name: &str, stage: BatchStage, succeeded: usize, failed: usize| {
            if let Some(tx) = &progress_tx {
                let _ = tx.send(BatchProgress { index, total, file_name: file_name.to_string(), stage, succeeded, failed });
            }
        };

        if let Err(e) = std::fs::create_dir_all(&self.options.output_dir) {
            for (index, input_path) in self.inputs.into_iter().enumerate() {
                let file_name = display_name(&input_path);
                summary.failed += 1;
                summary.outcomes.push(BatchFileOutcome {
                    input_path,
                    output_path: None,
                    original_bytes: 0,
                    output_bytes: 0,
                    scan_clean: None,
                    ocr_words: 0,
                    compressed: None,
                    error: Some(format!("cannot create output directory {}: {e}", self.options.output_dir.display())),
                });
                emit(index, &file_name, BatchStage::Failed, summary.succeeded, summary.failed);
            }
            return summary;
        }

        // Load OCR engine once for the entire batch if requested and not supplied.
        let mut ocr_init_error: Option<String> = None;
        if self.options.run_ocr && ocr_engine.is_none() {
            match crate::ocr::engine() {
                Ok(engine) => ocr_engine = Some(engine),
                Err(e) => ocr_init_error = Some(e),
            }
        }

        for (index, input_path) in self.inputs.iter().enumerate() {
            let file_name = display_name(input_path);
            if self.cancel.load(Ordering::Relaxed) {
                summary.cancelled = true;
                emit(index, &file_name, BatchStage::Cancelled, summary.succeeded, summary.failed);
                break;
            }
            emit(index, &file_name, BatchStage::Queued, summary.succeeded, summary.failed);

            match self.process_one(index, input_path, &file_name, ocr_engine.as_deref(), ocr_init_error.as_deref(), &mut |stage| {
                emit(index, &file_name, stage, summary.succeeded, summary.failed);
            }) {
                Ok(outcome) => {
                    summary.succeeded += 1;
                    summary.outcomes.push(outcome);
                    emit(index, &file_name, BatchStage::Completed, summary.succeeded, summary.failed);
                }
                Err(FileError::Cancelled) => {
                    summary.cancelled = true;
                    emit(index, &file_name, BatchStage::Cancelled, summary.succeeded, summary.failed);
                    break;
                }
                Err(FileError::Failed { original_bytes, message }) => {
                    summary.failed += 1;
                    summary.outcomes.push(BatchFileOutcome {
                        input_path: input_path.clone(),
                        output_path: None,
                        original_bytes,
                        output_bytes: 0,
                        scan_clean: None,
                        ocr_words: 0,
                        compressed: None,
                        error: Some(message),
                    });
                    emit(index, &file_name, BatchStage::Failed, summary.succeeded, summary.failed);
                }
            }
        }

        summary
    }

    fn process_one(
        &self,
        _index: usize,
        input_path: &Path,
        file_name: &str,
        ocr: Option<&Ocr>,
        ocr_init_error: Option<&str>,
        on_stage: &mut dyn FnMut(BatchStage),
    ) -> Result<BatchFileOutcome, FileError> {
        let raw = std::fs::read(input_path).map_err(|e| FileError::failed(0, format!("failed to read {}: {e}", input_path.display())))?;
        let original_bytes = raw.len();

        if self.cancel.load(Ordering::Relaxed) {
            return Err(FileError::Cancelled);
        }

        let mut session = Session::new();

        // 1. Convert image input (JPG/PNG/TIFF) into a PDF document, or open existing PDF bytes.
        let pdf_bytes: Arc<Vec<u8>> = if is_image_input(input_path) {
            on_stage(BatchStage::ConvertingImage);
            let dpi =
                if self.options.image_dpi.is_finite() && self.options.image_dpi > 0.0 { self.options.image_dpi.clamp(72.0, 600.0) } else { 300.0 };
            session
                .create_from_images_with_resolution(&[(file_name.to_string(), raw)], ImageResolution::Dpi(f64::from(dpi)))
                .map_err(|e| FileError::failed(original_bytes, format!("image conversion failed: {e}")))?
        } else {
            Arc::new(raw)
        };

        if self.cancel.load(Ordering::Relaxed) {
            return Err(FileError::Cancelled);
        }

        let doc_id =
            session.open(file_name, None, pdf_bytes, None).map_err(|e| FileError::failed(original_bytes, format!("failed to open PDF: {e}")))?;

        // 2. Scan enhancement (`scan_clean`).
        let mut scan_report: Option<ScanCleanReport> = None;
        if let Some(clean_opts) = self.options.scan_clean {
            on_stage(BatchStage::CleaningScan);
            let job = session
                .scan_clean_job(doc_id, &[], clean_opts)
                .map_err(|e| FileError::failed(original_bytes, format!("scan cleanup setup failed: {e}")))?;
            if job.total_images() > 0 {
                let cancel = &self.cancel;
                let res = job.run(|_, _| !cancel.load(Ordering::Relaxed)).map_err(|e| match e {
                    EditError::Cancelled => FileError::Cancelled,
                    other => FileError::failed(original_bytes, format!("scan cleanup failed: {other}")),
                })?;
                let applied = session
                    .apply_scan_clean(doc_id, res)
                    .map_err(|e| FileError::failed(original_bytes, format!("failed to apply scan cleanup: {e}")))?;
                scan_report = Some(applied);
            } else {
                scan_report = Some(ScanCleanReport::default());
            }
        }

        if self.cancel.load(Ordering::Relaxed) {
            return Err(FileError::Cancelled);
        }

        // 3. Parallel OCR (`OcrJob`).
        let mut ocr_words = 0_usize;
        if self.options.run_ocr {
            on_stage(BatchStage::RunningOcr);
            let engine = match ocr {
                Some(e) => e,
                None => {
                    let msg = ocr_init_error.unwrap_or("OCR engine unavailable");
                    return Err(FileError::failed(original_bytes, format!("OCR failed: {msg}")));
                }
            };
            let ocr_job = session
                .ocr_job(doc_id, &[], self.options.ocr.clone())
                .ok_or_else(|| FileError::failed(original_bytes, "could not prepare OCR job".into()))?;
            let cancel = &self.cancel;
            let pages = ocr_job.run(engine, |_, _| !cancel.load(Ordering::Relaxed));
            if self.cancel.load(Ordering::Relaxed) {
                return Err(FileError::Cancelled);
            }
            ocr_words =
                session.apply_ocr(doc_id, &pages).map_err(|e| FileError::failed(original_bytes, format!("failed to apply OCR text layer: {e}")))?;
        }

        let mut final_bytes =
            session.save_bytes(doc_id).map_err(|e| FileError::failed(original_bytes, format!("failed to serialize PDF: {e}")))?.as_ref().clone();

        if self.cancel.load(Ordering::Relaxed) {
            return Err(FileError::Cancelled);
        }

        // 4. Optional 1-click compression preset.
        let mut compressed: Option<PresetResult> = None;
        if let Some(preset) = self.options.compress {
            on_stage(BatchStage::Compressing);
            let cancel = &self.cancel;
            let res = compress_with_preset_progress(&final_bytes, preset, &mut |_| !cancel.load(Ordering::Relaxed)).map_err(|e| match e {
                pdfcraft_optimize::OptimizeError::Cancelled => FileError::Cancelled,
                other => FileError::failed(original_bytes, format!("compression failed: {other}")),
            })?;
            final_bytes = res.bytes.clone();
            compressed = Some(res);
        }

        if self.cancel.load(Ordering::Relaxed) {
            return Err(FileError::Cancelled);
        }

        // 5. Write output safely into `output_dir` without clobbering originals unless opted in.
        on_stage(BatchStage::WritingOutput);
        let dest = resolve_output_path(input_path, &self.options.output_dir, self.options.overwrite_existing);
        let output_bytes = final_bytes.len();
        std::fs::write(&dest, &final_bytes).map_err(|e| FileError::failed(original_bytes, format!("failed to write {}: {e}", dest.display())))?;

        Ok(BatchFileOutcome {
            input_path: input_path.to_path_buf(),
            output_path: Some(dest),
            original_bytes,
            output_bytes,
            scan_clean: scan_report,
            ocr_words,
            compressed,
            error: None,
        })
    }
}

enum FileError {
    Cancelled,
    Failed { original_bytes: usize, message: String },
}

impl FileError {
    fn failed(original_bytes: usize, message: String) -> Self {
        Self::Failed { original_bytes, message }
    }
}

fn display_name(path: &Path) -> String {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("document").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("pdfcraft-batch-scan-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_scanned_jpg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            let shade = 0.92 - 0.30 * (x as f32 / w as f32);
            let ink = (y / 14) % 3 == 1 && (20..w.saturating_sub(20)).contains(&x);
            if ink {
                image::Rgb([(28.0 * shade) as u8, (28.0 * shade) as u8, (32.0 * shade) as u8])
            } else {
                image::Rgb([(242.0 * shade) as u8, (232.0 * shade) as u8, (198.0 * shade) as u8])
            }
        });
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88).encode(img.as_raw(), w, h, image::ExtendedColorType::Rgb8).unwrap();
        out
    }

    fn make_scanned_png(w: u32, h: u32) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut enc = png::Encoder::new(&mut buf, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        let mut data = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                let ink = (y / 12) % 4 == 1 && (16..w.saturating_sub(16)).contains(&x);
                let v = if ink { 25_u8 } else { 235_u8 };
                data.extend_from_slice(&[v, v, v.saturating_sub(15)]);
            }
        }
        writer.write_image_data(&data).unwrap();
        drop(writer);
        buf
    }

    #[test]
    fn discovers_supported_files_and_protects_originals_from_overwrite() {
        let root = temp_test_dir("discover");
        let sub = root.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("a.pdf"), b"%PDF-1.7").unwrap();
        std::fs::write(root.join("b.JPG"), b"jpg").unwrap();
        std::fs::write(root.join("ignore.txt"), b"txt").unwrap();
        std::fs::write(sub.join("c.tiff"), b"tif").unwrap();

        let flat = discover_input_files(&root, false).unwrap();
        assert_eq!(flat.len(), 2);
        let deep = discover_input_files(&root, true).unwrap();
        assert_eq!(deep.len(), 3);

        // Non-overwriting path resolution avoids clobbering source PDF in same folder.
        let src_pdf = root.join("a.pdf");
        let safe1 = resolve_output_path(&src_pdf, &root, false);
        assert_eq!(safe1.file_name().unwrap(), "a_processed.pdf");
        std::fs::write(&safe1, b"existing").unwrap();
        let safe2 = resolve_output_path(&src_pdf, &root, false);
        assert_eq!(safe2.file_name().unwrap(), "a_processed_2.pdf");

        // Explicit opt-in allows overwriting.
        let overwrite = resolve_output_path(&src_pdf, &root, true);
        assert_eq!(overwrite, src_pdf);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn processes_folder_of_images_and_pdfs_with_cleanup_compression_and_progress() {
        let root = temp_test_dir("pipeline");
        let in_dir = root.join("in");
        let out_dir = root.join("out");
        std::fs::create_dir_all(&in_dir).unwrap();

        let jpg = make_scanned_jpg(240, 320);
        let png = make_scanned_png(240, 320);
        let s = Session::new();
        let pdf = s.create_from_images_with_resolution(&[("page.jpg".into(), jpg.clone())], ImageResolution::Dpi(200.0)).unwrap();

        std::fs::write(in_dir.join("01_receipt.jpg"), &jpg).unwrap();
        std::fs::write(in_dir.join("02_invoice.png"), &png).unwrap();
        std::fs::write(in_dir.join("03_scan.pdf"), pdf.as_slice()).unwrap();
        std::fs::write(in_dir.join("04_corrupt.pdf"), b"not-a-pdf").unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let options = BatchScanOptions {
            output_dir: out_dir.clone(),
            overwrite_existing: false,
            image_dpi: 200.0,
            scan_clean: Some(ScanCleanOptions::default()),
            run_ocr: false,
            ocr: OcrSettings::default(),
            compress: Some(CompressionPreset::Email5Mb),
        };
        let job = BatchScanJob::from_folder(&in_dir, false, options, cancel).unwrap();
        assert_eq!(job.input_count(), 4);

        let (tx, rx) = mpsc::channel();
        let summary = job.run(Some(tx));
        let events: Vec<BatchProgress> = rx.try_iter().collect();

        assert!(!summary.cancelled);
        assert_eq!(summary.total, 4);
        assert_eq!(summary.succeeded, 3);
        assert_eq!(summary.failed, 1);

        // Verify progress events emitted structured stages including image conversion, cleanup, compression, and completion/failure.
        assert!(events.iter().any(|e| e.file_name == "01_receipt.jpg" && e.stage == BatchStage::ConvertingImage));
        assert!(events.iter().any(|e| e.file_name == "01_receipt.jpg" && e.stage == BatchStage::CleaningScan));
        assert!(events.iter().any(|e| e.file_name == "01_receipt.jpg" && e.stage == BatchStage::Compressing));
        assert!(events.iter().any(|e| e.file_name == "01_receipt.jpg" && e.stage == BatchStage::Completed));
        assert!(events.iter().any(|e| e.file_name == "04_corrupt.pdf" && e.stage == BatchStage::Failed));

        // Verify all 3 output PDFs exist, are valid PDFs, and were cleaned + compressed.
        for outcome in summary.outcomes.iter().take(3) {
            assert!(outcome.error.is_none());
            let out_path = outcome.output_path.as_ref().unwrap();
            assert!(out_path.exists());
            let bytes = std::fs::read(out_path).unwrap();
            let reopened = pdfcraft_cos::Document::open(Arc::new(bytes)).unwrap();
            assert_eq!(pdfcraft_model::pages(&reopened).len(), 1);
            assert_eq!(outcome.scan_clean.as_ref().map(|r| r.images_cleaned), Some(1));
            assert!(outcome.compressed.as_ref().is_some_and(|c| c.target_met));
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cooperative_cancellation_stops_batch_cleanly() {
        let root = temp_test_dir("cancel");
        let in_dir = root.join("in");
        let out_dir = root.join("out");
        std::fs::create_dir_all(&in_dir).unwrap();
        let jpg = make_scanned_jpg(160, 200);
        std::fs::write(in_dir.join("01.jpg"), &jpg).unwrap();
        std::fs::write(in_dir.join("02.jpg"), &jpg).unwrap();

        let cancel = Arc::new(AtomicBool::new(true));
        let options = BatchScanOptions {
            output_dir: out_dir.clone(),
            overwrite_existing: false,
            image_dpi: 150.0,
            scan_clean: Some(ScanCleanOptions::default()),
            run_ocr: false,
            ocr: OcrSettings::default(),
            compress: None,
        };
        let job = BatchScanJob::from_folder(&in_dir, false, options, cancel).unwrap();
        let (tx, rx) = mpsc::channel();
        let summary = job.run(Some(tx));
        let events: Vec<BatchProgress> = rx.try_iter().collect();

        assert!(summary.cancelled);
        assert_eq!(summary.succeeded, 0);
        assert_eq!(summary.failed, 0);
        assert!(events.iter().any(|e| e.stage == BatchStage::Cancelled));

        let _ = std::fs::remove_dir_all(&root);
    }
}
