//! Custom stamps (Add a stamp ▸ Custom stamps ▸ Create) and 1-click auto-dated Quick Office
//! stamps (`APPROVED`, `PAID`, `CONFIDENTIAL`, `COPY`, `SIGNED {today}`).
//!
//! Custom stamps store a PDF page or image in the user's stamp library under a category and name,
//! then place like any stamp. Quick Office stamps reuse built-in dynamic stamps where available
//! (`APPROVED`, `CONFIDENTIAL`) and synthesize crisp vector PDF stamps on demand for `PAID`,
//! `COPY`, and `SIGNED {today}`.

use std::sync::Arc;

use egui::{Align, Align2, Color32, CornerRadius, Layout, Sense, Stroke, pos2, vec2};
use pdfcraft_cos::{Dict, Document, Object, SaveOptions, Stream, write_full};
use pdfcraft_engine::StampKind;
use serde::{Deserialize, Serialize};

use crate::theme::{self, Tokens};
use crate::{Dialog, PdfCraftApp, QuickTool, widgets};

/// Stamp files larger than this aren't kept in the library (it lives in the app's settings).
pub const MAX_STAMP_BYTES: usize = 4 << 20;

/// Category used in `custom_stamps` for generated quick auto-dated office stamps.
pub const QUICK_OFFICE_CATEGORY: &str = "Quick Office";

/// Executive 1-click auto-dated office stamps offered in the Signature Vault and stamp palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuickOfficeStamp {
    Approved,
    Paid,
    Confidential,
    Copy,
    SignedDated,
}

/// All five 1-click auto-dated office stamps in display order.
pub const QUICK_OFFICE_STAMPS: [QuickOfficeStamp; 5] =
    [QuickOfficeStamp::Approved, QuickOfficeStamp::Paid, QuickOfficeStamp::Confidential, QuickOfficeStamp::Copy, QuickOfficeStamp::SignedDated];

impl QuickOfficeStamp {
    /// Short identifier used for deduplicating generated entries in `custom_stamps`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Paid => "paid",
            Self::Confidential => "confidential",
            Self::Copy => "copy",
            Self::SignedDated => "signed-dated",
        }
    }

    /// Display text on the button chip (`SIGNED {today}` dynamically embeds today's date).
    pub fn chip_label(self, today: &str) -> String {
        match self {
            Self::Approved => "APPROVED".to_owned(),
            Self::Paid => "PAID".to_owned(),
            Self::Confidential => "CONFIDENTIAL".to_owned(),
            Self::Copy => "COPY".to_owned(),
            Self::SignedDated => format!("SIGNED {today}"),
        }
    }

    /// Primary headline printed inside the vector stamp PDF.
    pub fn stamp_title(self, today: &str) -> String {
        self.chip_label(today)
    }

    /// Executive ink RGB (`0.0..=1.0`) for the stamp border and lettering.
    pub fn color(self) -> [f64; 3] {
        match self {
            Self::Approved => [0.08, 0.48, 0.24],
            Self::Paid => [0.08, 0.36, 0.68],
            Self::Confidential => [0.76, 0.12, 0.16],
            Self::Copy => [0.30, 0.36, 0.44],
            Self::SignedDated => [0.10, 0.22, 0.48],
        }
    }

    /// Equivalent built-in dynamic [`StampKind`], when one exists natively in the engine.
    pub fn native_dynamic_kind(self) -> Option<StampKind> {
        match self {
            Self::Approved => Some(StampKind::DynApproved),
            Self::Confidential => Some(StampKind::DynConfidential),
            Self::Paid | Self::Copy | Self::SignedDated => None,
        }
    }
}

/// Format today's date for quick office stamps using the session's configured date format.
pub fn today_stamp_label(app: &PdfCraftApp) -> String {
    crate::date_text(&app.session, None).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| "Today".to_owned())
}

fn pdf_ascii_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('(');
    for ch in s.chars() {
        let c = if ch.is_ascii() && !ch.is_ascii_control() { ch } else { ' ' };
        match c {
            '\\' | '(' | ')' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out.push(')');
    out
}

/// Build a crisp, self-contained single-page vector PDF stamp with rounded double borders,
/// a subtle tinted fill, bold headline, and auto-dated subtitle.
pub fn build_quick_stamp_pdf(title: &str, subtitle: &str, color: [f64; 3]) -> Vec<u8> {
    let [r, g, b] = [color[0].clamp(0.0, 1.0), color[1].clamp(0.0, 1.0), color[2].clamp(0.0, 1.0)];
    // Light 9% tint blended over white for a crisp rubber-stamp card feel.
    let (fr, fg, fb) = (1.0 - (1.0 - r) * 0.09, 1.0 - (1.0 - g) * 0.09, 1.0 - (1.0 - b) * 0.09);

    let title_clean = title.trim();
    let subtitle_clean = subtitle.trim();
    let title_len = title_clean.chars().count().max(4) as f64;
    let sub_len = subtitle_clean.chars().count() as f64;
    let width = (title_len * 11.0 + 36.0).max(sub_len * 5.2 + 28.0).clamp(156.0, 240.0);
    let height = if subtitle_clean.is_empty() { 44.0 } else { 54.0 };

    let title_size = if title_len > 14.0 { 13.5 } else { 16.0 };
    let est_title_w = title_len * title_size * 0.60;
    let title_x = ((width - est_title_w) * 0.5).max(10.0);
    let title_y = if subtitle_clean.is_empty() { height * 0.5 - title_size * 0.34 } else { height * 0.56 };

    let sub_size = 8.0;
    let est_sub_w = sub_len * sub_size * 0.52;
    let sub_x = ((width - est_sub_w) * 0.5).max(10.0);
    let sub_y = 11.5;

    let mut content = format!(
        "q\n\
         {fr:.3} {fg:.3} {fb:.3} rg\n\
         2 2 {ow:.2} {oh:.2} re f\n\
         {r:.3} {g:.3} {b:.3} RG\n\
         2.0 w\n\
         2 2 {ow:.2} {oh:.2} re S\n\
         0.75 w\n\
         5.5 5.5 {iw:.2} {ih:.2} re S\n\
         {r:.3} {g:.3} {b:.3} rg\n\
         BT /F1 {title_size:.2} Tf {title_x:.2} {title_y:.2} Td {title_lit} Tj ET\n",
        ow = width - 4.0,
        oh = height - 4.0,
        iw = width - 11.0,
        ih = height - 11.0,
        title_lit = pdf_ascii_literal(title_clean),
    );
    if !subtitle_clean.is_empty() {
        content
            .push_str(&format!("BT /F2 {sub_size:.2} Tf {sub_x:.2} {sub_y:.2} Td {sub_lit} Tj ET\n", sub_lit = pdf_ascii_literal(subtitle_clean),));
    }
    content.push_str("Q\n");

    let mut doc = Document::new_empty();
    let mut f1 = Dict::new();
    f1.set(b"Type".to_vec(), Object::name("Font"));
    f1.set(b"Subtype".to_vec(), Object::name("Type1"));
    f1.set(b"BaseFont".to_vec(), Object::name("Helvetica-Bold"));
    let f1_ref = doc.add(f1);

    let mut f2 = Dict::new();
    f2.set(b"Type".to_vec(), Object::name("Font"));
    f2.set(b"Subtype".to_vec(), Object::name("Type1"));
    f2.set(b"BaseFont".to_vec(), Object::name("Helvetica"));
    let f2_ref = doc.add(f2);

    let mut fonts = Dict::new();
    fonts.set(b"F1".to_vec(), Object::Ref(f1_ref));
    fonts.set(b"F2".to_vec(), Object::Ref(f2_ref));

    let mut resources = Dict::new();
    resources.set(b"Font".to_vec(), Object::Dict(fonts));

    let stream_ref = doc.add(Object::Stream(Stream::flate(Dict::new(), content.as_bytes())));

    if let Some(pages_ref) = doc.root().and_then(|root| doc.get(root).as_dict().and_then(|d| d.reference(b"Pages"))) {
        let mut page = Dict::new();
        page.set(b"Type".to_vec(), Object::name("Page"));
        page.set(b"Parent".to_vec(), Object::Ref(pages_ref));
        page.set(b"MediaBox".to_vec(), Object::Array(vec![0.into(), 0.into(), Object::Real(width), Object::Real(height)]));
        page.set(b"Resources".to_vec(), Object::Dict(resources));
        page.set(b"Contents".to_vec(), Object::Ref(stream_ref));
        let page_ref = doc.add(page);
        let _ = doc.update_dict(pages_ref, |d| {
            d.set(b"Count".to_vec(), Object::Int(1));
            d.set(b"Kids".to_vec(), Object::Array(vec![Object::Ref(page_ref)]));
        });
    }

    write_full(&doc, &SaveOptions::default()).unwrap_or_default()
}

/// Activate a 1-click auto-dated office stamp on `app` so the next page click places it.
pub fn activate_quick_office_stamp(app: &mut PdfCraftApp, stamp: QuickOfficeStamp) {
    if let Some(kind) = stamp.native_dynamic_kind() {
        app.quick_tool = QuickTool::Stamp(kind);
        return;
    }
    let today = today_stamp_label(app);
    let title = stamp.stamp_title(&today);
    let author = app.comment_prefs.author.trim();
    let subtitle = match (stamp, author.is_empty()) {
        (QuickOfficeStamp::SignedDated, false) => format!("By {author}"),
        (QuickOfficeStamp::SignedDated, true) => "Verified".to_owned(),
        (_, false) => format!("{author} · {today}"),
        (_, true) => today.clone(),
    };
    let pdf_bytes = build_quick_stamp_pdf(&title, &subtitle, stamp.color());
    let file = format!("quick-{}.pdf", stamp.id());
    if let Some(existing_idx) = app.custom_stamps.iter().position(|s| s.category == QUICK_OFFICE_CATEGORY && s.file == file) {
        if let Some(slot) = app.custom_stamps.get_mut(existing_idx) {
            slot.name = title;
            slot.data = Arc::new(pdf_bytes);
        }
        app.quick_tool = QuickTool::CustomStamp(existing_idx);
    } else {
        app.custom_stamps.push(CustomStamp { category: QUICK_OFFICE_CATEGORY.to_owned(), name: title, file, page: 0, data: Arc::new(pdf_bytes) });
        app.quick_tool = QuickTool::CustomStamp(app.custom_stamps.len().saturating_sub(1));
    }
}

/// Render a compact grid of 1-click auto-dated office stamp chips.
///
/// Activates the clicked stamp on `app` and returns `Some(stamp)`.
pub fn quick_office_stamps_section(app: &mut PdfCraftApp, ui: &mut egui::Ui, _t: &Tokens) -> Option<QuickOfficeStamp> {
    let today = today_stamp_label(app);
    let mut picked = None;
    let width = ui.available_width().max(220.0);
    let half = ((width - 6.0) * 0.5).max(96.0);

    let paint_chip = |ui: &mut egui::Ui, stamp: QuickOfficeStamp, chip_w: f32, active: bool| -> bool {
        let label = stamp.chip_label(&today);
        let [r, g, b] = stamp.color().map(|v| (v * 255.0).round() as u8);
        let col = Color32::from_rgb(r, g, b);
        let (rect, resp) = ui.allocate_exact_size(vec2(chip_w, 28.0), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, label.clone()));
        let press = theme::Press::track(ui, &resp);
        let fill = if active {
            col.gamma_multiply(0.20)
        } else if resp.hovered() {
            col.gamma_multiply(0.14)
        } else {
            col.gamma_multiply(0.08)
        };
        let stroke_w = if active { 1.75 } else { 1.25 };
        let body = rect.translate(press.offset());
        ui.painter().rect(body, CornerRadius::same(5), fill, Stroke::new(stroke_w, col), egui::StrokeKind::Inside);
        let font = theme::semibold(10.5);
        let shown = widgets::fit_line(&label, (body.width() - 10.0).max(0.0), |s| widgets::text_width(ui, s, &font));
        ui.painter().with_clip_rect(body.shrink(2.0)).text(pos2(body.center().x, body.center().y), Align2::CENTER_CENTER, shown, font, col);
        theme::hand(resp).on_hover_text(format!("Click to place auto-dated {label} stamp")).clicked()
    };

    let is_active = |app: &PdfCraftApp, stamp: QuickOfficeStamp| -> bool {
        if let Some(kind) = stamp.native_dynamic_kind() {
            return app.quick_tool == QuickTool::Stamp(kind);
        }
        let file = format!("quick-{}.pdf", stamp.id());
        matches!(app.quick_tool, QuickTool::CustomStamp(idx) if app.custom_stamps.get(idx).is_some_and(|s| s.category == QUICK_OFFICE_CATEGORY && s.file == file))
    };

    let [s0, s1, s2, s3, s4] = QUICK_OFFICE_STAMPS;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        if paint_chip(ui, s0, half, is_active(app, s0)) {
            picked = Some(s0);
        }
        if paint_chip(ui, s1, half, is_active(app, s1)) {
            picked = Some(s1);
        }
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        if paint_chip(ui, s2, half, is_active(app, s2)) {
            picked = Some(s2);
        }
        if paint_chip(ui, s3, half, is_active(app, s3)) {
            picked = Some(s3);
        }
    });
    ui.add_space(4.0);
    if paint_chip(ui, s4, width, is_active(app, s4)) {
        picked = Some(s4);
    }

    if let Some(stamp) = picked {
        activate_quick_office_stamp(app, stamp);
    }
    picked
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomStamp {
    pub category: String,
    pub name: String,
    /// The source file's name (its extension tells images from PDFs).
    pub file: String,
    /// The page of a PDF (0-based).
    #[serde(default)]
    pub page: usize,
    #[serde(with = "b64")]
    pub data: Arc<Vec<u8>>,
}

mod b64 {
    use std::sync::Arc;

    use base64::Engine as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Arc<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(v.as_slice()))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<Vec<u8>>, D::Error> {
        let s = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD.decode(s).map(Arc::new).map_err(serde::de::Error::custom)
    }
}

/// The Create Custom Stamp dialog: the chosen file, its category and name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StampDraft {
    pub file: String,
    pub data: Arc<Vec<u8>>,
    pub category: String,
    pub name: String,
}

pub(crate) fn create_body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> (bool, bool) {
    let categories: Vec<String> = {
        let mut c: Vec<String> = app.custom_stamps.iter().map(|s| s.category.clone()).collect();
        c.sort();
        c.dedup();
        c
    };
    let d = &mut app.stamp_draft;
    ui.label(egui::RichText::new(tl!("Create Custom Stamp")).font(theme::semibold(18.0)));
    ui.add_space(8.0);
    ui.label(egui::RichText::new(crate::i18n::fmt(tl!("From {file}"), &[("file", &d.file)])).color(t.text_muted));
    ui.add_space(8.0);
    egui::Grid::new("stamp-create").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
        let l = ui.label(tl!("Category:"));
        ui.horizontal(|ui| {
            ui.add(crate::widgets::line(&mut d.category).desired_width(200.0).hint_text(tl!("e.g. My stamps"))).labelled_by(l.id);
            if !categories.is_empty() {
                egui::ComboBox::from_id_salt("stamp-categories").selected_text("").width(24.0).show_ui(ui, |ui| {
                    for c in &categories {
                        if ui.selectable_label(d.category == *c, c).clicked() {
                            d.category = c.clone();
                        }
                    }
                });
            }
        });
        ui.end_row();
        let l = ui.label(tl!("Name:"));
        ui.add(crate::widgets::line(&mut d.name).desired_width(200.0)).labelled_by(l.id);
        ui.end_row();
    });
    ui.add_space(12.0);
    let ok = !d.category.trim().is_empty() && !d.name.trim().is_empty();
    let (mut save, mut cancel) = (false, false);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if ui.add_enabled_ui(ok, |ui| widgets::pill_button(ui, tl!("OK"), true)).inner.clicked() {
            save = true;
        }
        if widgets::pill_button(ui, tl!("Cancel"), false).clicked() {
            cancel = true;
        }
    });
    (save, cancel)
}

/// The Custom stamps section of the stamps palette.
pub(crate) fn palette_section(app: &mut PdfCraftApp, ui: &mut egui::Ui, t: &Tokens) {
    widgets::section_title(ui, tl!("Custom"));
    let mut remove = None;
    let mut categories: Vec<String> = app.custom_stamps.iter().filter(|s| s.category != QUICK_OFFICE_CATEGORY).map(|s| s.category.clone()).collect();
    categories.sort();
    categories.dedup();
    for c in categories {
        ui.label(egui::RichText::new(&c).small().color(t.text_muted));
        for (i, s) in app.custom_stamps.iter().enumerate().filter(|(_, s)| s.category == c) {
            let active = app.quick_tool == QuickTool::CustomStamp(i);
            let resp = ui.add(egui::Button::selectable(active, s.name.as_str()).min_size(egui::vec2(ui.available_width(), 28.0)));
            if resp.clicked() {
                app.quick_tool = QuickTool::CustomStamp(i);
            }
            resp.context_menu(|ui| {
                if ui.button(tl!("Delete stamp")).clicked() {
                    remove = Some(i);
                    ui.close();
                }
            });
        }
    }
    if let Some(i) = remove {
        app.custom_stamps.remove(i);
        app.quick_tool = QuickTool::Select;
    }
    ui.add_space(4.0);
    if widgets::pill_button(ui, tl!("Create custom stamp…"), false).on_hover_text(tl!("From a PDF page or an image")).clicked() {
        app.pick_stamp_file();
    }
}

impl PdfCraftApp {
    /// Create ▸ choose a PDF or an image for a new custom stamp.
    pub(crate) fn pick_stamp_file(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let read = |app: &mut Self, path: std::path::PathBuf| match std::fs::read(&path) {
                Ok(bytes) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    app.start_custom_stamp(name, bytes);
                }
                Err(e) => app.notify_fmt("Couldn't read {name}: {e}", &[("name", &path.display().to_string()), ("e", &e.to_string())]),
            };
            match self.save_override.clone() {
                Some(p) if [".png", ".jpg", ".pdf"].iter().any(|e| p.ends_with(e)) => read(self, p.into()),
                Some(_) => {}
                None => {
                    let dialog = rfd::AsyncFileDialog::new()
                        .add_filter(tl!("PDF or image"), &["pdf", "png", "jpg", "jpeg", "tif", "tiff", "gif", "bmp", "jp2", "j2k", "jpx"])
                        .set_title(tl!("Select a file for the stamp"));
                    self.ask_one(crate::pickers::Ask::File(dialog), None, read);
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        self.notify_tr("Custom stamps arrive on the web with file pickers for images");
    }

    /// Open the Create Custom Stamp dialog for a file.
    pub fn start_custom_stamp(&mut self, file: String, bytes: Vec<u8>) {
        if bytes.len() > MAX_STAMP_BYTES {
            self.notify_fmt("{file} is too large for a stamp (at most {n} MB)", &[("file", &file), ("n", &(MAX_STAMP_BYTES >> 20).to_string())]);
            return;
        }
        let name = file.rsplit_once('.').map_or(file.as_str(), |(s, _)| s).to_string();
        let category = self
            .custom_stamps
            .iter()
            .rev()
            .find(|s| s.category != QUICK_OFFICE_CATEGORY)
            .map(|s| s.category.clone())
            .unwrap_or_else(|| "My stamps".into());
        self.stamp_draft = crate::stamps_ui::StampDraft { file, data: Arc::new(bytes), category, name };
        self.dialog = Some(Dialog::CreateStamp);
    }

    /// Save the dialog's stamp in the library and choose it.
    pub(crate) fn save_custom_stamp(&mut self) {
        let d = std::mem::take(&mut self.stamp_draft);
        self.custom_stamps.push(CustomStamp { category: d.category.trim().into(), name: d.name.trim().into(), file: d.file, page: 0, data: d.data });
        self.quick_tool = QuickTool::CustomStamp(self.custom_stamps.len() - 1);
    }
}

/// The custom stamps for `persist` (kept small: base64 of each file; excludes ephemeral Quick Office stamps).
pub(crate) fn encode(stamps: &[CustomStamp]) -> serde_json::Value {
    let user_stamps: Vec<&CustomStamp> = stamps.iter().filter(|s| s.category != QUICK_OFFICE_CATEGORY).collect();
    serde_json::to_value(user_stamps).unwrap_or_default()
}

/// Read stamps back; malformed entries are dropped.
pub(crate) fn decode(v: &serde_json::Value) -> Vec<CustomStamp> {
    v.as_array()
        .map(|a| a.iter().filter_map(|x| serde_json::from_value::<CustomStamp>(x.clone()).ok()).filter(|s| s.data.len() <= MAX_STAMP_BYTES).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_stamp_pdf_builds_valid_pdf_that_places_on_a_document() {
        let pdf = build_quick_stamp_pdf("SIGNED 2026-11-24", "By V", QuickOfficeStamp::SignedDated.color());
        assert!(pdf.starts_with(b"%PDF-"));

        let mut session = pdfcraft_engine::Session::new();
        let blank = session.create_blank(612.0, 792.0, 1).unwrap();
        let id = session.open("target.pdf", None, blank, None).unwrap();
        session
            .apply(
                id,
                pdfcraft_engine::Edit::AddCustomStamp {
                    page: 0,
                    rect: [200.0, 300.0, 200.0, 300.0],
                    name: "SIGNED 2026-11-24".into(),
                    file: pdfcraft_engine::MarkFile { name: "quick-signed-dated.pdf".into(), bytes: Arc::new(pdf), page: 0 },
                    author: "V".into(),
                },
            )
            .expect("generated vector stamp PDF places cleanly");
        let doc = session.get(id).unwrap();
        assert_eq!(doc.info.annotations.iter().filter(|a| a.subtype == "Stamp").count(), 1);
    }

    #[test]
    fn activating_quick_stamps_selects_native_or_deduplicated_custom_stamp() {
        let mut app = PdfCraftApp::new();
        activate_quick_office_stamp(&mut app, QuickOfficeStamp::Approved);
        assert_eq!(app.quick_tool, QuickTool::Stamp(StampKind::DynApproved));

        activate_quick_office_stamp(&mut app, QuickOfficeStamp::Confidential);
        assert_eq!(app.quick_tool, QuickTool::Stamp(StampKind::DynConfidential));

        activate_quick_office_stamp(&mut app, QuickOfficeStamp::Paid);
        assert_eq!(app.quick_tool, QuickTool::CustomStamp(0));
        assert_eq!(app.custom_stamps.len(), 1);

        // Activating PAID again refreshes in place rather than duplicating.
        activate_quick_office_stamp(&mut app, QuickOfficeStamp::Paid);
        assert_eq!(app.custom_stamps.len(), 1);

        // Persisted settings exclude ephemeral Quick Office stamps.
        assert_eq!(encode(&app.custom_stamps).as_array().unwrap().len(), 0);
    }
}
