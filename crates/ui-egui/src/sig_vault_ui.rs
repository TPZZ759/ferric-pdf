//! 1-Click Signature & Stamp Quick-Vault popover plus Flatten & Save Signed Copy.
//!
//! Provides a compact toolbar popover (`signature_vault_popover`) giving instant access to:
//! - Saved Signature and Saved Initials (with live visual previews + Edit/Remove)
//! - Create / Manage Signature shortcut
//! - 1-click auto-dated office stamps (`APPROVED`, `PAID`, `CONFIDENTIAL`, `COPY`, `SIGNED {today}`)
//! - Prominent **"Flatten & Save Signed Copy"** action baking annotations, signatures & forms into
//!   static page appearance streams via [`flatten_document_copy`]
//! - **"Email This PDF (Outlook)"** handoff via [`crate::email_handoff`]

use std::sync::Arc;

use egui::{Align2, Color32, CornerRadius, Rect, Sense, Stroke, pos2, vec2};
use pdfcraft_engine::{Edit, Session};

use crate::fill_sign::{self, FillTool, SigDraft};
use crate::stamps_ui::{self, QuickOfficeStamp};
use crate::theme::{self, Tokens};
use crate::{Dialog, PdfCraftApp, QuickTool, email_handoff, icons, widgets};

const POPOVER_WIDTH: f32 = 286.0;

/// User action triggered from [`signature_vault_popover`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultAction {
    /// Selected the saved signature for 1-click placement on the page.
    PlaceSignature,
    /// Selected the saved initials for 1-click placement on the page.
    PlaceInitials,
    /// Opened the Create / Manage Signature dialog (`initials == true` for initials).
    ManageSignature { initials: bool },
    /// Removed the saved signature or initials.
    RemoveSignature { initials: bool },
    /// Selected one of the auto-dated Quick Office stamps.
    QuickStamp(QuickOfficeStamp),
    /// Triggered Flatten & Save Signed Copy.
    FlattenAndSaveCopy,
    /// Triggered Email This PDF (Outlook).
    EmailThisPdf,
}

/// Bake form fields, annotations, stamps, and Fill & Sign signatures into static page appearance
/// streams and return the flattened PDF bytes.
///
/// Operates on an isolated in-memory [`Session`] so the caller's live editable document stays
/// completely untouched.
pub fn flatten_document_copy(doc_bytes: &[u8]) -> Result<Vec<u8>, String> {
    flatten_document_copy_with_password(doc_bytes, None)
}

/// Like [`flatten_document_copy`], supplying an optional password for encrypted PDFs.
pub fn flatten_document_copy_with_password(doc_bytes: &[u8], password: Option<&str>) -> Result<Vec<u8>, String> {
    if doc_bytes.is_empty() {
        return Err("Cannot flatten an empty PDF document.".to_owned());
    }
    let mut session = Session::new();
    let id = session
        .open("signed-copy.pdf", None, Arc::new(doc_bytes.to_vec()), password)
        .map_err(|e| format!("Couldn't open PDF for flattening: {e}"))?;
    session.apply(id, Edit::Flatten { comments: true, fields: true }).map_err(|e| format!("Couldn't flatten PDF annotations and fields: {e}"))?;
    let bytes = session.save_bytes(id).map_err(|e| format!("Couldn't serialize flattened PDF: {e}"))?;
    Ok(bytes.as_ref().clone())
}

/// Build the default suggested filename for a flattened signed copy (e.g. `"Contract (signed-flat).pdf"`).
pub fn flattened_copy_filename(doc_name: &str) -> String {
    let trimmed = doc_name.trim();
    let stem = trimmed.strip_suffix(".pdf").or_else(|| trimmed.strip_suffix(".PDF")).unwrap_or(trimmed);
    let base = if stem.is_empty() { "Document" } else { stem };
    format!("{base} (signed-flat).pdf")
}

/// Flatten the active open document into an independent copy (leaving the open tab editable) and
/// prompt to save it as `<name> (signed-flat).pdf` (or write directly to `app.save_override`).
///
/// Returns `true` when flattening succeeded and saving started or completed.
pub fn flatten_and_save_copy(app: &mut PdfCraftApp) -> bool {
    let Some((_, id)) = app.active_ids() else {
        app.notify("Open a PDF before flattening a signed copy.");
        return false;
    };
    if !app.commit_typing_in(id) {
        return false;
    }
    let (doc_name, password, source_bytes) = {
        let Some(doc) = app.session.get(id) else {
            return false;
        };
        let name = doc.name.clone();
        let password = doc.password.clone();
        let bytes = match app.session.save_bytes(id) {
            Ok(b) => b,
            Err(e) => {
                app.notify(format!("Couldn't prepare {name} for flattening: {e}"));
                return false;
            }
        };
        (name, password, bytes)
    };
    let flattened = match flatten_document_copy_with_password(&source_bytes, password.as_deref()) {
        Ok(b) => Arc::new(b),
        Err(e) => {
            app.notify(e);
            return false;
        }
    };
    let suggested = flattened_copy_filename(&doc_name);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let write = move |app: &mut PdfCraftApp, dest: String| match crate::editing::write_atomically(&dest, &flattened) {
            Ok(()) => app.notify(format!("Saved flattened signed copy to {dest}")),
            Err(e) => app.notify(format!("Couldn't write flattened copy to {dest}: {e}")),
        };
        match app.save_override.clone() {
            Some(path) => write(app, path),
            None => {
                let dialog =
                    rfd::AsyncFileDialog::new().add_filter("PDF", &["pdf"]).set_file_name(&suggested).set_title("Flatten & Save Signed Copy");
                app.ask_one(crate::pickers::Ask::Save(dialog), None, move |app, path| {
                    write(app, path.to_string_lossy().into_owned());
                });
            }
        }
        true
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = suggested;
        app.notify("Flattened signed copy ready (download supported on desktop).");
        true
    }
}

fn open_signature_dialog(app: &mut PdfCraftApp, initials: bool) {
    let saved = if initials { app.initials.as_ref() } else { app.signature.as_ref() };
    app.signature_draft = saved.map_or_else(|| SigDraft::new(initials, &app.comment_prefs.author), |s| SigDraft::from_saved(initials, s));
    app.dialog = Some(Dialog::Signature);
}

fn action_card_button(ui: &mut egui::Ui, icon: &str, title: &str, subtitle: &str, primary: bool, t: &Tokens) -> egui::Response {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 44.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), title));
    let press = theme::Press::track(ui, &resp);
    let enabled = ui.is_enabled();
    let (fill, stroke, title_col, sub_col, icon_col) = if primary && enabled {
        (
            press.fill(t.accent, t.accent_text, t.accent.lerp_to_gamma(Color32::BLACK, 0.2)),
            Stroke::NONE,
            Color32::WHITE,
            Color32::from_white_alpha(210),
            Color32::WHITE,
        )
    } else if !enabled {
        (t.hover.gamma_multiply(0.5), Stroke::new(1.0, t.divider), t.text_faint, t.text_faint, t.text_faint)
    } else {
        (press.fill(t.card, t.hover, t.pressed), Stroke::new(1.0, t.border), t.text, t.text_muted, t.icon)
    };
    let body = rect.translate(press.offset());
    ui.painter().rect(body, CornerRadius::same(8), fill, stroke, egui::StrokeKind::Inside);
    icons::paint(ui, Rect::from_min_size(pos2(body.left() + 10.0, body.center().y - 9.0), vec2(18.0, 18.0)), icon, 17.0, icon_col);
    let text_x = body.left() + 36.0;
    let max_w = (body.width() - 46.0).max(40.0);
    widgets::paint_left(ui, pos2(text_x, body.top() + 15.0), title, theme::semibold(12.5), title_col, max_w);
    widgets::paint_left(ui, pos2(text_x, body.top() + 30.0), subtitle, theme::regular(10.5), sub_col, max_w);
    theme::hand(resp)
}

/// Sleek toolbar popover providing 1-click Signature & Initials placement, Create/Manage
/// Signature, auto-dated Quick Office stamps, Flatten & Save Signed Copy, and Email This PDF.
pub fn signature_vault_popover(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> Option<VaultAction> {
    ui.set_width(POPOVER_WIDTH);
    let mut triggered: Option<VaultAction> = None;

    // ── Section 1: Saved Signature & Initials ──────────────────────────────────────────────
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Signature & Initials Vault").font(theme::semibold(13.0)).color(t.text));
    });
    ui.add_space(4.0);

    for (slot_idx, is_initials, title, fill_tool) in
        [(0usize, false, "Signature", FillTool::Signature), (1usize, true, "Initials", FillTool::Initials)]
    {
        let saved = if is_initials { app.initials.clone() } else { app.signature.clone() };
        match saved {
            Some(ref sig) => {
                let active = app.quick_tool == QuickTool::Fill(fill_tool);
                ui.horizontal(|ui| {
                    let preview_w = (POPOVER_WIDTH - 64.0).max(160.0);
                    let (rect, resp) = ui.allocate_exact_size(vec2(preview_w, 46.0), Sense::click());
                    let btn_label = format!("Place saved {title}");
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, btn_label.clone()));
                    let painter = ui.painter_at(rect);
                    painter.rect_filled(rect, CornerRadius::same(6), Color32::WHITE);
                    let stroke = if active {
                        Stroke::new(1.75, t.accent)
                    } else if resp.hovered() {
                        Stroke::new(1.25, t.accent.gamma_multiply(0.8))
                    } else {
                        Stroke::new(1.0, t.border)
                    };
                    painter.rect_stroke(rect, CornerRadius::same(6), stroke, egui::StrokeKind::Inside);
                    fill_sign::paint_saved(
                        ui,
                        rect.shrink(6.0),
                        sig,
                        &mut app.saved_signature_previews[slot_idx],
                        if is_initials { "vault-saved-initials" } else { "vault-saved-signature" },
                    );
                    if theme::hand(resp).on_hover_text(btn_label).clicked() {
                        app.quick_tool = QuickTool::Fill(fill_tool);
                        triggered = Some(if is_initials { VaultAction::PlaceInitials } else { VaultAction::PlaceSignature });
                    }
                    if icons::button(ui, "pencil", 26.0, false, &format!("Edit {title}")).clicked() {
                        open_signature_dialog(app, is_initials);
                        triggered = Some(VaultAction::ManageSignature { initials: is_initials });
                    }
                    if icons::button(ui, "x", 26.0, false, &format!("Remove {title}")).clicked() {
                        if is_initials {
                            app.initials = None;
                        } else {
                            app.signature = None;
                        }
                        if app.quick_tool == QuickTool::Fill(fill_tool) {
                            app.quick_tool = QuickTool::Select;
                        }
                        triggered = Some(VaultAction::RemoveSignature { initials: is_initials });
                    }
                });
            }
            None => {
                let add_label = if is_initials { "Add Initials…" } else { "Add Signature…" };
                if widgets::ghost_button_sized(ui, "plus", add_label, 30.0).clicked() {
                    open_signature_dialog(app, is_initials);
                    triggered = Some(VaultAction::ManageSignature { initials: is_initials });
                }
            }
        }
        ui.add_space(4.0);
    }

    if widgets::ghost_button_sized(ui, "signature", "Create / Manage Signature…", 28.0).clicked() {
        open_signature_dialog(app, false);
        triggered = Some(VaultAction::ManageSignature { initials: false });
    }

    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);

    // ── Section 2: Quick Auto-Dated Office Stamps ──────────────────────────────────────────
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Quick Office Stamps").font(theme::semibold(12.5)).color(t.text));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(egui::RichText::new("Auto-dated").font(theme::regular(11.0)).color(t.text_faint));
        });
    });
    ui.add_space(4.0);
    if let Some(stamp) = stamps_ui::quick_office_stamps_section(app, ui, t) {
        triggered = Some(VaultAction::QuickStamp(stamp));
    }

    ui.add_space(6.0);
    ui.separator();
    ui.add_space(6.0);

    // ── Section 3: Finalize & Send ─────────────────────────────────────────────────────────
    let has_doc = app.active_ids().is_some();
    ui.add_enabled_ui(has_doc, |ui| {
        if action_card_button(ui, "layers", "Flatten & Save Signed Copy", "Bake signatures, stamps & forms into static PDF", true, t).clicked() {
            flatten_and_save_copy(app);
            triggered = Some(VaultAction::FlattenAndSaveCopy);
        }
        ui.add_space(6.0);
        if action_card_button(ui, "send", "Email This PDF (Outlook)", "Attach active PDF to a new Outlook draft", false, t).clicked() {
            let _ = email_handoff::email_active_pdf(app);
            triggered = Some(VaultAction::EmailThisPdf);
        }
    });

    if !has_doc {
        ui.add_space(2.0);
        let hint_rect = ui.allocate_space(vec2(POPOVER_WIDTH, 16.0)).1;
        ui.painter().text(
            pos2(hint_rect.left() + 2.0, hint_rect.center().y),
            Align2::LEFT_CENTER,
            "Open a PDF to flatten or email.",
            theme::regular(11.0),
            t.text_faint,
        );
    }

    triggered
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use pdfcraft_engine::{FieldValue, NewAnnotation, NewField, Shape, StampKind, Style};

    #[test]
    fn flatten_document_copy_bakes_fields_and_signatures_into_static_pages() {
        let mut session = Session::new();
        let blank = session.create_blank(612.0, 792.0, 1).unwrap();
        let id = session.open("contract.pdf", None, blank, None).unwrap();

        // Add a filled text form field AND a Fill & Sign drawn signature annotation.
        session
            .apply(
                id,
                Edit::AddField {
                    page: 0,
                    rect: [72.0, 680.0, 260.0, 704.0],
                    kind: NewField::Text { multiline: false },
                    name: Some("signer_name".into()),
                },
            )
            .unwrap();
        session.apply(id, Edit::SetFieldValue { name: "signer_name".into(), value: FieldValue::Text("Jane Doe".into()) }).unwrap();
        let sig_shape = Shape::Signature { strokes: vec![vec![[72.0, 600.0], [130.0, 630.0], [190.0, 605.0]]] };
        let sig_style = Style::default_for(&sig_shape);
        session
            .apply(
                id,
                Edit::AddAnnotation(NewAnnotation {
                    page: 0,
                    shape: sig_shape,
                    style: sig_style,
                    contents: String::new(),
                    author: "Jane Doe".into(),
                }),
            )
            .unwrap();

        let source_bytes = session.save_bytes(id).unwrap();
        let flat_bytes = flatten_document_copy(&source_bytes).expect("flatten succeeds");
        assert!(flat_bytes.starts_with(b"%PDF-"));

        // Re-open the flattened copy: interactive form fields and signature annotations are gone,
        // while the rendered text ("Jane Doe") is baked right into the page content stream!
        let mut check = Session::new();
        let flat_id = check.open("flat.pdf", None, Arc::new(flat_bytes), None).unwrap();
        let flat_doc = check.get(flat_id).unwrap();
        assert!(flat_doc.info.annotations.is_empty(), "all annotations baked and removed");
        assert!(flat_doc.form.is_empty(), "all form fields baked and removed");

        let mut renderer = pdfcraft_render::PageRenderer::new(flat_doc.bytes.clone(), pdfcraft_render::RenderConfig::default());
        let out =
            renderer.render(pdfcraft_render::RenderRequest { page: 0, kind: pdfcraft_render::RequestKind::Text, scale: 1.0, ..Default::default() });
        let page_text = out.text.map(|t| t.plain_text()).unwrap_or_default();
        assert!(page_text.contains("Jane Doe"), "flattened field value stays visible in page text: {page_text:?}");
    }

    #[test]
    fn flatten_document_copy_rejects_empty_and_corrupt_bytes() {
        assert!(flatten_document_copy(&[]).is_err());
        assert!(flatten_document_copy(b"not a pdf").is_err());
    }

    #[test]
    fn flattened_copy_filename_appends_suffix_cleanly() {
        assert_eq!(flattened_copy_filename("NDA.pdf"), "NDA (signed-flat).pdf");
        assert_eq!(flattened_copy_filename("REPORT.PDF"), "REPORT (signed-flat).pdf");
        assert_eq!(flattened_copy_filename("Offer"), "Offer (signed-flat).pdf");
        assert_eq!(flattened_copy_filename("  "), "Document (signed-flat).pdf");
    }

    #[test]
    fn popover_activates_signatures_stamps_and_flatten_copy() {
        struct VaultState {
            app: PdfCraftApp,
            last: Option<VaultAction>,
        }
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        let blank = app.session.create_blank(612.0, 792.0, 1).unwrap();
        app.open_bytes("Lease.pdf", None, (*blank).clone()).unwrap();
        app.signature = Some(fill_sign::SavedSig::Typed("Alex Rivera".into()));
        app.initials = Some(fill_sign::SavedSig::Typed("AR".into()));
        let tmp_out = std::env::temp_dir().join("pdfcraft-vault-test-flat.pdf");
        let _ = std::fs::remove_file(&tmp_out);
        app.save_override = Some(tmp_out.to_string_lossy().into_owned());

        let mut ready = false;
        let mut h = Harness::builder().with_size(vec2(420.0, 620.0)).build_ui_state(
            move |ui, st: &mut VaultState| {
                if !ready {
                    ready = true;
                    ui.ctx().set_fonts(theme::font_definitions());
                    egui_extras::install_image_loaders(ui.ctx());
                    theme::apply(ui.ctx(), theme::ThemeKind::Light);
                    return;
                }
                let t = Tokens::get(ui.ctx());
                if let Some(a) = signature_vault_popover(ui, &mut st.app, &t) {
                    st.last = Some(a);
                }
            },
            VaultState { app, last: None },
        );
        h.run_steps(3);

        h.get_by_label("Place saved Signature").click();
        h.run_steps(1);
        assert_eq!(h.state().last, Some(VaultAction::PlaceSignature));
        assert_eq!(h.state().app.quick_tool, QuickTool::Fill(FillTool::Signature));

        h.get_by_label("Place saved Initials").click();
        h.run_steps(1);
        assert_eq!(h.state().last, Some(VaultAction::PlaceInitials));
        assert_eq!(h.state().app.quick_tool, QuickTool::Fill(FillTool::Initials));

        h.get_by_label("APPROVED").click();
        h.run_steps(1);
        assert_eq!(h.state().last, Some(VaultAction::QuickStamp(QuickOfficeStamp::Approved)));
        assert_eq!(h.state().app.quick_tool, QuickTool::Stamp(StampKind::DynApproved));

        h.get_by_label("PAID").click();
        h.run_steps(1);
        assert_eq!(h.state().last, Some(VaultAction::QuickStamp(QuickOfficeStamp::Paid)));
        assert!(matches!(h.state().app.quick_tool, QuickTool::CustomStamp(_)));

        h.get_by_label("Flatten & Save Signed Copy").click();
        h.run_steps(1);
        assert_eq!(h.state().last, Some(VaultAction::FlattenAndSaveCopy));
        assert!(tmp_out.is_file(), "flattened copy written to save_override path");
        let _ = std::fs::remove_file(&tmp_out);
    }
}
