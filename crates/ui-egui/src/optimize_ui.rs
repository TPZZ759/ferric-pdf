//! Optimize PDF ▸ Advanced optimization (Acrobat's PDF Optimizer): Quick Presets
//! (**Email (≤ 5 MB)**, **Balanced (150 DPI)**, **Print (300 DPI)**) with live estimated output
//! size, plus Images, Discard Objects, Discard User Data and Clean Up panels. The result is saved
//! as a copy, like Reduce File Size.
//!
//! The optimization (this dialog's, or Reduce File Size's fixed choices) runs on a worker thread
//! and shows its progress in a notice with a bar and a Cancel button; the copy is saved once it
//! is done.

use std::sync::{Arc, Mutex};

use egui::{Align, Color32, CornerRadius, Layout, Rect, Sense, Stroke, pos2, vec2};
use pdfcraft_engine::optimize::{Compression, ImageSettings, QUALITIES, Settings};
use pdfcraft_engine::optimizer::{OptimizeStage, Optimized};
use pdfcraft_engine::{DocId, EditError, Hidden, OptimizeReport};

use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, icons, widgets};

/// Common corporate email attachment ceiling targeted by the **Email (≤ 5 MB)** preset.
pub const EMAIL_LIMIT_BYTES: usize = 5 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimizeTab {
    Images,
    DiscardObjects,
    DiscardUserData,
    CleanUp,
}

/// 1-click optimization preset shown in the Quick Presets card row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimizePreset {
    /// Aggressive web/email compression aimed at staying under 5 MB.
    Email,
    /// Everyday 150 DPI sharing (matches Acrobat's Reduce File Size balance).
    Balanced,
    /// High-fidelity 300 DPI output for print and archival review.
    Print,
}

impl OptimizePreset {
    pub const ALL: [Self; 3] = [Self::Email, Self::Balanced, Self::Print];

    pub fn title(self) -> &'static str {
        match self {
            Self::Email => "Email (≤ 5 MB)",
            Self::Balanced => "Balanced (150 DPI)",
            Self::Print => "Print (300 DPI)",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Email => "96 DPI · Compact JPEG",
            Self::Balanced => "150 DPI · Everyday share",
            Self::Print => "300 DPI · High quality",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Email => "send",
            Self::Balanced => "sliders-horizontal",
            Self::Print => "printer",
        }
    }

    /// Exact [`Settings`] and [`Hidden`] discard categories configured by this preset.
    pub fn config(self) -> (Settings, Vec<Hidden>) {
        match self {
            Self::Email => {
                let img = ImageSettings { downsample: true, target_ppi: 96.0, above_ppi: 120.0, compression: Compression::Jpeg(45) };
                let settings = Settings {
                    color: img,
                    gray: img,
                    discard_thumbnails: true,
                    discard_alternate_images: true,
                    discard_tags: false,
                    discard_print_settings: true,
                    flate_unencoded: true,
                    remove_invalid_links: true,
                    remove_unreferenced_dests: true,
                };
                (settings, vec![Hidden::Metadata, Hidden::PrivateData])
            }
            Self::Balanced => (Settings::default(), Vec::new()),
            Self::Print => {
                let img = ImageSettings { downsample: true, target_ppi: 300.0, above_ppi: 450.0, compression: Compression::Jpeg(80) };
                let settings = Settings {
                    color: img,
                    gray: img,
                    discard_thumbnails: true,
                    discard_alternate_images: false,
                    discard_tags: false,
                    discard_print_settings: false,
                    flate_unencoded: true,
                    remove_invalid_links: true,
                    remove_unreferenced_dests: false,
                };
                (settings, Vec::new())
            }
        }
    }

    /// Configure `draft` in one click.
    pub fn apply(self, draft: &mut OptimizeDraft) {
        let (settings, discard) = self.config();
        draft.settings = settings;
        draft.discard = discard;
    }

    /// Return whichever preset matches `draft`'s current settings, or `None` if customized.
    pub fn matches(draft: &OptimizeDraft) -> Option<Self> {
        Self::ALL.into_iter().find(|p| {
            let (settings, discard) = p.config();
            draft.settings == settings && draft.discard.len() == discard.len() && discard.iter().all(|h| draft.discard.contains(h))
        })
    }
}

/// Live estimated output size displayed beneath the Quick Presets card row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SizeEstimate {
    pub source_bytes: usize,
    pub estimated_bytes: usize,
    /// Estimated percentage reduction (`0.0..=95.0`).
    pub reduction_percent: f32,
    /// Whether `estimated_bytes <= EMAIL_LIMIT_BYTES` (5 MB).
    pub fits_email_limit: bool,
}

fn image_retention_factor(img: &ImageSettings) -> f64 {
    let ppi_factor = if img.downsample {
        let ppi = img.target_ppi.clamp(36.0, 600.0);
        // Relative to a typical 300 ppi source scan; capped at 1.0 so high targets never inflate estimates.
        (ppi / 300.0).powf(1.15).clamp(0.16, 1.0)
    } else {
        1.0
    };
    let codec_factor = match img.compression {
        Compression::Jpeg(q) => {
            let norm = f64::from(q.clamp(1, 100)) / 100.0;
            0.28 + 0.67 * norm.powf(1.25)
        }
        Compression::Flate => 0.88,
        Compression::Retain => 1.0,
    };
    (ppi_factor * codec_factor).clamp(0.14, 1.0)
}

/// Compute the estimated retention ratio (`0.12..=1.0`) for the current `OptimizeDraft`.
pub fn estimate_retention_ratio(draft: &OptimizeDraft) -> f64 {
    let s = &draft.settings;
    // Assume typical office/scanned PDF payload mix: ~72% image streams, ~28% structure/text/overhead.
    let img_ratio = 0.65 * image_retention_factor(&s.color) + 0.35 * image_retention_factor(&s.gray);
    let mut overhead = 0.28;
    if s.discard_thumbnails {
        overhead -= 0.03;
    }
    if s.discard_alternate_images {
        overhead -= 0.02;
    }
    if s.discard_tags {
        overhead -= 0.02;
    }
    if s.discard_print_settings {
        overhead -= 0.01;
    }
    if s.flate_unencoded {
        overhead -= 0.04;
    }
    if s.remove_invalid_links || s.remove_unreferenced_dests {
        overhead -= 0.01;
    }
    let discard_bonus = (draft.discard.len().min(6) as f64) * 0.02;
    (0.72 * img_ratio + overhead - discard_bonus).clamp(0.12, 1.0)
}

/// Estimate the output size in bytes for a PDF of `source_bytes` using `draft`'s settings.
pub fn estimate_output_size(source_bytes: usize, draft: &OptimizeDraft) -> SizeEstimate {
    if source_bytes == 0 {
        return SizeEstimate { source_bytes: 0, estimated_bytes: 0, reduction_percent: 0.0, fits_email_limit: true };
    }
    let ratio = estimate_retention_ratio(draft);
    let estimated_bytes = ((source_bytes as f64) * ratio).round().clamp(1.0, source_bytes as f64) as usize;
    let reduction_percent = ((1.0 - (estimated_bytes as f64 / source_bytes as f64)) * 100.0).clamp(0.0, 95.0) as f32;
    SizeEstimate { source_bytes, estimated_bytes, reduction_percent, fits_email_limit: estimated_bytes <= EMAIL_LIMIT_BYTES }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OptimizeDraft {
    pub tab: OptimizeTab,
    pub settings: Settings,
    /// Remove Hidden Information categories to discard.
    pub discard: Vec<Hidden>,
    /// "Audit space usage…" was pressed.
    pub audit: bool,
    /// Active document's current file size in bytes (optional; populated when available for live
    /// output size estimation).
    pub source_bytes: Option<usize>,
}

impl Default for OptimizeDraft {
    fn default() -> Self {
        Self { tab: OptimizeTab::Images, settings: Settings::default(), discard: Vec::new(), audit: false, source_bytes: None }
    }
}

/// Progress of a background optimization: the stage, the result once finished, and a cancel
/// request.
#[derive(Default)]
pub struct OptimizeProgress {
    pub stage: OptimizeStage,
    pub result: Option<Result<Optimized, EditError>>,
    pub cancel: bool,
}

/// Which command started an optimization: they save under different names, and only the
/// Optimizer's notice lists what it did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimizeKind {
    /// Reduce File Size (Acrobat's defaults).
    Reduce,
    /// Optimize PDF ▸ Advanced optimization (the dialog's choices).
    Advanced,
}

impl OptimizeKind {
    /// The suffix of the saved copy's name ("notes (reduced).pdf").
    pub(crate) fn suffix(self) -> &'static str {
        match self {
            OptimizeKind::Reduce => "reduced",
            OptimizeKind::Advanced => "optimized",
        }
    }
}

pub struct OptimizeRun {
    pub doc: DocId,
    pub kind: OptimizeKind,
    pub progress: Arc<Mutex<OptimizeProgress>>,
}

/// The notice's text for a stage.
fn stage_label(stage: OptimizeStage) -> String {
    match stage {
        OptimizeStage::Discarding => tl!("Optimizing… removing user data").to_string(),
        OptimizeStage::Images { done, total } => crate::i18n::fmt(
            tl!("Optimizing… image {d} of {t}"),
            &[("d", &(done + 1).min(total.max(1)).to_string()), ("t", &total.max(1).to_string())],
        ),
        OptimizeStage::CleaningUp => tl!("Optimizing… cleaning up").to_string(),
        OptimizeStage::Merging => tl!("Optimizing… merging identical objects").to_string(),
        OptimizeStage::Writing => tl!("Optimizing… writing the copy").to_string(),
    }
}

/// What the saved notice adds after the size: images optimized and items discarded.
fn summary(r: &OptimizeReport) -> String {
    let o = &r.optimize;
    let lang = crate::i18n::current();
    let mut parts = Vec::new();
    let images = o.images_resampled + o.images_recompressed;
    if images > 0 {
        parts.push(crate::i18n::trn(lang, images as u64, "{n} image optimized", "{n} images optimized"));
    }
    let discarded: usize = r.discarded.iter().map(|(_, n)| n).sum();
    if discarded > 0 {
        parts.push(crate::i18n::trn(lang, discarded as u64, "{n} item discarded", "{n} items discarded"));
    }
    if parts.is_empty() { String::new() } else { format!("; {}", parts.join(", ")) }
}

fn preset_cards(ui: &mut egui::Ui, d: &mut OptimizeDraft, source_bytes: Option<usize>, t: &Tokens) {
    ui.label(egui::RichText::new("Quick Presets").font(theme::semibold(12.5)).color(t.text_muted));
    ui.add_space(4.0);
    let active_preset = OptimizePreset::matches(d);
    let mut clicked_preset: Option<OptimizePreset> = None;

    let card_w = ((ui.available_width() - 16.0) / 3.0).clamp(132.0, 178.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
        for preset in OptimizePreset::ALL {
            let selected = active_preset == Some(preset);
            let (rect, resp) = ui.allocate_exact_size(vec2(card_w, 56.0), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, preset.title()));
            let press = theme::Press::track(ui, &resp);
            let fill = if selected { t.accent_soft } else { press.fill(t.card, t.hover, t.pressed) };
            let stroke = if selected {
                Stroke::new(1.75, t.accent)
            } else if resp.hovered() {
                Stroke::new(1.0, t.text_muted)
            } else {
                Stroke::new(1.0, t.border)
            };
            let body = rect.translate(press.offset());
            ui.painter().rect(body, CornerRadius::same(8), fill, stroke, egui::StrokeKind::Inside);

            let icon_col = if selected { t.accent_text } else { t.icon };
            icons::paint(ui, Rect::from_min_size(pos2(body.left() + 9.0, body.top() + 10.0), vec2(15.0, 15.0)), preset.icon(), 14.0, icon_col);
            let max_title_w = (body.width() - 34.0).max(40.0);
            widgets::paint_left(
                ui,
                pos2(body.left() + 28.0, body.top() + 17.5),
                preset.title(),
                theme::semibold(12.0),
                if selected { t.accent_text } else { t.text },
                max_title_w,
            );
            widgets::paint_left(
                ui,
                pos2(body.left() + 10.0, body.top() + 39.0),
                preset.subtitle(),
                theme::regular(10.5),
                t.text_muted,
                (body.width() - 18.0).max(40.0),
            );
            if theme::hand(resp).clicked() {
                clicked_preset = Some(preset);
            }
        }
    });

    if let Some(preset) = clicked_preset {
        preset.apply(d);
    }

    // Live estimated output size strip.
    ui.add_space(6.0);
    let est_fill = t.hover.gamma_multiply(0.7);
    egui::Frame::new()
        .fill(est_fill)
        .stroke(Stroke::new(1.0, t.divider))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| match source_bytes.filter(|&b| b > 0) {
                Some(bytes) => {
                    let est = estimate_output_size(bytes, d);
                    let src_str = crate::panels::human_size(est.source_bytes);
                    let out_str = crate::panels::human_size(est.estimated_bytes);
                    let pct = est.reduction_percent.round() as i32;
                    ui.label(
                        egui::RichText::new(format!("Estimated output: ~{out_str} (from {src_str}, -{pct}%)"))
                            .font(theme::medium(12.0))
                            .color(t.text),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (badge_text, badge_col) = if est.fits_email_limit {
                            ("Email-ready (≤ 5 MB)", Color32::from_rgb(0x15, 0x7A, 0x3B))
                        } else {
                            ("Over 5 MB email limit", Color32::from_rgb(0xB4, 0x53, 0x09))
                        };
                        ui.label(egui::RichText::new(badge_text).font(theme::semibold(11.5)).color(badge_col));
                    });
                }
                None => {
                    let pct = ((1.0 - estimate_retention_ratio(d)) * 100.0).round().clamp(0.0, 95.0) as i32;
                    let mode_name = OptimizePreset::matches(d).map_or("Custom settings", OptimizePreset::title);
                    ui.label(egui::RichText::new(format!("Estimated size reduction: ~{pct}% ({mode_name})")).font(theme::medium(12.0)).color(t.text));
                }
            });
        });
}

fn image_row(ui: &mut egui::Ui, id: &str, title: &str, s: &mut ImageSettings) {
    ui.label(egui::RichText::new(tl!(title)).font(theme::semibold(13.0)));
    ui.horizontal(|ui| {
        ui.add(widgets::checkbox(&mut s.downsample, tl!("Bicubic downsampling to")));
        ui.add_enabled(s.downsample, egui::DragValue::new(&mut s.target_ppi).range(9.0..=2400.0).suffix(" ppi"));
        ui.label(tl!("for images above"));
        ui.add_enabled(s.downsample, egui::DragValue::new(&mut s.above_ppi).range(9.0..=2400.0).suffix(" ppi"));
    });
    s.above_ppi = s.above_ppi.max(s.target_ppi);
    ui.horizontal(|ui| {
        ui.label(tl!("Compression"));
        let label = match s.compression {
            Compression::Jpeg(_) => "JPEG",
            Compression::Flate => tl!("ZIP"),
            Compression::Retain => tl!("Retain existing"),
        };
        egui::ComboBox::from_id_salt((id, "compression")).selected_text(label).show_ui(ui, |ui| {
            let q = match s.compression {
                Compression::Jpeg(q) => q,
                _ => 60,
            };
            ui.selectable_value(&mut s.compression, Compression::Jpeg(q), "JPEG");
            ui.selectable_value(&mut s.compression, Compression::Flate, tl!("ZIP"));
            ui.selectable_value(&mut s.compression, Compression::Retain, tl!("Retain existing"));
        });
        if let Compression::Jpeg(q) = &mut s.compression {
            ui.label(tl!("Quality"));
            let name = QUALITIES.iter().min_by_key(|(_, v)| (*v as i32 - *q as i32).abs()).map_or(tl!("Medium"), |(n, _)| tl!(n));
            egui::ComboBox::from_id_salt((id, "quality")).selected_text(name).show_ui(ui, |ui| {
                for (n, v) in QUALITIES {
                    ui.selectable_value(q, v, tl!(n));
                }
            });
        }
    });
    ui.add_space(8.0);
}

fn discard_box(ui: &mut egui::Ui, list: &mut Vec<Hidden>, h: Hidden, label: &str) {
    let mut on = list.contains(&h);
    if ui.add(widgets::checkbox(&mut on, tl!(label))).changed() {
        if on {
            list.push(h);
        } else {
            list.retain(|x| *x != h);
        }
    }
}

/// Draw the PDF Optimizer dialog, optionally passing the active document's current byte size for
/// the live output size estimator; returns `(ok, cancel)`.
pub fn body_with_size(ui: &mut egui::Ui, d: &mut OptimizeDraft, source_bytes: Option<usize>, t: &Tokens) -> (bool, bool) {
    ui.label(egui::RichText::new(tl!("PDF Optimizer")).font(theme::semibold(18.0)));
    ui.add_space(8.0);
    preset_cards(ui, d, source_bytes, t);
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        for (tab, label) in [
            (OptimizeTab::Images, tl!("Images")),
            (OptimizeTab::DiscardObjects, tl!("Discard Objects")),
            (OptimizeTab::DiscardUserData, tl!("Discard User Data")),
            (OptimizeTab::CleanUp, tl!("Clean Up")),
        ] {
            if widgets::mode_tab(ui, label, d.tab == tab).clicked() {
                d.tab = tab;
            }
        }
    });
    ui.separator();
    ui.add_space(6.0);
    let s = &mut d.settings;
    match d.tab {
        OptimizeTab::Images => {
            image_row(ui, "color", "Color Images", &mut s.color);
            image_row(ui, "gray", "Grayscale Images", &mut s.gray);
            ui.label(
                egui::RichText::new(tl!("Each image is measured where pages draw it; an image is replaced only if the result is smaller."))
                    .small()
                    .color(t.text_muted),
            );
        }
        OptimizeTab::DiscardObjects => {
            discard_box(ui, &mut d.discard, Hidden::LinksActionsScripts, "Discard all links, actions and JavaScript");
            ui.add(widgets::checkbox(&mut s.discard_alternate_images, tl!("Discard alternate images")));
            ui.add(widgets::checkbox(&mut s.discard_thumbnails, tl!("Discard embedded page thumbnails")));
            ui.add(widgets::checkbox(&mut s.discard_tags, tl!("Discard document tags")));
            ui.add(widgets::checkbox(&mut s.discard_print_settings, tl!("Discard embedded print settings")));
            discard_box(ui, &mut d.discard, Hidden::Bookmarks, "Discard bookmarks");
            discard_box(ui, &mut d.discard, Hidden::FormFields, "Flatten form fields");
            discard_box(ui, &mut d.discard, Hidden::HiddenLayers, "Discard hidden layer content");
        }
        OptimizeTab::DiscardUserData => {
            discard_box(ui, &mut d.discard, Hidden::Comments, "Discard all comments, forms and multimedia");
            discard_box(ui, &mut d.discard, Hidden::Metadata, "Discard document information and metadata");
            discard_box(ui, &mut d.discard, Hidden::Attachments, "Discard all object data (file attachments)");
            discard_box(ui, &mut d.discard, Hidden::PrivateData, "Discard private data of other applications");
            discard_box(ui, &mut d.discard, Hidden::HiddenText, "Discard hidden text");
        }
        OptimizeTab::CleanUp => {
            ui.add(widgets::checkbox(&mut s.flate_unencoded, tl!("Use Flate to encode streams that are not encoded")));
            ui.add(widgets::checkbox(&mut s.remove_invalid_links, tl!("Remove invalid links and bookmarks")));
            ui.add(widgets::checkbox(&mut s.remove_unreferenced_dests, tl!("Remove unreferenced named destinations")));
            ui.add_enabled(false, widgets::checkbox(&mut true, tl!("Compress document structure (object streams)")));
            ui.add_enabled(false, widgets::checkbox(&mut true, tl!("Remove unused objects and merge identical ones")));
        }
    }
    ui.add_space(12.0);
    let (mut ok, mut cancel) = (false, false);
    ui.horizontal(|ui| {
        if widgets::pill_button(ui, tl!("Audit space usage…"), false).clicked() {
            d.audit = true;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::pill_button(ui, tl!("OK"), true).clicked() {
                ok = true;
            }
            if widgets::pill_button(ui, tl!("Cancel"), false).clicked() {
                cancel = true;
            }
        });
    });
    (ok, cancel)
}

/// Draw the dialog; returns (ok, cancel).
pub(crate) fn body(ui: &mut egui::Ui, d: &mut OptimizeDraft, t: &Tokens) -> (bool, bool) {
    body_with_size(ui, d, d.source_bytes, t)
}

/// Audit Space Usage: bytes and share of the file per kind of content.
pub(crate) fn audit_body(ui: &mut egui::Ui, rows: &[pdfcraft_engine::optimize::SpaceUse], t: &Tokens) -> bool {
    ui.label(egui::RichText::new(tl!("Space Audit")).font(crate::theme::semibold(18.0)));
    ui.add_space(8.0);
    egui::Grid::new("space-audit").num_columns(3).striped(true).spacing([24.0, 4.0]).show(ui, |ui| {
        for h in [tl!("Description"), tl!("Bytes"), tl!("Percentage")] {
            ui.label(egui::RichText::new(h).color(t.text_muted));
        }
        ui.end_row();
        let total: u64 = rows.iter().map(|r| r.bytes).sum();
        for r in rows.iter().filter(|r| r.bytes > 0) {
            // "Patterns" also names the redaction search patterns ("模式"); the audit's PDF
            // graphics objects need their own key.
            let category = if r.category == pdfcraft_engine::optimize::SpaceCategory::Patterns {
                tl!("Patterns (graphics objects)").to_string()
            } else {
                tl!(r.category.label()).to_string()
            };
            ui.label(category);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(r.bytes.to_string()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(format!("{:.2}%", r.percent)));
            ui.end_row();
        }
        ui.label(egui::RichText::new(tl!("Total")).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(egui::RichText::new(total.to_string()).strong()));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(egui::RichText::new("100.00%").strong()));
        ui.end_row();
    });
    ui.add_space(12.0);
    let mut ok = false;
    ui.horizontal(|ui| ui.with_layout(Layout::right_to_left(Align::Center), |ui| ok = widgets::pill_button(ui, tl!("OK"), true).clicked()));
    ok
}

impl PdfCraftApp {
    /// Optimize PDF with the dialog's choices on a worker thread; the copy is saved when done.
    pub fn optimize_with_draft(&mut self) {
        let (settings, discard) = (self.optimize_draft.settings.clone(), self.optimize_draft.discard.clone());
        self.start_optimize(OptimizeKind::Advanced, &settings, &discard);
    }

    /// Run an optimization of the active document on a worker thread (inline in tests and on
    /// the web), showing its progress; the copy is saved when it is done.
    pub(crate) fn start_optimize(&mut self, kind: OptimizeKind, settings: &Settings, discard: &[Hidden]) {
        // What's typed in a form field is part of the document (#166).
        if !self.commit_form_typing() {
            return;
        }
        let Some((_, id)) = self.active_ids() else { return };
        if self.optimize_run.is_some() {
            self.notify_tr("Optimization is already running");
            return;
        }
        let job = match self.session.optimize_job(id, settings, discard) {
            Ok(job) => job,
            Err(e) => return self.save_optimized(id, kind, Err(e)),
        };
        let progress = Arc::new(Mutex::new(OptimizeProgress::default()));
        let p = progress.clone();
        let work = move || {
            let result = job.run(|stage| {
                let Ok(mut s) = p.lock() else { return false };
                s.stage = stage;
                !s.cancel
            });
            if let Ok(mut s) = p.lock() {
                s.result = Some(result);
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        if self.run_inline {
            work();
        } else if let Err(e) = std::thread::Builder::new().name("pdfcraft-optimize".into()).spawn(work) {
            // No worker: report the failure instead of waiting for a result that never comes.
            if let Ok(mut s) = progress.lock() {
                s.result = Some(Err(EditError::Optimize(e.to_string())));
            }
        }
        #[cfg(target_arch = "wasm32")]
        work();
        self.optimize_run = Some(OptimizeRun { doc: id, kind, progress });
        self.poll_optimize();
    }

    /// Stop a running optimization (nothing is saved).
    pub fn cancel_optimize(&mut self) {
        if let Some(r) = &self.optimize_run
            && let Ok(mut s) = r.progress.lock()
        {
            s.cancel = true;
        }
    }

    /// Show progress; save the copy once the worker is done.
    pub(crate) fn poll_optimize(&mut self) {
        let Some(run) = self.optimize_run.as_ref() else { return };
        let (doc, kind, progress) = (run.doc, run.kind, run.progress.clone());
        let Ok(mut s) = progress.lock() else {
            // The worker panicked while holding the lock: it will never report back.
            self.optimize_run = None;
            self.progress_notice = None;
            self.notify_tr("Couldn't optimize the file");
            return;
        };
        let Some(result) = s.result.take() else {
            let cancelling = s.cancel;
            let stage = s.stage;
            drop(s);
            let label = if cancelling { tl!("Cancelling…").to_string() } else { stage_label(stage) };
            self.progress_notice = Some(crate::widgets::ProgressNotice { label, fraction: stage.fraction(), cancellable: !cancelling });
            if let Some(ctx) = &self.ctx {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
            return;
        };
        drop(s);
        self.optimize_run = None;
        self.progress_notice = None;
        match result {
            Err(EditError::Cancelled) => self.notify_tr("Optimization cancelled"),
            result => {
                let result = result.map(|(b, r)| {
                    let detail = if kind == OptimizeKind::Advanced { summary(&r) } else { String::new() };
                    (b, detail)
                });
                self.save_optimized(doc, kind, result);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;

    #[test]
    fn quick_presets_configure_draft_and_estimate_monotonically() {
        let mut draft = OptimizeDraft::default();
        assert_eq!(OptimizePreset::matches(&draft), Some(OptimizePreset::Balanced));

        let src = 12 * 1024 * 1024; // 12 MB scan

        OptimizePreset::Email.apply(&mut draft);
        assert_eq!(OptimizePreset::matches(&draft), Some(OptimizePreset::Email));
        assert_eq!(draft.settings.color.target_ppi, 96.0);
        assert!(draft.discard.contains(&Hidden::Metadata));
        let est_email = estimate_output_size(src, &draft);
        assert!(est_email.fits_email_limit, "12 MB scan under Email preset should estimate <= 5 MB: {est_email:?}");

        OptimizePreset::Balanced.apply(&mut draft);
        assert_eq!(OptimizePreset::matches(&draft), Some(OptimizePreset::Balanced));
        assert_eq!(draft.settings.color.target_ppi, 150.0);
        let est_balanced = estimate_output_size(src, &draft);

        OptimizePreset::Print.apply(&mut draft);
        assert_eq!(OptimizePreset::matches(&draft), Some(OptimizePreset::Print));
        assert_eq!(draft.settings.color.target_ppi, 300.0);
        let est_print = estimate_output_size(src, &draft);

        assert!(est_email.estimated_bytes < est_balanced.estimated_bytes);
        assert!(est_balanced.estimated_bytes < est_print.estimated_bytes);
        assert!(est_print.estimated_bytes <= src);

        // Manual tweak transitions out of exact preset match.
        draft.settings.color.target_ppi = 200.0;
        assert_eq!(OptimizePreset::matches(&draft), None);
    }

    #[test]
    fn clicking_preset_cards_updates_draft_and_live_estimate_in_ui() {
        let mut ready = false;
        let mut h = Harness::builder().with_size(vec2(640.0, 520.0)).build_ui_state(
            move |ui, draft: &mut OptimizeDraft| {
                if !ready {
                    ready = true;
                    ui.ctx().set_fonts(theme::font_definitions());
                    egui_extras::install_image_loaders(ui.ctx());
                    theme::apply(ui.ctx(), theme::ThemeKind::Light);
                    return;
                }
                let t = Tokens::get(ui.ctx());
                let _ = body_with_size(ui, draft, Some(10 * 1024 * 1024), &t);
            },
            OptimizeDraft::default(),
        );
        h.run_steps(3);

        h.get_by_label("Email (≤ 5 MB)").click();
        h.run_steps(1);
        assert_eq!(OptimizePreset::matches(h.state()), Some(OptimizePreset::Email));
        h.get_by_label("Email-ready (≤ 5 MB)");

        h.get_by_label("Print (300 DPI)").click();
        h.run_steps(1);
        assert_eq!(OptimizePreset::matches(h.state()), Some(OptimizePreset::Print));
    }

    #[test]
    fn the_progress_card_shows_the_stage_and_cancels() {
        let progress = Arc::new(Mutex::new(OptimizeProgress { stage: OptimizeStage::Images { done: 3, total: 10 }, ..Default::default() }));
        let p = progress.clone();
        let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).build_eframe(move |_cc| {
            let mut app = PdfCraftApp::new();
            app.set_option("language", "en").unwrap();
            app.open_bytes("notes.txt", None, b"hello".to_vec()).unwrap();
            let (_, doc) = app.active_ids().unwrap();
            app.optimize_run = Some(OptimizeRun { doc, kind: OptimizeKind::Advanced, progress: p });
            app.notify("Saved notes.pdf");
            app
        });
        // 1.5 s (kittest steps a quarter second): the bar has eased in, the toast still shows.
        h.run_steps(6);
        if let Ok(path) = std::env::var("PDFCRAFT_OPTIMIZE_PROGRESS_SHOT") {
            h.render().unwrap().save(path).unwrap();
        }
        h.get_by_label("Optimizing… image 4 of 10");
        let shown = h.state().progress_notice.clone().unwrap();
        assert!((shown.fraction - 0.275).abs() < 1e-4, "{shown:?}");
        assert!(shown.cancellable);

        h.get_by_label("Cancel").click();
        h.run_steps(2);
        assert!(progress.lock().unwrap().cancel, "the worker is asked to stop");
        h.get_by_label("Cancelling…");
        assert!(h.query_by_label("Cancel").is_none(), "Cancel is not offered twice");

        // The worker stops and reports back.
        progress.lock().unwrap().result = Some(Err(EditError::Cancelled));
        h.run_steps(2);
        assert!(h.state().optimize_run.is_none() && h.state().progress_notice.is_none());
        assert_eq!(h.state().toast.as_ref().map(|t| t.0.as_str()), Some("Optimization cancelled"));
    }

    #[test]
    fn a_second_run_is_refused_while_one_is_going() {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("notes.txt", None, b"hello".to_vec()).unwrap();
        let (_, doc) = app.active_ids().unwrap();
        app.optimize_run = Some(OptimizeRun { doc, kind: OptimizeKind::Reduce, progress: Arc::default() });
        app.optimize_with_draft();
        assert_eq!(app.toast.as_ref().map(|t| t.0.as_str()), Some("Optimization is already running"));
    }
}
