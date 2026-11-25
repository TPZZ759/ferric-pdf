//! Edit a PDF ▸ the properties of the selected object(s): turn, flip, recolour a shape, crop an
//! image, arrange (z-order), align and distribute, delete. Everything here is an engine edit,
//! so it is one undo step and available to automation as a tool.

use egui::Ui;
use pdfcraft_engine::{
    AddedContent, AddedImage, Arrange, Edit, EditableObject, ImageAdjustments, ImageEdit, ObjectAlign, ObjectKind, ObjectTarget, PathChange,
    PathStyle,
};

use crate::PdfCraftApp;
use crate::theme::Tokens;
use crate::widgets;

/// How the selection should carry on after the edit.
enum Keep {
    /// The same objects, by kind and number.
    Loose,
    /// The image tool's own selection stays.
    Image,
    /// The same objects, found again by where they are (numbers shift).
    Exact,
    /// Cleared.
    Nothing,
}

fn quarter(rect: [f64; 4], quarters: i32, flip_h: bool, flip_v: bool) -> [f64; 6] {
    pdfcraft_engine::turn_about_centre(rect, quarters, flip_h, flip_v)
}

fn to_u8(c: [f64; 3]) -> [u8; 3] {
    c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn from_u8(c: [u8; 3]) -> [f64; 3] {
    c.map(|v| f64::from(v) / 255.0)
}

/// The panel. Shown while an object, or several, are selected with the Edit tool.
pub(crate) fn section(app: &mut PdfCraftApp, ui: &mut Ui, t: &Tokens) {
    let Some((vi, id)) = app.active_ids() else { return };
    let (page, selected, image_mode): (usize, Vec<EditableObject>, bool) = {
        let view = &app.views[vi];
        if let Some(page) = view.objects.page().filter(|_| !view.objects.selected().is_empty()) {
            (page, view.objects.selected().to_vec(), false)
        } else if let Some(sel) = view.image_selection.as_ref()
            && let Some(image) = view.edit_images.get(&sel.page).and_then(|(_, images)| images.get(sel.index))
            && let Some(rect) = image.visible_rect
        {
            let object = EditableObject {
                target: ObjectTarget { kind: ObjectKind::Image, index: sel.index },
                rect,
                content_type: if image.is_form { "form" } else { "image" },
                text: None,
            };
            (sel.page, vec![object], true)
        } else {
            return;
        }
    };
    let Some(first) = selected.first().cloned() else { return };
    let targets: Vec<ObjectTarget> = selected.iter().map(|o| o.target).collect();
    let single = selected.len() == 1;

    // Single selected existing page image (direct raster, single-image Form, or vector Form):
    // render the Executive Image Studio panel.
    if single && first.target.kind == ObjectKind::Image {
        page_image_studio_section(app, ui, t, vi, id, page, &first, image_mode);
        return;
    }

    let arrangeable = selected.iter().all(|o| matches!(o.target.kind, ObjectKind::Path | ObjectKind::Image));
    let mut action: Option<(Edit, Keep)> = None;
    let mut notice: Option<String> = None;
    let keep_loose = if image_mode { Keep::Image } else { Keep::Loose };

    widgets::section_title(ui, tl!("Object"));
    // Turn and flip one shape.
    if single && first.target.kind == ObjectKind::Path {
        let turn = |q: i32, h: bool, v: bool| -> Edit {
            Edit::EditPageShape { page, index: first.target.index, change: PathChange::Transform(quarter(first.rect, q, h, v)) }
        };
        ui.horizontal_wrapped(|ui| {
            for (label, q, h, v) in [
                (tl!("Rotate Clockwise"), 1, false, false),
                (tl!("Rotate Counterclockwise"), 3, false, false),
                (tl!("Flip Horizontal"), 0, true, false),
                (tl!("Flip Vertical"), 0, false, true),
            ] {
                if ui.button(label).clicked() {
                    action = Some((turn(q, h, v), keep_loose_clone(&keep_loose)));
                }
            }
        });
        ui.horizontal(|ui| {
            let degrees = app.views[vi].objects.rotate_degrees.get_or_insert(15.0);
            ui.label(tl!("Rotate by (degrees)"));
            ui.add(egui::DragValue::new(degrees).range(-360.0..=360.0).speed(1.0));
            if ui.button(tl!("Rotate")).clicked() {
                let d = f64::from(*degrees);
                let change = Edit::EditPageShape {
                    page,
                    index: first.target.index,
                    change: PathChange::Transform(pdfcraft_engine::rotate_about_centre(first.rect, d)),
                };
                action = Some((change, keep_loose_clone(&keep_loose)));
            }
        });
    }

    // Fill, outline and line width of one shape.
    if single
        && first.target.kind == ObjectKind::Path
        && let Some(doc) = app.session.get(id)
    {
        let shape = app.views[vi].objects.shapes(doc, page).get(first.target.index).cloned();
        if let Some(shape) = shape.filter(|s| s.editable && !s.inline_image && !s.clips) {
            let index = first.target.index;
            let style = |style: PathStyle| Edit::EditPageShape { page, index, change: PathChange::Style(style) };
            ui.horizontal(|ui| {
                let mut on = shape.filled;
                if ui.add(widgets::checkbox(&mut on, tl!("Fill color"))).changed() {
                    let colour = shape.fill.unwrap_or([0.0; 3]);
                    action = Some((style(PathStyle { fill: Some(on.then_some(colour)), ..PathStyle::default() }), Keep::Loose));
                }
                if shape.filled {
                    let mut rgb = to_u8(shape.fill.unwrap_or([0.0; 3]));
                    if ui.color_edit_button_srgb(&mut rgb).changed() {
                        app.views[vi].objects.colour_pending = Some((true, rgb));
                    }
                }
            });
            ui.horizontal(|ui| {
                let mut on = shape.stroked;
                if ui.add(widgets::checkbox(&mut on, tl!("Outline"))).changed() {
                    let colour = shape.stroke.unwrap_or([0.0; 3]);
                    action = Some((style(PathStyle { stroke: Some(on.then_some(colour)), ..PathStyle::default() }), Keep::Loose));
                }
                if shape.stroked {
                    let mut rgb = to_u8(shape.stroke.unwrap_or([0.0; 3]));
                    if ui.color_edit_button_srgb(&mut rgb).changed() {
                        app.views[vi].objects.colour_pending = Some((false, rgb));
                    }
                }
            });
            if shape.stroked {
                ui.horizontal(|ui| {
                    ui.label(tl!("Line width"));
                    let mut width = shape.line_width as f32;
                    let response = ui.add(egui::DragValue::new(&mut width).range(0.0..=200.0).speed(0.1).suffix(" pt"));
                    if (response.drag_stopped() || response.lost_focus()) && (f64::from(width) - shape.line_width).abs() > 1e-4 {
                        action = Some((style(PathStyle { line_width: Some(f64::from(width)), ..PathStyle::default() }), Keep::Loose));
                    }
                });
            }
            // A colour chosen in the picker is applied when the pointer is released.
            if action.is_none()
                && !ui.input(|i| i.pointer.any_down())
                && let Some((fill, rgb)) = app.views[vi].objects.colour_pending.take()
            {
                let colour = Some(from_u8(rgb));
                let new = if fill {
                    PathStyle { fill: Some(colour), ..PathStyle::default() }
                } else {
                    PathStyle { stroke: Some(colour), ..PathStyle::default() }
                };
                action = Some((style(new), Keep::Loose));
            }
        }
    }

    // Drawing order.
    if arrangeable {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(tl!("Arrange")).strong());
        ui.horizontal_wrapped(|ui| {
            for (label, how) in [
                (tl!("Bring to front"), Arrange::Front),
                (tl!("Bring forward"), Arrange::Forward),
                (tl!("Send backward"), Arrange::Backward),
                (tl!("Send to back"), Arrange::Back),
            ] {
                if ui.button(label).clicked() {
                    action =
                        Some((Edit::ArrangeObjects { page, objects: targets.clone(), how }, if image_mode { Keep::Nothing } else { Keep::Exact }));
                }
            }
        });
    }

    // Align and distribute several objects.
    if selected.len() >= 2 {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(tl!("Align")).strong());
        let modes = [
            (tl!("Left"), ObjectAlign::Left),
            (tl!("Center"), ObjectAlign::CenterHorizontal),
            (tl!("Right"), ObjectAlign::Right),
            (tl!("Top"), ObjectAlign::Top),
            (tl!("Middle"), ObjectAlign::CenterVertical),
            (tl!("Bottom"), ObjectAlign::Bottom),
        ];
        let mut chosen = None;
        ui.horizontal_wrapped(|ui| {
            for (label, mode) in modes {
                if ui.button(label).clicked() {
                    chosen = Some(mode);
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let enough = selected.len() >= 3;
            if ui.add_enabled(enough, egui::Button::new(tl!("Distribute horizontally"))).clicked() {
                chosen = Some(ObjectAlign::DistributeHorizontal);
            }
            if ui.add_enabled(enough, egui::Button::new(tl!("Distribute vertically"))).clicked() {
                chosen = Some(ObjectAlign::DistributeVertical);
            }
        });
        if let Some(mode) = chosen
            && let Some(doc) = app.session.get(id)
        {
            match doc.align_moves(page, &targets, mode) {
                Ok(moves) => action = Some((Edit::MoveObjectsEach { page, moves, distribute: mode.is_distribute() }, Keep::Loose)),
                Err(e) if e.contains("already in place") => notice = Some(tl!("The objects are already in place.").into()),
                Err(e) => notice = Some(e),
            }
        }
    }

    ui.add_space(4.0);
    if ui.button(tl!("Delete")).clicked() {
        match crate::object_ui::delete_edit(page, &selected) {
            Ok(edit) => action = Some((edit, Keep::Nothing)),
            Err(e) => notice = Some(e),
        }
    }
    ui.add_space(6.0);

    if let Some(message) = notice {
        app.notify(message);
    }
    if let Some((edit, keep)) = action {
        match keep {
            Keep::Loose => app.views[vi].objects.keep_through_edit(true),
            Keep::Exact => app.views[vi].objects.keep_through_edit(false),
            Keep::Image | Keep::Nothing => {}
        }
        let clear_image = matches!(keep, Keep::Nothing);
        if clear_image {
            app.views[vi].image_selection = None;
        }
        app.apply_edit(edit);
    }
}

fn keep_loose_clone(keep: &Keep) -> Keep {
    match keep {
        Keep::Loose => Keep::Loose,
        Keep::Image => Keep::Image,
        Keep::Exact => Keep::Exact,
        Keep::Nothing => Keep::Nothing,
    }
}

/// Executive Image Studio side panel for a single selected existing page image (direct raster,
/// single-image Form XObject, or pure vector Form).
#[allow(clippy::too_many_arguments)]
fn page_image_studio_section(
    app: &mut PdfCraftApp,
    ui: &mut Ui,
    t: &Tokens,
    vi: usize,
    id: pdfcraft_engine::DocId,
    page: usize,
    first: &EditableObject,
    image_mode: bool,
) {
    use crate::image_studio_ui::{ImageMeta, StudioPanelAction as A};

    let index = first.target.index;
    let page_img = app.views[vi]
        .edit_images
        .get(&page)
        .and_then(|(_, imgs)| imgs.get(index))
        .cloned()
        .or_else(|| app.session.get(id).and_then(|d| d.page_images(page).into_iter().nth(index)));
    let (pixel_w, pixel_h) = page_img.as_ref().map_or((0, 0), pdfcraft_engine::PageImage::pixel_dimensions);
    let is_raster = page_img.as_ref().is_some_and(|im| im.raster_object().is_some());
    let meta = ImageMeta {
        pixel_w,
        pixel_h,
        width_pt: (first.rect[2] - first.rect[0]).abs(),
        height_pt: (first.rect[3] - first.rect[1]).abs(),
        is_raster,
        is_added: false,
        ..Default::default()
    };
    let key = crate::canvas::image_target_key(false, page, index);
    app.views[vi].image_studio.ensure_synced(key, &meta);
    let studio_action = crate::image_studio_ui::show_studio_panel(ui, t, app.units, &meta, &mut app.views[vi].image_studio);
    ui.add_space(6.0);
    ui.separator();

    let Some(act) = studio_action else { return };
    let keep_loose = if image_mode { Keep::Image } else { Keep::Loose };
    let mut edit_action: Option<(Edit, Keep)> = None;
    let mut reset_pixel_edits = false;
    let mut success_toast: Option<String> = None;

    match act {
        A::ApplyAdjustments(draft) => {
            let adj = draft.to_engine_adjustments();
            if !adj.is_identity() {
                edit_action = Some((Edit::EditPageImage { page, index, change: ImageEdit::Adjust(adj) }, keep_loose));
                reset_pixel_edits = true;
            }
        }
        A::SetOpacity(op) => {
            edit_action = Some((Edit::EditPageImage { page, index, change: ImageEdit::SetOpacity(f64::from(op)) }, keep_loose));
        }
        A::SetBorder { width, color } => {
            edit_action = Some((
                Edit::EditPageImage { page, index, change: ImageEdit::SetBorder { width: f64::from(width), color: from_u8(color) } },
                keep_loose,
            ));
        }
        A::OptimizeDpi(dpi) => {
            let adj = ImageAdjustments { target_max_dpi: Some(dpi), ..Default::default() };
            edit_action = Some((Edit::EditPageImage { page, index, change: ImageEdit::Adjust(adj) }, keep_loose));
            reset_pixel_edits = true;
            success_toast = Some(format!("Optimized image to {dpi} DPI"));
        }
        A::EnterCrop => {
            app.views[vi].image_selection = Some(crate::edit_text_ui::ImageSelection::new(page, index));
            let res = app.session.get(id).map(|doc| app.views[vi].start_image_crop(doc));
            if let Some(Err(e)) = res {
                app.notify(e);
            }
        }
        A::RotateCw => {
            edit_action = Some((Edit::EditPageImage { page, index, change: ImageEdit::Rotate(1) }, keep_loose));
        }
        A::RotateCcw => {
            edit_action = Some((Edit::EditPageImage { page, index, change: ImageEdit::Rotate(3) }, keep_loose));
        }
        A::RotateBy(deg) => {
            edit_action = Some((Edit::EditPageImage { page, index, change: ImageEdit::RotateBy(f64::from(deg)) }, keep_loose));
        }
        A::FlipH => {
            edit_action = Some((Edit::EditPageImage { page, index, change: ImageEdit::Flip { horizontal: true } }, keep_loose));
        }
        A::FlipV => {
            edit_action = Some((Edit::EditPageImage { page, index, change: ImageEdit::Flip { horizontal: false } }, keep_loose));
        }
        A::Replace => app.replace_page_image_dialog(page, index),
        A::Duplicate => {
            app.views[vi].image_selection = Some(crate::edit_text_ui::ImageSelection::new(page, index));
            app.duplicate_selected_image();
        }
        A::CopyToClipboard => {
            if app.may_copy(id) {
                let decoded = app.session.get(id).map(|d| d.page_image_rgba(page, index));
                match decoded {
                    Some(Ok((w, h, rgba))) => match crate::image_clipboard::write_clipboard_image_rgba(w, h, &rgba) {
                        Ok(()) => app.notify("Copied image to clipboard"),
                        Err(e) => app.notify(format!("Couldn't copy image: {e}")),
                    },
                    Some(Err(e)) => app.notify(format!("Couldn't copy image: {e}")),
                    None => {}
                }
            }
        }
        A::SaveAs => app.save_page_image(page, index),
        A::Arrange(how) => {
            edit_action =
                Some((Edit::ArrangeObjects { page, objects: vec![first.target], how }, if image_mode { Keep::Nothing } else { Keep::Exact }));
        }
        A::Delete => {
            app.views[vi].image_crop = None;
            edit_action = Some((Edit::EditPageImage { page, index, change: ImageEdit::Delete }, Keep::Nothing));
        }
    }

    if let Some((edit, keep)) = edit_action {
        match keep {
            Keep::Loose => app.views[vi].objects.keep_through_edit(true),
            Keep::Exact => app.views[vi].objects.keep_through_edit(false),
            Keep::Image | Keep::Nothing => {}
        }
        if matches!(keep, Keep::Nothing) {
            app.views[vi].image_selection = None;
            app.views[vi].image_crop = None;
        }
        if app.apply_edit(edit) {
            if reset_pixel_edits {
                app.views[vi].image_studio.draft.reset_pixel_edits();
            }
            if let Some(msg) = success_toast {
                app.notify(msg);
            }
        }
    }
}

/// Executive Image Studio side panel for a single selected newly added [`AddedImage`].
pub(crate) fn added_image_studio_section(app: &mut PdfCraftApp, ui: &mut Ui, t: &Tokens, page: usize, index: usize, img: &AddedImage) {
    use crate::image_studio_ui::{ImageMeta, StudioPanelAction as A};

    let Some((vi, id)) = app.active_ids() else { return };
    let (pixel_w, pixel_h) =
        app.session.get(id).and_then(|doc| app.views[vi].ensure_image_preview(ui.ctx(), doc, true, page, index)).map_or((0, 0), |(w, h, _)| (w, h));
    let meta = ImageMeta {
        pixel_w,
        pixel_h,
        width_pt: (img.rect[2] - img.rect[0]).abs(),
        height_pt: (img.rect[3] - img.rect[1]).abs(),
        is_raster: true,
        is_added: true,
        current_opacity: img.opacity as f32,
        current_angle_deg: img.angle_deg as f32,
        current_border_width: img.border_width as f32,
        current_border_color: to_u8(img.border_color),
    };
    let key = crate::canvas::image_target_key(true, page, index);
    app.views[vi].image_studio.ensure_synced(key, &meta);
    let studio_action = crate::image_studio_ui::show_studio_panel(ui, t, app.units, &meta, &mut app.views[vi].image_studio);
    ui.add_space(6.0);
    ui.separator();

    let Some(act) = studio_action else { return };
    match act {
        A::ApplyAdjustments(draft) => {
            let adj = draft.to_engine_adjustments();
            if !adj.is_identity() && app.apply_edit(Edit::AdjustAddedImage { page, index, adjustments: adj }) {
                app.views[vi].image_studio.draft.reset_pixel_edits();
            }
        }
        A::SetOpacity(op) => {
            let mut next = img.clone();
            next.opacity = f64::from(op).clamp(0.05, 1.0);
            app.apply_edit(Edit::UpdateContent { page, index, content: AddedContent::Image(next) });
        }
        A::SetBorder { width, color } => {
            let mut next = img.clone();
            next.border_width = f64::from(width).max(0.0);
            next.border_color = from_u8(color);
            app.apply_edit(Edit::UpdateContent { page, index, content: AddedContent::Image(next) });
        }
        A::OptimizeDpi(dpi) => {
            let adj = ImageAdjustments { target_max_dpi: Some(dpi), ..Default::default() };
            if app.apply_edit(Edit::AdjustAddedImage { page, index, adjustments: adj }) {
                app.views[vi].image_studio.draft.reset_pixel_edits();
                app.notify(format!("Optimized image to {dpi} DPI"));
            }
        }
        A::EnterCrop => {
            let res = app.session.get(id).map(|doc| app.views[vi].start_image_crop(doc));
            if let Some(Err(e)) = res {
                app.notify(e);
            }
        }
        A::RotateCw => {
            let next = crate::content_ui::turn_added_image(img, 3);
            app.apply_edit(Edit::UpdateContent { page, index, content: AddedContent::Image(next) });
        }
        A::RotateCcw => {
            let next = crate::content_ui::turn_added_image(img, 1);
            app.apply_edit(Edit::UpdateContent { page, index, content: AddedContent::Image(next) });
        }
        A::RotateBy(deg) => {
            let mut next = img.clone();
            next.angle_deg = crate::content_ui::normalize_angle_deg(next.angle_deg + f64::from(deg));
            app.apply_edit(Edit::UpdateContent { page, index, content: AddedContent::Image(next) });
        }
        A::FlipH => {
            let mut next = img.clone();
            next.flip_h = !next.flip_h;
            app.apply_edit(Edit::UpdateContent { page, index, content: AddedContent::Image(next) });
        }
        A::FlipV => {
            let mut next = img.clone();
            next.flip_v = !next.flip_v;
            app.apply_edit(Edit::UpdateContent { page, index, content: AddedContent::Image(next) });
        }
        A::Replace => app.replace_image_dialog(page, index),
        A::Duplicate => {
            app.duplicate_selected_image();
        }
        A::CopyToClipboard => {
            app.copy_selected_image_to_clipboard();
        }
        A::SaveAs => app.save_added_image(page, index),
        A::Arrange(_) => app.notify("Added images always appear above page content"),
        A::Delete => {
            app.views[vi].content.selected = None;
            app.views[vi].image_crop = None;
            app.apply_edit(Edit::DeleteContent { page, index });
        }
    }
}
