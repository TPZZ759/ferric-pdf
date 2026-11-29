//! Clean Polish & Export (Zero Metadata) dialog and verified export workflow.
//!
//! Exports a privacy-sanitized, single-revision PDF with zero `/Info`, zero `/ModDate`, zero XMP
//! streams, zero embedded JPEG/JP2 EXIF/IPTC/COM metadata, zero internal editor markers,
//! normalized resource names, consolidated single content streams, optional uniform page flatten,
//! and a mandatory post-write byte-level [`PolishAudit`] verification receipt.

use egui::{Align, Color32, CornerRadius, Layout, Stroke};
use pdfcraft_engine::polish::{PolishAudit, PolishOptions, PolishReport, PolishSettings};

use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, icons, widgets};

/// Quick profile presets for the Clean Polish dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolishPreset {
    Standard,
    Maximum,
    Uniform300,
}

/// Persisted Clean Polish dialog choices.
#[derive(Clone, Debug, PartialEq)]
pub struct PolishDraft {
    pub preset: PolishPreset,
    pub keep_searchable_text: bool,
    pub strip_bookmarks: bool,
    pub flatten_annotations_and_forms: bool,
    pub strip_image_metadata: bool,
    /// `0` = off (preserve vectors/text), otherwise `200`, `300`, or `600`.
    pub uniform_flatten_dpi: u32,
}

impl Default for PolishDraft {
    fn default() -> Self {
        Self {
            preset: PolishPreset::Standard,
            keep_searchable_text: true,
            strip_bookmarks: false,
            flatten_annotations_and_forms: true,
            strip_image_metadata: true,
            uniform_flatten_dpi: 0,
        }
    }
}

impl PolishDraft {
    pub fn apply_preset(&mut self, preset: PolishPreset) {
        self.preset = preset;
        match preset {
            PolishPreset::Standard => {
                self.keep_searchable_text = true;
                self.strip_bookmarks = false;
                self.flatten_annotations_and_forms = true;
                self.strip_image_metadata = true;
                self.uniform_flatten_dpi = 0;
            }
            PolishPreset::Maximum => {
                self.keep_searchable_text = false;
                self.strip_bookmarks = true;
                self.flatten_annotations_and_forms = true;
                self.strip_image_metadata = true;
                self.uniform_flatten_dpi = 0;
            }
            PolishPreset::Uniform300 => {
                self.keep_searchable_text = false;
                self.strip_bookmarks = true;
                self.flatten_annotations_and_forms = true;
                self.strip_image_metadata = true;
                self.uniform_flatten_dpi = 300;
            }
        }
    }

    pub fn settings(&self) -> PolishSettings {
        let mut options = if self.preset == PolishPreset::Standard { PolishOptions::default() } else { PolishOptions::maximum() };
        options.keep_searchable_text = self.keep_searchable_text;
        options.strip_bookmarks = self.strip_bookmarks;
        options.flatten_annotations_and_forms = self.flatten_annotations_and_forms;
        options.strip_image_metadata = self.strip_image_metadata;
        PolishSettings {
            options,
            uniform_flatten_dpi: (self.uniform_flatten_dpi >= 72).then_some(self.uniform_flatten_dpi as f32),
            flatten_jpeg_quality: 92,
        }
    }
}

/// Verified receipt shown after a Clean Polish export completes.
#[derive(Clone, Debug, PartialEq)]
pub struct PolishReceipt {
    pub target_name: String,
    pub report: PolishReport,
    pub audit: PolishAudit,
}

/// Render the Clean Polish & Export modal body. Returns `(export_now, close)`.
pub(crate) fn body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> (bool, bool) {
    let signed = app.active_ids().and_then(|(_, id)| app.session.get(id)).is_some_and(|d| d.is_signed());
    ui.horizontal(|ui| {
        ui.add(icons::image("sparkles", 20.0, t.accent));
        ui.label(egui::RichText::new(tl!("Clean Polish & Export")).font(theme::semibold(18.0)));
    });
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new(tl!(
            "Export a clean, single-revision copy with zero metadata, zero image EXIF, zero editor markers, and byte-level verification."
        ))
        .color(t.text_muted),
    );
    ui.add_space(10.0);

    let d = &mut app.polish_draft;
    ui.horizontal_wrapped(|ui| {
        for (preset, label) in [
            (PolishPreset::Standard, tl!("Standard Clean")),
            (PolishPreset::Maximum, tl!("Maximum Privacy")),
            (PolishPreset::Uniform300, tl!("Uniform Clean 300 DPI")),
        ] {
            if ui.selectable_label(d.preset == preset, label).clicked() {
                d.apply_preset(preset);
            }
        }
    });
    ui.add_space(8.0);

    egui::Frame::new().fill(t.hover).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            egui::RichText::new(tl!(
                "Always stripped: /Info & /ModDate, all XMP metadata, private app data, thumbnails, editor markers, and prior revisions."
            ))
            .small()
            .color(t.text_muted),
        );
        ui.add_space(6.0);
        ui.add(widgets::checkbox(&mut d.strip_image_metadata, tl!("Strip embedded JPEG / JP2 EXIF, IPTC & comments")));
        ui.add(widgets::checkbox(&mut d.flatten_annotations_and_forms, tl!("Flatten annotations and form fields")));
        ui.add(widgets::checkbox(&mut d.keep_searchable_text, tl!("Keep invisible searchable text layer")));
        ui.add(widgets::checkbox(&mut d.strip_bookmarks, tl!("Remove bookmarks")));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(tl!("Uniform page flatten"));
            let selected = match d.uniform_flatten_dpi {
                0 => tl!("Off (preserve vectors)").to_string(),
                dpi => format!("{dpi} dpi"),
            };
            egui::ComboBox::from_id_salt("polish-flatten-dpi").selected_text(selected).width(190.0).show_ui(ui, |ui| {
                ui.selectable_value(&mut d.uniform_flatten_dpi, 0, tl!("Off (preserve vectors)"));
                for dpi in [200u32, 300, 600] {
                    ui.selectable_value(&mut d.uniform_flatten_dpi, dpi, format!("{dpi} dpi"));
                }
            });
        });
    });

    if let Some(receipt) = &app.last_polish_receipt {
        ui.add_space(8.0);
        let ok = receipt.audit.passed;
        let fill = if ok {
            if t.dark() { Color32::from_rgb(0x16, 0x33, 0x22) } else { Color32::from_rgb(0xE8, 0xF7, 0xEE) }
        } else if t.dark() {
            Color32::from_rgb(0x3A, 0x1B, 0x1B)
        } else {
            Color32::from_rgb(0xFD, 0xEC, 0xEC)
        };
        let accent = if ok { Color32::from_rgb(0x1E, 0x8E, 0x4E) } else { Color32::from_rgb(0xD6, 0x36, 0x38) };
        egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(1.0, accent))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.add(icons::image(if ok { "shield-check" } else { "info" }, 16.0, accent));
                    let title = if ok { tl!("Clean Polish Verified") } else { tl!("Verification found remaining traces") };
                    ui.label(egui::RichText::new(title).font(theme::semibold(13.5)).color(accent));
                });
                let a = &receipt.audit;
                ui.label(
                    egui::RichText::new(format!(
                        "{} · {} · {} EOF · {} /Info · {} XMP · {} EXIF · {} markers",
                        receipt.target_name,
                        crate::panels::human_size(a.output_bytes),
                        a.eof_count,
                        a.info_keys,
                        a.xmp_streams,
                        a.image_metadata_segments,
                        a.editor_markers,
                    ))
                    .small()
                    .color(t.text),
                );
                let r = &receipt.report;
                ui.label(
                    egui::RichText::new(format!(
                        "Cleaned: {} /Info, {} XMP, {} EXIF, {} markers, {} resources normalized, {} page streams consolidated",
                        r.info_entries_removed,
                        r.xmp_streams_removed,
                        r.image_metadata_segments_removed,
                        r.editor_markers_removed,
                        r.resources_normalized,
                        r.pages_consolidated,
                    ))
                    .small()
                    .color(t.text_muted),
                );
            });
    }

    if signed {
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(tl!("Signed documents cannot be polished in place without invalidating signatures.")).small().color(t.text_muted),
        );
    }

    ui.add_space(10.0);
    let (mut export_now, mut close) = (false, false);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add_enabled_ui(!signed, |ui| widgets::pill_button(ui, tl!("Polish & Export…"), true)).inner.clicked() {
                export_now = true;
            }
            if widgets::pill_button(ui, tl!("Close"), false).clicked() {
                close = true;
            }
        });
    });
    (export_now, close)
}

impl PdfCraftApp {
    /// Run Clean Polish on the active document and write the verified copy to a chosen file.
    pub fn start_clean_polish(&mut self) {
        let Some((_, id)) = self.active_ids() else { return };
        let Some(doc) = self.session.get(id) else { return };
        let stem = std::path::Path::new(&doc.name).file_stem().and_then(|s| s.to_str()).unwrap_or("document");
        let suggested = format!("{stem}_clean.pdf");
        let settings = self.polish_draft.settings();

        let outcome = match self.session.polish_bytes(id, &settings) {
            Ok(o) => o,
            Err(e) => {
                self.notify_error(e);
                return;
            }
        };

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = self.export_dir_override.clone() {
            let target = std::path::PathBuf::from(dir).join(&suggested);
            self.finish_clean_polish_write(target, outcome);
            return;
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut dialog = rfd::AsyncFileDialog::new()
                .set_title(tl!("Save Clean Polished PDF").to_string())
                .set_file_name(&suggested)
                .add_filter("PDF", &["pdf"]);
            if let Some(parent) = doc.path.as_deref().and_then(|p| std::path::Path::new(p).parent()) {
                dialog = dialog.set_directory(parent);
            }
            self.ask_one(crate::pickers::Ask::Save(dialog), None, move |app, path| {
                app.finish_clean_polish_write(path, outcome);
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            match crate::editing::download(&suggested, &outcome.bytes) {
                Ok(()) => {
                    self.last_polish_receipt = Some(PolishReceipt { target_name: suggested, report: outcome.report, audit: outcome.audit });
                    self.notify_tr("Clean Polish verified and downloaded");
                }
                Err(e) => self.notify_error(e),
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn finish_clean_polish_write(&mut self, path: std::path::PathBuf, outcome: pdfcraft_engine::polish::PolishOutcome) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
        match crate::editing::write_atomically(&path.to_string_lossy(), &outcome.bytes) {
            Ok(()) => {
                let ok = outcome.audit.passed;
                self.last_polish_receipt = Some(PolishReceipt { target_name: name, report: outcome.report, audit: outcome.audit });
                if ok {
                    self.notify_tr("Clean Polish verified — zero metadata saved");
                } else {
                    self.notify_tr("Clean Polish saved with remaining verification notices");
                }
            }
            Err(e) => self.notify_error(e),
        }
    }
}
