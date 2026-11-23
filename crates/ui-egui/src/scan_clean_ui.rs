//! Scan & OCR ▸ Enhance scanned file: the Enhance Scanned File dialog (pages, colour look,
//! clean-up level, auto-deskew, edge shadow removal, adaptive text sharpening, despeckle, and
//! optional 1-click OCR chaining) plus its background worker thread.

use std::sync::{Arc, Mutex};

use egui::{Align, Layout};
use pdfcraft_engine::DocId;
use pdfcraft_engine::camera_clean::{Look, MAX_LEVEL};
use pdfcraft_engine::scan_clean::{ScanCleanResult, ScanCleanSettings};

use crate::ocr_ui::OcrPages;
use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, widgets};

/// Dialog state remembered between runs.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanCleanDraft {
    pub pages: OcrPages,
    pub from: usize,
    pub to: usize,
    pub look: Look,
    pub level: u8,
    pub deskew: bool,
    pub remove_edge_shadows: bool,
    pub sharpen: bool,
    pub despeckle: bool,
    /// Chain straight into Recognize text (OCR) once enhancement finishes.
    pub then_ocr: bool,
}

impl Default for ScanCleanDraft {
    fn default() -> Self {
        let d = ScanCleanSettings::default();
        Self {
            pages: OcrPages::All,
            from: 1,
            to: 1,
            look: d.look,
            level: d.level,
            deskew: d.deskew,
            remove_edge_shadows: d.remove_edge_shadows,
            sharpen: d.sharpen,
            despeckle: d.despeckle,
            then_ocr: false,
        }
    }
}

impl ScanCleanDraft {
    pub fn settings(&self) -> ScanCleanSettings {
        ScanCleanSettings {
            look: self.look,
            level: self.level,
            remove_edge_shadows: self.remove_edge_shadows,
            sharpen: self.sharpen,
            despeckle: self.despeckle,
            deskew: self.deskew,
        }
    }
}

#[derive(Default)]
pub struct ScanCleanProgress {
    pub done: usize,
    pub total: usize,
    pub result: Option<Result<ScanCleanResult, String>>,
    pub cancel: bool,
}

pub struct ScanCleanRun {
    pub doc: DocId,
    pub progress: Arc<Mutex<ScanCleanProgress>>,
    pub then_ocr_pages: Option<Vec<usize>>,
}

pub(crate) fn body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> (bool, bool) {
    let pages = app.active_ids().and_then(|(_, id)| app.session.get(id)).map_or(1, |d| d.info.pages.len().max(1));
    let ocr_available = pdfcraft_engine::ocr::available();
    let d = &mut app.scan_clean_draft;
    d.to = d.to.clamp(1, pages);
    d.from = d.from.clamp(1, d.to);

    ui.label(egui::RichText::new(tl!("Enhance scanned file")).font(theme::semibold(18.0)));
    ui.label(
        egui::RichText::new("Clean up scanned pages in place while keeping existing text layers, comments and links.").small().color(t.text_muted),
    );
    ui.add_space(8.0);

    let group = |ui: &mut egui::Ui, title: &str, body: &mut dyn FnMut(&mut egui::Ui)| {
        ui.label(egui::RichText::new(tl!(title)).font(theme::semibold(13.0)));
        egui::Frame::new().fill(t.hover).corner_radius(egui::CornerRadius::same(6)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
        ui.add_space(8.0);
    };

    group(ui, "Pages", &mut |ui| {
        widgets::radio_value(ui, &mut d.pages, OcrPages::All, tl!("All pages"));
        widgets::radio_value(ui, &mut d.pages, OcrPages::Current, tl!("Current page"));
        ui.horizontal(|ui| {
            widgets::radio_value(ui, &mut d.pages, OcrPages::Range, tl!("From"));
            let on = d.pages == OcrPages::Range;
            ui.add_enabled(on, egui::DragValue::new(&mut d.from).range(1..=pages));
            ui.label(tl!("to"));
            ui.add_enabled(on, egui::DragValue::new(&mut d.to).range(1..=pages));
        });
    });

    group(ui, "Settings", &mut |ui| {
        ui.horizontal(|ui| {
            for (look, label) in [
                (Look::Colour, tl!("Colour")),
                (Look::Greyscale, tl!("Greyscale")),
                (Look::BlackWhite, tl!("Black and white")),
                (Look::Original, tl!("Original")),
            ] {
                if ui.add(egui::Button::selectable(d.look == look, label)).clicked() {
                    d.look = look;
                }
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(tl!("Clean-up"));
            ui.spacing_mut().slider_width = 220.0;
            ui.add_enabled(d.look != Look::Original, egui::Slider::new(&mut d.level, 0..=MAX_LEVEL));
        });
        ui.add_space(4.0);
        ui.add(widgets::checkbox(&mut d.deskew, "Auto-deskew crooked pages"));
        ui.add(widgets::checkbox(&mut d.remove_edge_shadows, "Remove dark scanner borders & edge shadows"));
        ui.add(widgets::checkbox(&mut d.sharpen, "Sharpen text edges"));
        ui.add(widgets::checkbox(&mut d.despeckle, "Despeckle dust & noise"));
        if ocr_available {
            ui.separator();
            ui.add(widgets::checkbox(&mut d.then_ocr, "Recognize text (OCR) immediately after enhancing"));
        }
    });

    ui.add_space(4.0);
    let (mut go, mut cancel) = (false, false);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::pill_button(ui, tl!("Enhance scanned file"), true).clicked() {
                go = true;
            }
            if widgets::pill_button(ui, tl!("Cancel"), false).clicked() {
                cancel = true;
            }
        });
    });
    (go, cancel)
}

impl PdfCraftApp {
    /// Start in-place enhancement of scanned pages on a background worker thread.
    pub fn start_scan_clean(&mut self) {
        if self.scan_clean_run.is_some() {
            self.notify("Scan enhancement is already running");
            return;
        }
        let Some((vi, id)) = self.active_ids() else { return };
        let d = &self.scan_clean_draft;
        let pages: Vec<usize> = match d.pages {
            OcrPages::All => Vec::new(),
            OcrPages::Current => vec![self.views[vi].current],
            OcrPages::Range => (d.from.saturating_sub(1)..d.to).collect(),
        };
        let settings = d.settings();
        let then_ocr_pages = (d.then_ocr && pdfcraft_engine::ocr::available()).then(|| pages.clone());
        let job = match self.session.scan_clean_job(id, &pages, settings) {
            Ok(j) => j,
            Err(e) => {
                self.notify_error(e);
                return;
            }
        };
        let total = job.total_images();
        if total == 0 {
            self.notify("No scanned page images were found in the selected pages");
            return;
        }
        let progress = Arc::new(Mutex::new(ScanCleanProgress { total, ..Default::default() }));
        let p = progress.clone();
        let work = move || {
            let res = job
                .run(|done, total| {
                    let Ok(mut s) = p.lock() else { return false };
                    s.done = done;
                    s.total = total;
                    !s.cancel
                })
                .map_err(|e| e.to_string());
            if let Ok(mut s) = p.lock() {
                s.result = Some(res);
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        if self.run_inline {
            work();
        } else {
            std::thread::Builder::new().name("pdfcraft-scan-clean".into()).spawn(work).ok();
        }
        #[cfg(target_arch = "wasm32")]
        work();
        self.scan_clean_run = Some(ScanCleanRun { doc: id, progress, then_ocr_pages });
        self.poll_scan_clean();
    }

    pub(crate) fn poll_scan_clean(&mut self) {
        let Some(run) = self.scan_clean_run.as_ref() else { return };
        let (doc, progress) = (run.doc, run.progress.clone());
        let Ok(mut s) = progress.lock() else { return };
        let Some(result) = s.result.take() else {
            let msg = format!("Enhancing scan… image {} of {}", (s.done + 1).min(s.total.max(1)), s.total.max(1));
            drop(s);
            if self.toast.as_ref().is_none_or(|t| t.0 != msg) {
                self.notify(msg);
            }
            if let Some(ctx) = &self.ctx {
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
            }
            return;
        };
        drop(s);
        let then_ocr_pages = self.scan_clean_run.take().and_then(|r| r.then_ocr_pages);
        let cleaned = match result {
            Ok(r) => r,
            Err(e) => {
                self.notify_error(e);
                return;
            }
        };
        match self.session.apply_scan_clean(doc, cleaned) {
            Ok(report) => {
                if let Some(info) = self.session.get(doc).map(|d| d.info.clone())
                    && let Some(view) = self.views.iter_mut().find(|v| v.id == doc)
                {
                    view.document_changed(&info);
                }
                let msg = if report.pages_cleaned == 1 {
                    format!("Enhanced 1 scanned page ({} image{})", report.images_cleaned, if report.images_cleaned == 1 { "" } else { "s" })
                } else {
                    format!("Enhanced {} scanned pages ({} images)", report.pages_cleaned, report.images_cleaned)
                };
                self.notify(msg);
                if let Some(ocr_pages) = then_ocr_pages {
                    let settings = self.ocr_draft.settings();
                    self.run_ocr_for_doc(doc, &ocr_pages, settings);
                }
            }
            Err(e) => self.notify_error(e),
        }
    }
}
