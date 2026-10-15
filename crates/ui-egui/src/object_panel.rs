//! Edit a PDF ▸ the properties of the selected object(s): turn, flip, recolour a shape, crop an
//! image, arrange (z-order), align and distribute, delete. Everything here is an engine edit,
//! so it is one undo step and available to automation as a tool.

use egui::Ui;
use pdfcraft_engine::{Arrange, Edit, EditableObject, ImageEdit, ObjectAlign, ObjectKind, ObjectTarget, PathChange, PathStyle};

use crate::PdfCraftApp;
use crate::object_ui::CropDraft;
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
pub(crate) fn section(app: &mut PdfCraftApp, ui: &mut Ui, _t: &Tokens) {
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
            app.views[vi].objects.crop_preview = None;
            return;
        }
    };
    let Some(first) = selected.first().cloned() else { return };
    let targets: Vec<ObjectTarget> = selected.iter().map(|o| o.target).collect();
    let single = selected.len() == 1;
    let arrangeable = selected.iter().all(|o| matches!(o.target.kind, ObjectKind::Path | ObjectKind::Image));
    let mut action: Option<(Edit, Keep)> = None;
    let mut notice: Option<String> = None;
    let keep_loose = if image_mode { Keep::Image } else { Keep::Loose };

    widgets::section_title(ui, tl!("Object"));
    // Turn and flip one shape or picture.
    if single && matches!(first.target.kind, ObjectKind::Path | ObjectKind::Image) {
        let turn = |q: i32, h: bool, v: bool| -> Edit {
            match first.target.kind {
                ObjectKind::Image => Edit::EditPageImage {
                    page,
                    index: first.target.index,
                    change: if h || v { ImageEdit::Flip { horizontal: h } } else { ImageEdit::Rotate(q) },
                },
                _ => Edit::EditPageShape { page, index: first.target.index, change: PathChange::Transform(quarter(first.rect, q, h, v)) },
            }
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
                let change = match first.target.kind {
                    ObjectKind::Image => Edit::EditPageImage { page, index: first.target.index, change: ImageEdit::RotateBy(d) },
                    _ => Edit::EditPageShape {
                        page,
                        index: first.target.index,
                        change: PathChange::Transform(pdfcraft_engine::rotate_about_centre(first.rect, d)),
                    },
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

    // Crop one picture: typed margins, shown on the page as they are typed.
    app.views[vi].objects.crop_preview = None;
    if single && first.target.kind == ObjectKind::Image && first.content_type == "image" {
        let info_page = app.session.get(id).and_then(|d| d.info.pages.get(page).cloned());
        if let Some(pg) = info_page {
            let (a, b) = (pg.user_to_view(first.rect[0] as f32, first.rect[1] as f32), pg.user_to_view(first.rect[2] as f32, first.rect[3] as f32));
            let view_box = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
            let mut draft = app.views[vi].objects.crop.filter(|c| c.page == page && c.index == first.target.index).unwrap_or(CropDraft {
                page,
                index: first.target.index,
                margins: [0.0; 4],
            });
            egui::CollapsingHeader::new(tl!("Crop image")).default_open(false).show(ui, |ui| {
                ui.label(egui::RichText::new(tl!("Hides the rest. The pixels stay in the file.")).small());
                let (w, h) = (view_box[2] - view_box[0], view_box[3] - view_box[1]);
                ui.horizontal(|ui| {
                    for (k, label) in [tl!("Left"), tl!("Top"), tl!("Right"), tl!("Bottom")].into_iter().enumerate() {
                        ui.label(label);
                        let limit = if k % 2 == 0 { w } else { h };
                        ui.add(egui::DragValue::new(&mut draft.margins[k]).range(0.0..=limit * 0.95).speed(0.5));
                    }
                });
                let m = draft.margins;
                let keep = [view_box[0] + m[0], view_box[1] + m[1], view_box[2] - m[2], view_box[3] - m[3]];
                let active = m.iter().any(|v| *v > 0.0) && keep[2] - keep[0] > 1.0 && keep[3] - keep[1] > 1.0;
                if active {
                    let (u, v) = (pg.view_to_user(keep[0], keep[1]), pg.view_to_user(keep[2], keep[3]));
                    let user = [u[0].min(v[0]), u[1].min(v[1]), u[0].max(v[0]), u[1].max(v[1])].map(f64::from);
                    app.views[vi].objects.crop_preview = Some(user);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(tl!("Crop")).clicked() {
                            action = Some((Edit::EditPageImage { page, index: first.target.index, change: ImageEdit::Crop(user) }, Keep::Image));
                            draft.margins = [0.0; 4];
                        }
                        if ui.button(tl!("Crop and discard hidden pixels")).clicked() {
                            action =
                                Some((Edit::EditPageImage { page, index: first.target.index, change: ImageEdit::CropPixels(user) }, Keep::Image));
                            draft.margins = [0.0; 4];
                        }
                    });
                }
            });
            app.views[vi].objects.crop = Some(draft);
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
