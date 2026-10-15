//! Edit a PDF ▸ objects: aligning and distributing a selection as displayed, the vector shapes
//! of a page, and cropping an image's pixels away.

use pdfcraft_edit::{ImageChange, PageImage, PathObject};

use crate::{Document, EditError, ObjectTarget};

/// How to line up the selected objects, as the page is displayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectAlign {
    Left,
    CenterHorizontal,
    Right,
    Top,
    CenterVertical,
    Bottom,
    /// Equal gaps between objects from the leftmost to the rightmost (three or more).
    DistributeHorizontal,
    /// Equal gaps from the topmost to the bottommost (three or more).
    DistributeVertical,
}

impl ObjectAlign {
    pub fn is_distribute(self) -> bool {
        matches!(self, Self::DistributeHorizontal | Self::DistributeVertical)
    }
}

impl Document {
    /// Edit a PDF: the vector shapes and inline images `page` draws (0-based), in drawing order.
    pub fn path_objects(&self, page: usize) -> Vec<PathObject> {
        self.editor.as_ref().and_then(|e| pdfcraft_edit::path_objects(&e.cos, page).ok()).unwrap_or_default()
    }

    /// The user-space offset for each of `targets` that lines them up (or spaces them evenly)
    /// as displayed. Objects already in place are left out; an error says why nothing can move.
    pub fn align_moves(&self, page: usize, targets: &[ObjectTarget], mode: ObjectAlign) -> Result<Vec<(ObjectTarget, [f64; 2])>, String> {
        let info = self.info.pages.get(page).ok_or("the page no longer exists")?;
        let inventory = self.editable_objects(page)?;
        let mut items: Vec<(ObjectTarget, [f64; 4])> = Vec::new();
        for target in targets {
            let object = inventory.iter().find(|o| o.target == *target).ok_or("a selected object no longer exists; select the objects again")?;
            if items.iter().any(|(t, _)| t == target) {
                return Err("an object was selected more than once".into());
            }
            let r = object.rect;
            let a = info.user_to_view(r[0] as f32, r[1] as f32).map(f64::from);
            let b = info.user_to_view(r[2] as f32, r[3] as f32).map(f64::from);
            items.push((*target, [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]));
        }
        let needed = if mode.is_distribute() { 3 } else { 2 };
        if items.len() < needed {
            return Err(format!("select at least {needed} objects"));
        }
        let extent = |index: usize, smallest: bool| {
            let values = items.iter().map(|(_, r)| r[index]);
            if smallest { values.fold(f64::INFINITY, f64::min) } else { values.fold(f64::NEG_INFINITY, f64::max) }
        };
        let (left, top, right, bottom) = (extent(0, true), extent(1, true), extent(2, false), extent(3, false));
        let mut deltas: Vec<[f64; 2]> = vec![[0.0, 0.0]; items.len()];
        for (delta, (_, r)) in deltas.iter_mut().zip(&items) {
            match mode {
                ObjectAlign::Left => delta[0] = left - r[0],
                ObjectAlign::Right => delta[0] = right - r[2],
                ObjectAlign::CenterHorizontal => delta[0] = (left + right) / 2.0 - (r[0] + r[2]) / 2.0,
                ObjectAlign::Top => delta[1] = top - r[1],
                ObjectAlign::Bottom => delta[1] = bottom - r[3],
                ObjectAlign::CenterVertical => delta[1] = (top + bottom) / 2.0 - (r[1] + r[3]) / 2.0,
                ObjectAlign::DistributeHorizontal | ObjectAlign::DistributeVertical => {}
            }
        }
        if mode.is_distribute() {
            let axis = usize::from(mode == ObjectAlign::DistributeVertical);
            let mut order: Vec<usize> = (0..items.len()).collect();
            order.sort_by(|a, b| items[*a].1[axis].total_cmp(&items[*b].1[axis]));
            let size = |i: usize| items[i].1[axis + 2] - items[i].1[axis];
            let total: f64 = order.iter().map(|i| size(*i)).sum();
            let first = items[order[0]].1[axis];
            let last = order.iter().map(|i| items[*i].1[axis + 2]).fold(f64::NEG_INFINITY, f64::max);
            let gap = ((last - first) - total) / (order.len() - 1) as f64;
            let mut at = first;
            for i in order {
                deltas[i][axis] = at - items[i].1[axis];
                at += size(i) + gap;
            }
        }
        let mut moves = Vec::new();
        for ((target, _), delta) in items.iter().zip(deltas) {
            if delta.iter().all(|v| v.abs() < 0.01) {
                continue;
            }
            moves.push((*target, self.object_move_offset(page, delta)?));
        }
        if moves.is_empty() {
            return Err("the objects are already in place".into());
        }
        Ok(moves)
    }
}

/// The picture holding only the pixels of `img` inside `rect` (user space), as the change that
/// draws it where those pixels were. The original image stays in the file for other uses.
pub(crate) fn crop_pixels(doc: &mut pdfcraft_cos::Document, img: &PageImage, rect: [f64; 4]) -> Result<ImageChange, EditError> {
    use image::{GenericImageView, ImageEncoder};
    let invalid = |m: &str| EditError::Edit(pdfcraft_edit::EditError::Invalid(m.into()));
    if img.is_form {
        return Err(invalid("grouped Form artwork has no pixels to crop"));
    }
    if !rect.iter().all(|v| v.is_finite()) || rect[2] <= rect[0] || rect[3] <= rect[1] {
        return Err(invalid("the crop box must be a non-empty rectangle"));
    }
    let object = img.object.ok_or_else(|| invalid("the image has no object"))?;
    let (ext, bytes) = pdfcraft_create::image_file(doc, object).map_err(|e| invalid(&e))?;
    let decoded = image::load_from_memory(&bytes).map_err(|e| invalid(&format!("the image cannot be decoded: {e}")))?;
    let (w, h) = decoded.dimensions();
    if u64::from(w) * u64::from(h) > 64 << 20 || w == 0 || h == 0 {
        return Err(invalid("the image is too large to crop"));
    }
    let [a, b, c, d, e, f] = img.matrix;
    let det = a * d - b * c;
    if !det.is_finite() || det.abs() < 1e-12 {
        return Err(invalid("the image has no area"));
    }
    // User space -> the image's unit square (the inverse of its placement).
    let inverse = |x: f64, y: f64| {
        let (x, y) = (x - e, y - f);
        ((d * x - c * y) / det, (-b * x + a * y) / det)
    };
    let corners = [(rect[0], rect[1]), (rect[2], rect[1]), (rect[2], rect[3]), (rect[0], rect[3])].map(|(x, y)| inverse(x, y));
    let u0 = corners.iter().map(|c| c.0).fold(f64::INFINITY, f64::min).clamp(0.0, 1.0);
    let u1 = corners.iter().map(|c| c.0).fold(f64::NEG_INFINITY, f64::max).clamp(0.0, 1.0);
    let v0 = corners.iter().map(|c| c.1).fold(f64::INFINITY, f64::min).clamp(0.0, 1.0);
    let v1 = corners.iter().map(|c| c.1).fold(f64::NEG_INFINITY, f64::max).clamp(0.0, 1.0);
    let (wf, hf) = (f64::from(w), f64::from(h));
    let (px0, px1) = ((u0 * wf).floor() as u32, ((u1 * wf).ceil() as u32).min(w));
    let (py0, py1) = (((1.0 - v1) * hf).floor() as u32, (((1.0 - v0) * hf).ceil() as u32).min(h));
    if px1 <= px0 || py1 <= py0 {
        return Err(invalid("the crop box does not overlap the image"));
    }
    if (px0, py0, px1, py1) == (0, 0, w, h) {
        return Err(invalid("the crop box covers the whole image"));
    }
    let part = decoded.crop_imm(px0, py0, px1 - px0, py1 - py0);
    let mut out = Vec::new();
    if (ext == "jpg" || ext == "jpeg") && !part.color().has_alpha() {
        let rgb = part.to_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92)
            .write_image(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)
            .map_err(|e| invalid(&format!("the cropped image cannot be saved: {e}")))?;
    } else {
        let rgba = part.to_rgba8();
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(rgba.as_raw(), rgba.width(), rgba.height(), image::ExtendedColorType::Rgba8)
            .map_err(|e| invalid(&format!("the cropped image cannot be saved: {e}")))?;
    }
    let name = if out.starts_with(&[0xFF, 0xD8]) { "cropped.jpg" } else { "cropped.png" };
    let (new, _) = crate::embed_image(doc, name, &out)?;
    let sub = [f64::from(px1 - px0) / wf, 0.0, 0.0, f64::from(py1 - py0) / hf, f64::from(px0) / wf, 1.0 - f64::from(py1) / hf];
    Ok(ImageChange::ReplaceCropped(new, sub))
}
