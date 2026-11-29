//! Direct Ink-Stroke Manipulation Engine for Handwritten & Scanned PDFs.
//!
//! Operates directly on handwritten ink pixels over a scanned page image (with zero OCR required),
//! preserving paper grain, lighting gradients, and notebook ruled lines / form underlines:
//!
//! - [`InkOp::Transform`]: lift pure handwritten ink from a box or freeform lasso polygon (with
//!   rule-preserving paper inpainting behind it), move/resize/rotate/duplicate it anywhere on the page.
//! - [`InkOp::Recolor`]: recolor handwritten ink (e.g. blue ballpoint ↔ black pen ↔ red markup ↔
//!   custom RGB) while preserving natural luminance shading, pen pressure, and underlying ruled lines.
//! - [`InkOp::WeightAndClean`]: thicken faint pencil/dry-pen strokes, thin heavy marker bleed,
//!   sharpen soft edges, and clean background smudges inside a selection.
//! - [`InkOp::Erase`]: precision rule-preserving ink eraser over a rectangle, lasso polygon, or
//!   freehand brush stroke.
//! - [`InkOp::Vectorize`]: extract ink contours inside the selection, erase the raster ink
//!   cleanly (preserving paper + ruled lines), and emit smooth resolution-independent cubic Bézier
//!   PDF vector paths (`m`/`c`/`f`) in the sampled pen colour.
//! - [`InkOp::FreehandPen`]: render smooth velocity/pressure-tapered natural pen strokes matched
//!   to the page's sampled ink colour, grain, and optical blur (either baked directly into the
//!   scan raster or drawn as smooth PDF vector ribbons).

use std::collections::HashMap;

use pdfcraft_content::Matrix;
use pdfcraft_cos::{Dict, Document, Object};

use crate::EditError;
use crate::handwriting::{erase_mask_preserving_rules, fit_local_paper, load_page_scan, rgb_to_raw};
use crate::scan::inpaint::{self, DetectedRule, PaperPlane};
use crate::scan::look::Rng;
use crate::scan::placed;
use crate::scan::raster::Raster;

/// User-space region selector for direct ink operations.
#[derive(Clone, Debug, PartialEq)]
pub enum InkSelection {
    /// Axis-aligned rectangle `[x0, y0, x1, y1]` in PDF user space (points).
    Rect([f64; 4]),
    /// Closed freeform lasso polygon `[[x, y], ...]` in PDF user space (points).
    Lasso(Vec<[f64; 2]>),
    /// Freehand eraser/selection brush stroke polyline with brush radius in points.
    BrushStroke { points: Vec<[f64; 2]>, radius_pt: f64 },
}

impl InkSelection {
    /// Axis-aligned bounding box in PDF user space.
    pub fn bbox(&self) -> Result<[f64; 4], EditError> {
        match self {
            Self::Rect(r) => {
                if !r.iter().all(|v| v.is_finite()) {
                    return Err(EditError::Invalid("selection rectangle contains invalid coordinates".into()));
                }
                Ok([r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])])
            }
            Self::Lasso(pts) => {
                if pts.len() < 3 || !pts.iter().flatten().all(|v| v.is_finite()) {
                    return Err(EditError::Invalid("lasso selection needs at least 3 finite points".into()));
                }
                Ok(pts.iter().fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |b, p| {
                    [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
                }))
            }
            Self::BrushStroke { points, radius_pt } => {
                if points.is_empty() || !radius_pt.is_finite() || *radius_pt <= 0.0 || !points.iter().flatten().all(|v| v.is_finite()) {
                    return Err(EditError::Invalid("brush stroke needs at least one point and positive radius".into()));
                }
                let r = *radius_pt;
                let b = points.iter().fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |b, p| {
                    [b[0].min(p[0] - r), b[1].min(p[1] - r), b[2].max(p[0] + r), b[3].max(p[1] + r)]
                });
                Ok(b)
            }
        }
    }

    fn contains_user(&self, p: [f64; 2]) -> bool {
        match self {
            Self::Rect(r) => {
                let (x0, x1) = (r[0].min(r[2]), r[0].max(r[2]));
                let (y0, y1) = (r[1].min(r[3]), r[1].max(r[3]));
                p[0] >= x0 && p[0] <= x1 && p[1] >= y0 && p[1] <= y1
            }
            Self::Lasso(poly) => point_in_polygon(p, poly),
            Self::BrushStroke { points, radius_pt } => {
                let r2 = radius_pt * radius_pt;
                if points.len() == 1 {
                    let dx = p[0] - points[0][0];
                    let dy = p[1] - points[0][1];
                    return dx * dx + dy * dy <= r2;
                }
                points.windows(2).any(|w| dist_sq_point_seg(p, w[0], w[1]) <= r2)
            }
        }
    }
}

/// One freehand pen stroke: sequence of `[x_pt, y_pt, pressure]` samples in user space
/// (`pressure` in `0.2..=2.0`, default `1.0`).
#[derive(Clone, Debug, PartialEq)]
pub struct FreehandStroke {
    pub points: Vec<[f64; 3]>,
}

/// Direct ink manipulation operation executed by [`apply_ink_op`].
#[derive(Clone, Debug, PartialEq)]
pub enum InkOp {
    /// Lift handwritten ink cleanly off the page (inpainting paper + ruled lines behind it unless
    /// `duplicate` is `true`), then place it shifted by `offset_pt`, scaled by `scale`, and
    /// rotated counter-clockwise by `rotate_deg`.
    Transform { selection: InkSelection, offset_pt: [f64; 2], scale: [f64; 2], rotate_deg: f64, duplicate: bool },
    /// Recolor foreground handwritten ink to `target_rgb` while preserving luminance shading,
    /// anti-aliasing, paper grain, and underlying ruled lines.
    Recolor { selection: InkSelection, target_rgb: [u8; 3] },
    /// Thicken (`delta_px > 0`) or thin (`delta_px < 0`) handwritten ink strokes, optionally
    /// sharpening edges (`sharpen` in `0.0..=1.0`) and removing faint smudges (`clean_smudges`).
    WeightAndClean { selection: InkSelection, delta_px: f32, sharpen: f32, clean_smudges: bool },
    /// Erase handwritten ink inside `selection` while seamlessly preserving shadowed paper grain
    /// and notebook ruled lines / form underlines.
    Erase { selection: InkSelection },
    /// Trace ink inside `selection` into smooth cubic Bézier PDF vector paths, erase the blurry
    /// raster ink (preserving paper + ruled lines), and place the crisp vector ink on top.
    Vectorize {
        selection: InkSelection,
        /// Optional override colour; `None` samples the page's natural pen ink colour.
        color_override: Option<[u8; 3]>,
    },
    /// Write smooth variable-width natural pen strokes onto the page.
    FreehandPen {
        strokes: Vec<FreehandStroke>,
        width_pt: f64,
        /// Optional RGB colour; `None` auto-samples the nearest handwriting ink colour on the page.
        color: Option<[u8; 3]>,
        /// When `true` and a scanned page image exists underneath, bakes ink directly into the
        /// scan matching its optical blur and grain; otherwise draws smooth PDF vector ribbons.
        bake_into_scan: bool,
    },
}

/// Summary returned after [`apply_ink_op`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InkOpReport {
    pub affected_pixels: usize,
    pub rules_preserved: usize,
    pub vector_contours: usize,
}

/// Execute a direct ink manipulation operation on `page` of `doc`.
pub fn apply_ink_op(doc: &mut Document, page: usize, op: &InkOp) -> Result<InkOpReport, EditError> {
    match op {
        InkOp::FreehandPen { strokes, width_pt, color, bake_into_scan } => apply_freehand_pen(doc, page, strokes, *width_pt, *color, *bake_into_scan),
        InkOp::Erase { selection } => {
            let bbox = selection.bbox()?;
            let (image, img_dict, mut raster) = load_page_scan(doc, page, bbox)?;
            let inv = Matrix(image.matrix).invert().ok_or_else(|| EditError::Invalid("image has zero area".into()))?;
            let (px_box, sel_mask, ink_mask, _alpha, rules, plane, _bg_raw, grain) = extract_selection_ink(&raster, &image, inv, selection, bbox)?;
            let [x0, y0, x1, y1] = px_box;
            let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
            let mut erase_mask = vec![false; bw * bh];
            for i in 0..bw * bh {
                erase_mask[i] = sel_mask[i] && ink_mask[i];
            }
            dilate_mask(&mut erase_mask, bw, bh, 2);
            let mut rng = Rng::new(0xE2A5_E14C ^ (page as u64).wrapping_mul(131));
            let affected = erase_mask_preserving_rules(&mut raster, x0, y0, bw, bh, &erase_mask, &rules, &plane, &grain, &mut rng);
            write_back_scan(doc, page, &image, &img_dict, &raster)?;
            Ok(InkOpReport { affected_pixels: affected, rules_preserved: rules.len(), vector_contours: 0 })
        }
        InkOp::Recolor { selection, target_rgb } => {
            let bbox = selection.bbox()?;
            let (image, img_dict, mut raster) = load_page_scan(doc, page, bbox)?;
            let inv = Matrix(image.matrix).invert().ok_or_else(|| EditError::Invalid("image has zero area".into()))?;
            let (px_box, sel_mask, _ink_mask, alpha, rules, plane, _bg_raw, _grain) = extract_selection_ink(&raster, &image, inv, selection, bbox)?;
            let [x0, y0, x1, y1] = px_box;
            let bw = x1 - x0 + 1;
            let target_raw = rgb_to_raw(*target_rgb, &raster.model, raster.n);
            let max = f32::from(raster.max());
            let mut affected = 0usize;
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let i = (y - y0) * bw + (x - x0);
                    if !sel_mask[i] {
                        continue;
                    }
                    let a = alpha[i];
                    if a < 0.03 {
                        continue;
                    }
                    let p = (y * raster.w + x) * raster.n;
                    let Some(dst) = raster.data.get_mut(p..p + raster.n) else { continue };
                    for (c, d) in dst.iter_mut().enumerate() {
                        let bg = plane.channel_at(x, y, c);
                        let ink_c = target_raw.get(c).copied().unwrap_or(20.0);
                        // Re-composite over exact local paper lighting using original ink alpha `a`!
                        let v = bg * (1.0 - a) + ink_c * a;
                        *d = v.round().clamp(0.0, max) as u8;
                    }
                    affected += 1;
                }
            }
            write_back_scan(doc, page, &image, &img_dict, &raster)?;
            Ok(InkOpReport { affected_pixels: affected, rules_preserved: rules.len(), vector_contours: 0 })
        }
        InkOp::WeightAndClean { selection, delta_px, sharpen, clean_smudges } => {
            let bbox = selection.bbox()?;
            let (image, img_dict, mut raster) = load_page_scan(doc, page, bbox)?;
            let inv = Matrix(image.matrix).invert().ok_or_else(|| EditError::Invalid("image has zero area".into()))?;
            let (px_box, sel_mask, _ink_mask, mut alpha, rules, plane, bg_raw, grain) = extract_selection_ink(&raster, &image, inv, selection, bbox)?;
            let [x0, y0, x1, y1] = px_box;
            let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
            // Measure average ink colour before modifying.
            let sampled_ink = sample_ink_raw(&raster, x0, y0, bw, bh, &alpha, &bg_raw);
            // Clean faint smudges by thresholding weak alpha noise.
            if *clean_smudges {
                for a in &mut alpha {
                    if *a < 0.22 {
                        *a = 0.0;
                    } else {
                        *a = ((*a - 0.16) / 0.84).clamp(0.0, 1.0);
                    }
                }
            }
            // Morphological thicken (`delta_px > 0`) or thin (`delta_px < 0`) in smooth alpha space.
            let steps = delta_px.abs().round().clamp(0.0, 4.0) as usize;
            let frac = delta_px.abs().clamp(0.0, 4.0) - (steps.saturating_sub(1)) as f32;
            for s in 0..steps {
                let blend = if s + 1 == steps { frac.clamp(0.2, 1.0) } else { 1.0 };
                let prev = alpha.clone();
                for y in 0..bh {
                    for x in 0..bw {
                        let i = y * bw + x;
                        let mut ext = prev[i];
                        for (dx, dy) in [(-1isize, 0), (1, 0), (0, -1), (0, 1)] {
                            let (nx, ny) = (x as isize + dx, y as isize + dy);
                            if nx >= 0 && ny >= 0 && (nx as usize) < bw && (ny as usize) < bh {
                                let nv = prev[ny as usize * bw + nx as usize];
                                ext = if *delta_px > 0.0 { ext.max(nv) } else { ext.min(nv) };
                            }
                        }
                        alpha[i] = prev[i] * (1.0 - blend) + ext * blend;
                    }
                }
            }
            // Edge sharpening via smooth S-curve contrast on alpha.
            let sh = sharpen.clamp(0.0, 1.0);
            if sh > 0.01 {
                let gain = 1.0 + sh * 2.2;
                for a in &mut alpha {
                    *a = ((*a - 0.5) * gain + 0.5).clamp(0.0, 1.0);
                }
            }
            // Erase original ink cleanly (preserving rules), then lay modified alpha cleanly!
            let mut old_mask = vec![false; bw * bh];
            for i in 0..bw * bh {
                old_mask[i] = sel_mask[i] && (alpha[i] > 0.02 || _ink_mask[i]);
            }
            dilate_mask(&mut old_mask, bw, bh, 1);
            let mut rng = Rng::new(0xC1EA_414B ^ page as u64);
            erase_mask_preserving_rules(&mut raster, x0, y0, bw, bh, &old_mask, &rules, &plane, &grain, &mut rng);
            let max = f32::from(raster.max());
            let mut affected = 0usize;
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let i = (y - y0) * bw + (x - x0);
                    if !sel_mask[i] || alpha[i] < 0.02 {
                        continue;
                    }
                    let a = alpha[i];
                    let p = (y * raster.w + x) * raster.n;
                    let Some(dst) = raster.data.get_mut(p..p + raster.n) else { continue };
                    for (c, d) in dst.iter_mut().enumerate() {
                        let v = f32::from(*d) * (1.0 - a) + sampled_ink[c] * a;
                        *d = v.round().clamp(0.0, max) as u8;
                    }
                    affected += 1;
                }
            }
            write_back_scan(doc, page, &image, &img_dict, &raster)?;
            Ok(InkOpReport { affected_pixels: affected, rules_preserved: rules.len(), vector_contours: 0 })
        }
        InkOp::Transform { selection, offset_pt, scale, rotate_deg, duplicate } => {
            let bbox = selection.bbox()?;
            let (image, img_dict, mut raster) = load_page_scan(doc, page, bbox)?;
            let inv = Matrix(image.matrix).invert().ok_or_else(|| EditError::Invalid("image has zero area".into()))?;
            let (px_box, sel_mask, ink_mask, alpha, rules, plane, _bg_raw, grain) = extract_selection_ink(&raster, &image, inv, selection, bbox)?;
            let [x0, y0, x1, y1] = px_box;
            let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
            let n = raster.n;

            // Lift clean foreground ink colours & alpha before erasing source!
            let mut lifted_rgb = vec![0u8; bw * bh * n];
            let mut lifted_alpha = vec![0.0f32; bw * bh];
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let i = (y - y0) * bw + (x - x0);
                    if !sel_mask[i] || alpha[i] < 0.02 {
                        continue;
                    }
                    lifted_alpha[i] = alpha[i];
                    let p = (y * raster.w + x) * n;
                    if let Some(px) = raster.data.get(p..p + n) {
                        lifted_rgb[i * n..i * n + n].copy_from_slice(px);
                    }
                }
            }

            // Erase source ink cleanly (unless duplicating!), reconstructing paper + ruled lines!
            let mut rng = Rng::new(0x11F7_40BE ^ page as u64);
            if !duplicate {
                let mut erase_mask = vec![false; bw * bh];
                for i in 0..bw * bh {
                    erase_mask[i] = sel_mask[i] && ink_mask[i];
                }
                dilate_mask(&mut erase_mask, bw, bh, 2);
                erase_mask_preserving_rules(&mut raster, x0, y0, bw, bh, &erase_mask, &rules, &plane, &grain, &mut rng);
            }

            // Compute pixel offset & affine transform about selection centre.
            let c_user = [(bbox[0] + bbox[2]) * 0.5, (bbox[1] + bbox[3]) * 0.5];
            let c_new_user = [c_user[0] + offset_pt[0], c_user[1] + offset_pt[1]];
            let to_px = |p: [f64; 2]| {
                let (u, v) = inv.apply(p[0], p[1]);
                [u * raster.w as f64, (1.0 - v) * raster.h as f64]
            };
            let c_src = to_px(c_user);
            let c_dst = to_px(c_new_user);
            let sx = scale[0].clamp(0.15, 6.0);
            let sy = scale[1].clamp(0.15, 6.0);
            // Note: PDF user space y is up, image y is down, so CCW rotate in user space is CW in image coords.
            let rad = (-rotate_deg).to_radians();
            let (sr, cr) = rad.sin_cos();

            // Compute destination pixel bbox.
            let corners = [[x0 as f64, y0 as f64], [x1 as f64, y0 as f64], [x0 as f64, y1 as f64], [x1 as f64, y1 as f64]];
            let mut dx0 = f64::INFINITY;
            let mut dy0 = f64::INFINITY;
            let mut dx1 = f64::NEG_INFINITY;
            let mut dy1 = f64::NEG_INFINITY;
            for [px, py] in corners {
                let rx = (px - c_src[0]) * sx;
                let ry = (py - c_src[1]) * sy;
                let tx = c_dst[0] + rx * cr - ry * sr;
                let ty = c_dst[1] + rx * sr + ry * cr;
                dx0 = dx0.min(tx);
                dy0 = dy0.min(ty);
                dx1 = dx1.max(tx);
                dy1 = dy1.max(ty);
            }
            let ix0 = (dx0.floor().max(0.0) as usize).min(raster.w.saturating_sub(1));
            let iy0 = (dy0.floor().max(0.0) as usize).min(raster.h.saturating_sub(1));
            let ix1 = (dx1.ceil().max(0.0) as usize).min(raster.w.saturating_sub(1));
            let iy1 = (dy1.ceil().max(0.0) as usize).min(raster.h.saturating_sub(1));

            let max = f32::from(raster.max());
            let mut affected = 0usize;
            for dy in iy0..=iy1 {
                for dx in ix0..=ix1 {
                    let rx = dx as f64 - c_dst[0];
                    let ry = dy as f64 - c_dst[1];
                    let ux = (rx * cr + ry * sr) / sx + c_src[0] - x0 as f64;
                    let uy = (-rx * sr + ry * cr) / sy + c_src[1] - y0 as f64;
                    if ux < 0.0 || uy < 0.0 || ux >= (bw - 1) as f64 || uy >= (bh - 1) as f64 {
                        continue;
                    }
                    let u0 = ux.floor() as usize;
                    let v0 = uy.floor() as usize;
                    let fx = (ux - u0 as f64) as f32;
                    let fy = (uy - v0 as f64) as f32;
                    let a00 = lifted_alpha[v0 * bw + u0];
                    let a10 = lifted_alpha[v0 * bw + u0 + 1];
                    let a01 = lifted_alpha[(v0 + 1) * bw + u0];
                    let a11 = lifted_alpha[(v0 + 1) * bw + u0 + 1];
                    let a = ((a00 * (1.0 - fx) + a10 * fx) * (1.0 - fy) + (a01 * (1.0 - fx) + a11 * fx) * fy).clamp(0.0, 1.0);
                    if a < 0.025 {
                        continue;
                    }
                    let p = (dy * raster.w + dx) * n;
                    let Some(dst) = raster.data.get_mut(p..p + n) else { continue };
                    for (c, d) in dst.iter_mut().enumerate() {
                        let c00 = f32::from(lifted_rgb[(v0 * bw + u0) * n + c]);
                        let c10 = f32::from(lifted_rgb[(v0 * bw + u0 + 1) * n + c]);
                        let c01 = f32::from(lifted_rgb[((v0 + 1) * bw + u0) * n + c]);
                        let c11 = f32::from(lifted_rgb[((v0 + 1) * bw + u0 + 1) * n + c]);
                        let src_c = (c00 * (1.0 - fx) + c10 * fx) * (1.0 - fy) + (c01 * (1.0 - fx) + c11 * fx) * fy;
                        let v = f32::from(*d) * (1.0 - a) + src_c * a;
                        *d = v.round().clamp(0.0, max) as u8;
                    }
                    affected += 1;
                }
            }
            write_back_scan(doc, page, &image, &img_dict, &raster)?;
            Ok(InkOpReport { affected_pixels: affected, rules_preserved: rules.len(), vector_contours: 0 })
        }
        InkOp::Vectorize { selection, color_override } => {
            let bbox = selection.bbox()?;
            let (image, img_dict, mut raster) = load_page_scan(doc, page, bbox)?;
            let inv = Matrix(image.matrix).invert().ok_or_else(|| EditError::Invalid("image has zero area".into()))?;
            let (px_box, sel_mask, ink_mask, alpha, rules, plane, bg_raw, grain) = extract_selection_ink(&raster, &image, inv, selection, bbox)?;
            let [x0, y0, x1, y1] = px_box;
            let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);

            let ink_rgb = color_override.unwrap_or_else(|| {
                let raw = sample_ink_raw(&raster, x0, y0, bw, bh, &alpha, &bg_raw);
                [
                    raw.first().copied().unwrap_or(20.0).round().clamp(0.0, 255.0) as u8,
                    raw.get(1).copied().unwrap_or(raw[0]).round().clamp(0.0, 255.0) as u8,
                    raw.get(2).copied().unwrap_or(raw[0]).round().clamp(0.0, 255.0) as u8,
                ]
            });

            // Trace smooth closed cubic Bézier vector contours (outer + inner hole loops!).
            let bin: Vec<bool> = (0..bw * bh).map(|i| sel_mask[i] && alpha[i] >= 0.30).collect();
            let contours = trace_smooth_contours(&bin, bw, bh);
            if contours.is_empty() {
                return Ok(InkOpReport::default());
            }

            // Erase original raster ink cleanly (preserving paper & ruled lines).
            let mut erase_mask = vec![false; bw * bh];
            for i in 0..bw * bh {
                erase_mask[i] = sel_mask[i] && ink_mask[i];
            }
            dilate_mask(&mut erase_mask, bw, bh, 2);
            let mut rng = Rng::new(0xBEC7_0212 ^ page as u64);
            let affected = erase_mask_preserving_rules(&mut raster, x0, y0, bw, bh, &erase_mask, &rules, &plane, &grain, &mut rng);
            write_back_scan(doc, page, &image, &img_dict, &raster)?;

            // Emit smooth compound PDF vector path with even-odd fill (`f*`) so inner counters stay open!
            let to_user = |px: f64, py: f64| {
                let (ux, uy) = Matrix(image.matrix).apply(px / raster.w as f64, 1.0 - py / raster.h as f64);
                [ux, uy]
            };
            let mut ops = Vec::new();
            ops.extend_from_slice(
                format!("q\n{:.4} {:.4} {:.4} rg\n", f64::from(ink_rgb[0]) / 255.0, f64::from(ink_rgb[1]) / 255.0, f64::from(ink_rgb[2]) / 255.0)
                    .as_bytes(),
            );
            for poly in &contours {
                if poly.len() < 3 {
                    continue;
                }
                let start = to_user(x0 as f64 + poly[0][0], y0 as f64 + poly[0][1]);
                ops.extend_from_slice(format!("{:.3} {:.3} m\n", start[0], start[1]).as_bytes());
                let m = poly.len();
                for i in 0..m {
                    let p0 = poly[(i + m - 1) % m];
                    let p1 = poly[i];
                    let p2 = poly[(i + 1) % m];
                    let p3 = poly[(i + 2) % m];
                    let c1 = to_user(x0 as f64 + p1[0] + (p2[0] - p0[0]) / 6.0, y0 as f64 + p1[1] + (p2[1] - p0[1]) / 6.0);
                    let c2 = to_user(x0 as f64 + p2[0] - (p3[0] - p1[0]) / 6.0, y0 as f64 + p2[1] - (p3[1] - p1[1]) / 6.0);
                    let to = to_user(x0 as f64 + p2[0], y0 as f64 + p2[1]);
                    ops.extend_from_slice(format!("{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c\n", c1[0], c1[1], c2[0], c2[1], to[0], to[1]).as_bytes());
                }
                ops.extend_from_slice(b"h\n");
            }
            ops.extend_from_slice(b"f*\nQ\n");
            let page_obj = crate::text::page_dict(doc, page)?;
            crate::place_tagged(doc, &page_obj, "VectorInk", ops, false)?;

            Ok(InkOpReport { affected_pixels: affected, rules_preserved: rules.len(), vector_contours: contours.len() })
        }
    }
}

/// Write smooth natural-pen tapered strokes (either baked directly into the scanned page image
/// with matching pen colour/blur/grain, OR emitted as crisp tapered PDF vector ink ribbons).
fn apply_freehand_pen(
    doc: &mut Document,
    page: usize,
    strokes: &[FreehandStroke],
    width_pt: f64,
    color: Option<[u8; 3]>,
    bake_into_scan: bool,
) -> Result<InkOpReport, EditError> {
    if strokes.is_empty() || !width_pt.is_finite() || width_pt <= 0.0 {
        return Err(EditError::Invalid("freehand pen needs at least one stroke and positive width".into()));
    }
    let bbox = strokes.iter().flat_map(|s| s.points.iter()).fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |b, p| {
        [b[0].min(p[0] - width_pt * 2.0), b[1].min(p[1] - width_pt * 2.0), b[2].max(p[0] + width_pt * 2.0), b[3].max(p[1] + width_pt * 2.0)]
    });
    if !bbox.iter().all(|v| v.is_finite()) {
        return Err(EditError::Invalid("freehand stroke points must be finite".into()));
    }

    // Try to auto-sample pen colour from surrounding scan handwriting if `color` is `None`.
    let scan_attempt = load_page_scan(doc, page, bbox).ok();
    let pen_rgb = color.unwrap_or_else(|| {
        if let Some((ref img, _, ref r)) = scan_attempt {
            let expanded = [bbox[0] - 48.0, bbox[1] - 48.0, bbox[2] + 48.0, bbox[3] + 48.0];
            if let Ok(style) = crate::handwriting::analyze_handwriting_region(doc, page, expanded) {
                let _ = (img, r);
                return style.ink_rgb;
            }
        }
        [24, 52, 138] // Natural blue ballpoint default
    });

    if bake_into_scan
        && let Some((image, img_dict, mut raster)) = scan_attempt
        && let Some(inv) = Matrix(image.matrix).invert()
    {
        let to_px = |x: f64, y: f64| {
            let (u, v) = inv.apply(x, y);
            [u * raster.w as f64, (1.0 - v) * raster.h as f64]
        };
        let p0 = to_px(bbox[0], bbox[1]);
        let p1 = to_px(bbox[0] + 1.0, bbox[1]);
        let px_per_pt = (p1[0] - p0[0]).hypot(p1[1] - p0[1]).clamp(0.5, 16.0);
        let base_r_px = (width_pt * px_per_pt * 0.5).clamp(0.75, 48.0);
        let ink_raw = rgb_to_raw(pen_rgb, &raster.model, raster.n);
        let max = f32::from(raster.max());
        let mut rng = Rng::new(0xF2EE_4A4D ^ page as u64);
        let mut affected = 0usize;

        for stroke in strokes {
            if stroke.points.is_empty() {
                continue;
            }
            let sampled = densify_catmull_rom(&stroke.points, 0.35 / px_per_pt.max(0.5));
            let total = sampled.len().max(1);
            for (idx, pt) in sampled.iter().enumerate() {
                let px = to_px(pt[0], pt[1]);
                // Natural pen entry/exit taper over first & last 10% of the stroke.
                let t = idx as f64 / total as f64;
                let taper = (t / 0.08).min(1.0).min(((1.0 - t) / 0.10).min(1.0)).max(0.35);
                let pressure = pt[2].clamp(0.25, 2.0);
                let rad = (base_r_px * pressure * taper).clamp(0.6, 48.0);
                let ix0 = ((px[0] - rad - 1.5).floor().max(0.0) as usize).min(raster.w.saturating_sub(1));
                let iy0 = ((px[1] - rad - 1.5).floor().max(0.0) as usize).min(raster.h.saturating_sub(1));
                let ix1 = ((px[0] + rad + 1.5).ceil().max(0.0) as usize).min(raster.w.saturating_sub(1));
                let iy1 = ((px[1] + rad + 1.5).ceil().max(0.0) as usize).min(raster.h.saturating_sub(1));
                for y in iy0..=iy1 {
                    for x in ix0..=ix1 {
                        let d = (x as f64 + 0.5 - px[0]).hypot(y as f64 + 0.5 - px[1]);
                        if d >= rad + 1.1 {
                            continue;
                        }
                        let alpha = ((rad + 0.8 - d) / 1.4).clamp(0.0, 1.0) as f32 * 0.92;
                        let p = (y * raster.w + x) * raster.n;
                        let Some(dst) = raster.data.get_mut(p..p + raster.n) else { continue };
                        let z = ((rng.next() % 1000) as f32 / 500.0) - 1.0;
                        for (c, dch) in dst.iter_mut().enumerate() {
                            let ink_v = (ink_raw[c] + z * 3.5).clamp(0.0, max);
                            let under = f32::from(*dch);
                            // Don't double-darken pixels already painted darker by this stroke.
                            let blended = under * (1.0 - alpha) + ink_v * alpha;
                            let v = under.min(blended + 6.0 * (1.0 - alpha));
                            *dch = v.round().clamp(0.0, max) as u8;
                        }
                        affected += 1;
                    }
                }
            }
        }
        write_back_scan(doc, page, &image, &img_dict, &raster)?;
        return Ok(InkOpReport { affected_pixels: affected, rules_preserved: 0, vector_contours: 0 });
    }

    // Vector ribbon mode: smooth variable-width filled PDF paths!
    let mut ops = Vec::new();
    ops.extend_from_slice(
        format!("q\n{:.4} {:.4} {:.4} rg\n", f64::from(pen_rgb[0]) / 255.0, f64::from(pen_rgb[1]) / 255.0, f64::from(pen_rgb[2]) / 255.0).as_bytes(),
    );
    let mut contours = 0usize;
    for stroke in strokes {
        let sampled = densify_catmull_rom(&stroke.points, 0.75);
        if sampled.len() < 2 {
            continue;
        }
        let ribbon = build_tapered_ribbon(&sampled, width_pt * 0.5);
        if ribbon.len() < 3 {
            continue;
        }
        ops.extend_from_slice(format!("{:.3} {:.3} m\n", ribbon[0][0], ribbon[0][1]).as_bytes());
        for pt in &ribbon[1..] {
            ops.extend_from_slice(format!("{:.3} {:.3} l\n", pt[0], pt[1]).as_bytes());
        }
        ops.extend_from_slice(b"h f\n");
        contours += 1;
    }
    ops.extend_from_slice(b"Q\n");
    let page_obj = crate::text::page_dict(doc, page)?;
    crate::place_tagged(doc, &page_obj, "FreehandInk", ops, false)?;
    Ok(InkOpReport { affected_pixels: 0, rules_preserved: 0, vector_contours: contours })
}

#[allow(clippy::type_complexity)]
fn extract_selection_ink(
    r: &Raster,
    image: &crate::scan::placed::ShownImage,
    inv: Matrix,
    selection: &InkSelection,
    bbox: [f64; 4],
) -> Result<([usize; 4], Vec<bool>, Vec<bool>, Vec<f32>, Vec<DetectedRule>, PaperPlane, Vec<u8>, Vec<Vec<f32>>), EditError> {
    let corners = [[bbox[0], bbox[1]], [bbox[2], bbox[1]], [bbox[0], bbox[3]], [bbox[2], bbox[3]]].map(|[x, y]| {
        let (u, v) = inv.apply(x, y);
        [u * r.w as f64, (1.0 - v) * r.h as f64]
    });
    let x0 = (corners.iter().map(|c| c[0]).fold(f64::INFINITY, f64::min).floor().max(0.0) as usize).min(r.w.saturating_sub(1));
    let y0 = (corners.iter().map(|c| c[1]).fold(f64::INFINITY, f64::min).floor().max(0.0) as usize).min(r.h.saturating_sub(1));
    let x1 = (corners.iter().map(|c| c[0]).fold(f64::NEG_INFINITY, f64::max).ceil().max(0.0) as usize).min(r.w.saturating_sub(1));
    let y1 = (corners.iter().map(|c| c[1]).fold(f64::NEG_INFINITY, f64::max).ceil().max(0.0) as usize).min(r.h.saturating_sub(1));
    if x1 <= x0 + 1 || y1 <= y0 + 1 {
        return Err(EditError::Invalid("selection covers fewer than 2 image pixels".into()));
    }
    let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
    if bw.saturating_mul(bh) > 25_000_000 {
        return Err(EditError::Invalid("selection is too large".into()));
    }

    let n = r.n;
    let (plane, bg_raw, noise, grain) = fit_local_paper(r, [x0, y0, x1, y1]);
    let rules = inpaint::detect_rules(r, x0, y0, x1, y1, noise);
    let rule_tol = (4.5 * noise).clamp(24.0, 34.0);
    let thresh = (3.6 * noise).max(16.0);

    let mut sel_mask = vec![false; bw * bh];
    let mut ink_mask = vec![false; bw * bh];
    let mut alpha = vec![0.0f32; bw * bh];
    let mut max_drop = thresh + 30.0;
    let mut drops = vec![0.0f32; bw * bh];

    let fwd = Matrix(image.matrix);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let i = (y - y0) * bw + (x - x0);
            let (ux, uy) = fwd.apply((x as f64 + 0.5) / r.w as f64, 1.0 - (y as f64 + 0.5) / r.h as f64);
            if !selection.contains_user([ux, uy]) {
                continue;
            }
            sel_mask[i] = true;
            if rules.iter().any(|rule| rule.is_pure_rule_pixel(r, x, y, rule_tol)) {
                continue;
            }
            let p = y * r.w + x;
            let ldrop = (plane.lum_at(x, y) - r.lum(p)).max(0.0);
            let mut cdrop = ldrop;
            if let Some(px) = r.data.get(p * n..p * n + n) {
                let mut sum = 0.0f32;
                for (c, &v) in px.iter().enumerate().take(n) {
                    let d = plane.channel_at(x, y, c) - f32::from(v);
                    sum += d * d;
                }
                cdrop = ldrop.max((sum / n.max(1) as f32).sqrt());
            }
            if cdrop > thresh {
                ink_mask[i] = true;
                drops[i] = cdrop;
                max_drop = max_drop.max(cdrop);
            }
        }
    }
    let denom = (max_drop - thresh * 0.4).max(20.0);
    for i in 0..bw * bh {
        if drops[i] > 0.0 {
            alpha[i] = ((drops[i] - thresh * 0.4) / denom).clamp(0.0, 1.0);
        }
    }
    Ok(([x0, y0, x1, y1], sel_mask, ink_mask, alpha, rules, plane, bg_raw, grain))
}

fn sample_ink_raw(r: &Raster, x0: usize, y0: usize, bw: usize, bh: usize, alpha: &[f32], bg_raw: &[u8]) -> Vec<f32> {
    let n = r.n;
    let mut chans: Vec<Vec<u8>> = (0..n).map(|_| Vec::new()).collect();
    for dy in 0..bh {
        for dx in 0..bw {
            if alpha[dy * bw + dx] >= 0.55 {
                let p = ((y0 + dy) * r.w + (x0 + dx)) * n;
                if let Some(px) = r.data.get(p..p + n) {
                    for (c, &v) in px.iter().enumerate() {
                        chans[c].push(v);
                    }
                }
            }
        }
    }
    chans
        .into_iter()
        .enumerate()
        .map(|(c, mut v)| {
            if v.is_empty() {
                f32::from(bg_raw.get(c).copied().unwrap_or(30)).min(40.0)
            } else {
                v.sort_unstable();
                f32::from(v[v.len() / 2])
            }
        })
        .collect()
}

fn write_back_scan(
    doc: &mut Document,
    page: usize,
    image: &crate::scan::placed::ShownImage,
    img_dict: &Dict,
    raster: &Raster,
) -> Result<(), EditError> {
    let encoded = raster.encode(img_dict)?;
    let new_img_ref = doc.add(Object::Stream(encoded));
    let p = crate::text::page_dict(doc, page)?;
    let mut res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    placed::put_image(doc, &mut res, image, new_img_ref)?;
    doc.update_dict(p.obj, |d| {
        d.set(b"Resources".to_vec(), Object::Dict(res));
    })?;
    Ok(())
}

fn dilate_mask(mask: &mut [bool], bw: usize, bh: usize, rounds: usize) {
    for _ in 0..rounds {
        let prev = mask.to_vec();
        for y in 0..bh {
            for x in 0..bw {
                if prev[y * bw + x] {
                    continue;
                }
                let near = [(-1isize, 0), (1, 0), (0, -1), (0, 1)].iter().any(|&(dx, dy)| {
                    let (nx, ny) = (x as isize + dx, y as isize + dy);
                    nx >= 0 && ny >= 0 && (nx as usize) < bw && (ny as usize) < bh && prev[ny as usize * bw + nx as usize]
                });
                if near {
                    mask[y * bw + x] = true;
                }
            }
        }
    }
}

fn point_in_polygon(p: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    let mut j = n.saturating_sub(1);
    for i in 0..n {
        let (xi, yi) = (poly[i][0], poly[i][1]);
        let (xj, yj) = (poly[j][0], poly[j][1]);
        let crosses = (yi > p[1]) != (yj > p[1]);
        if crosses && p[0] < (xj - xi) * (p[1] - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn dist_sq_point_seg(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let l2 = dx * dx + dy * dy;
    if l2 <= 1e-12 {
        return (p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0);
    (p[0] - (a[0] + t * dx)).powi(2) + (p[1] - (a[1] + t * dy)).powi(2)
}

/// Catmull-Rom spline densification for smooth natural pen strokes.
fn densify_catmull_rom(pts: &[[f64; 3]], step_pt: f64) -> Vec<[f64; 3]> {
    if pts.len() <= 1 {
        return pts.to_vec();
    }
    let step = step_pt.max(0.2);
    let mut out = Vec::new();
    let n = pts.len();
    for i in 0..n - 1 {
        let p0 = pts[i.saturating_sub(1)];
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = pts[(i + 2).min(n - 1)];
        let dist = (p2[0] - p1[0]).hypot(p2[1] - p1[1]);
        let steps = ((dist / step).ceil() as usize).clamp(1, 200);
        for s in 0..steps {
            let t = s as f64 / steps as f64;
            let t2 = t * t;
            let t3 = t2 * t;
            let mut v = [0.0; 3];
            for k in 0..3 {
                v[k] = 0.5
                    * ((2.0 * p1[k])
                        + (-p0[k] + p2[k]) * t
                        + (2.0 * p0[k] - 5.0 * p1[k] + 4.0 * p2[k] - p3[k]) * t2
                        + (-p0[k] + 3.0 * p1[k] - 3.0 * p2[k] + p3[k]) * t3);
            }
            out.push(v);
        }
    }
    if let Some(&last) = pts.last() {
        out.push(last);
    }
    out
}

/// Build a closed variable-width pen ribbon polygon around a densified stroke.
fn build_tapered_ribbon(pts: &[[f64; 3]], base_radius: f64) -> Vec<[f64; 2]> {
    let n = pts.len();
    if n < 2 {
        return Vec::new();
    }
    let mut left = Vec::with_capacity(n);
    let mut right = Vec::with_capacity(n);
    for i in 0..n {
        let prev = pts[i.saturating_sub(1)];
        let next = pts[(i + 1).min(n - 1)];
        let dx = next[0] - prev[0];
        let dy = next[1] - prev[1];
        let len = dx.hypot(dy).max(1e-6);
        let nx = -dy / len;
        let ny = dx / len;
        let t = i as f64 / (n - 1) as f64;
        let taper = (t / 0.08).min(1.0).min(((1.0 - t) / 0.10).min(1.0)).max(0.28);
        let r = (base_radius * pts[i][2].clamp(0.25, 2.0) * taper).max(0.2);
        left.push([pts[i][0] + nx * r, pts[i][1] + ny * r]);
        right.push([pts[i][0] - nx * r, pts[i][1] - ny * r]);
    }
    right.reverse();
    left.extend(right);
    left
}

/// Trace and simplify ALL closed outer AND inner hole contours around binary foreground ink via
/// directed half-edge grid boundary stitching (outer loops CW, holes CCW -> clean with PDF `f*`).
fn trace_smooth_contours(bin: &[bool], w: usize, h: usize) -> Vec<Vec<[f64; 2]>> {
    if w < 2 || h < 2 {
        return Vec::new();
    }
    let fg = |x: isize, y: isize| -> bool { x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h && bin[y as usize * w + x as usize] };
    let mut adj: HashMap<(u32, u32), Vec<(u32, u32)>> = HashMap::new();
    for y in 0..h {
        for x in 0..w {
            if !bin[y * w + x] {
                continue;
            }
            let (ux, uy) = (x as u32, y as u32);
            if !fg(x as isize, y as isize - 1) {
                adj.entry((ux, uy)).or_default().push((ux + 1, uy));
            }
            if !fg(x as isize + 1, y as isize) {
                adj.entry((ux + 1, uy)).or_default().push((ux + 1, uy + 1));
            }
            if !fg(x as isize, y as isize + 1) {
                adj.entry((ux + 1, uy + 1)).or_default().push((ux, uy + 1));
            }
            if !fg(x as isize - 1, y as isize) {
                adj.entry((ux, uy + 1)).or_default().push((ux, uy));
            }
        }
    }
    let mut out = Vec::new();
    let starts: Vec<(u32, u32)> = adj.keys().copied().collect();
    for start in starts {
        while let Some(next) = adj.get_mut(&start).and_then(Vec::pop) {
            let mut loop_pts = vec![start, next];
            let mut prev = start;
            let mut cur = next;
            for _ in 0..16_384 {
                if cur == start {
                    break;
                }
                let Some(cands) = adj.get_mut(&cur) else { break };
                if cands.is_empty() {
                    break;
                }
                // On saddle corners with 2 outgoing edges, prefer rightmost turn (keeps fg on right).
                let pick_idx = if cands.len() == 1 {
                    0
                } else {
                    let dx = cur.0 as i64 - prev.0 as i64;
                    let dy = cur.1 as i64 - prev.1 as i64;
                    // Right turn of (dx, dy) in screen coords (y down) is (-dy, dx).
                    let want = (-dy, dx);
                    cands.iter().position(|&(nx, ny)| (nx as i64 - cur.0 as i64, ny as i64 - cur.1 as i64) == want).unwrap_or(0)
                };
                let nxt = cands.remove(pick_idx);
                prev = cur;
                cur = nxt;
                loop_pts.push(cur);
            }
            if loop_pts.len() >= 5 && loop_pts.last() == Some(&start) {
                loop_pts.pop();
                // Midpoint-smooth pixel corners once to remove staircase jaggedness cleanly.
                let m = loop_pts.len();
                let smoothed: Vec<[f64; 2]> = (0..m)
                    .map(|i| {
                        let a = loop_pts[i];
                        let b = loop_pts[(i + 1) % m];
                        [(f64::from(a.0) + f64::from(b.0)) * 0.5, (f64::from(a.1) + f64::from(b.1)) * 0.5]
                    })
                    .collect();
                let simp = rdp_simplify_f64(&smoothed, 0.55);
                if simp.len() >= 3 {
                    out.push(simp);
                }
            }
        }
    }
    out
}

fn rdp_simplify_f64(pts: &[[f64; 2]], eps: f64) -> Vec<[f64; 2]> {
    if pts.len() <= 3 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack = vec![(0usize, pts.len() - 1)];
    while let Some((a, b)) = stack.pop() {
        if b <= a + 1 {
            continue;
        }
        let mut best_i = a;
        let mut best_d2 = 0.0f64;
        for (i, &p) in pts.iter().enumerate().take(b).skip(a + 1) {
            let d2 = dist_sq_point_seg(p, pts[a], pts[b]);
            if d2 > best_d2 {
                best_d2 = d2;
                best_i = i;
            }
        }
        if best_d2 > eps * eps {
            keep[best_i] = true;
            stack.push((a, best_i));
            stack.push((best_i, b));
        }
    }
    pts.iter().zip(keep).filter_map(|(&p, k)| k.then_some(p)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lasso_polygon_hit_testing_and_ribbon_generation_work() {
        let sel = InkSelection::Lasso(vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]]);
        assert!(sel.contains_user([50.0, 50.0]));
        assert!(!sel.contains_user([120.0, 50.0]));

        let dense = densify_catmull_rom(&[[0.0, 0.0, 1.0], [20.0, 10.0, 1.2], [40.0, 0.0, 0.8]], 1.0);
        assert!(dense.len() > 20);
        let ribbon = build_tapered_ribbon(&dense, 1.5);
        assert_eq!(ribbon.len(), dense.len() * 2);
    }
}
