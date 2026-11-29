//! Text detection. The PP-OCR detection model (a DB, "differentiable binarization", network)
//! turns a page image into a map of how likely each pixel is to be text. Thresholding the map
//! gives one blob per line of text; each blob's minimum-area rectangle, scored by the map and
//! grown back out to the line's full height, is a line box.

use rten_imageproc::{BoundingRect, PointF, RetrievalMode, RotatedRect, Vec2, find_contours};
use rten_tensor::NdTensor;
use rten_tensor::prelude::*;

use crate::image::Rgb;

/// The model reads pixels normalised with these (ImageNet) statistics, in blue, green, red order
/// (it was trained on BGR images).
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

/// Post-processing settings, as the model ships them (`inference.yml` ▸ `PostProcess`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DbParams {
    /// A pixel is text when its probability is above this.
    pub thresh: f32,
    /// A blob is a line when its mean probability is above this.
    pub box_thresh: f32,
    /// How far a blob is grown back out: area × ratio ÷ perimeter.
    pub unclip_ratio: f32,
    /// Most blobs looked at.
    pub max_candidates: usize,
}

impl Default for DbParams {
    fn default() -> Self {
        DbParams { thresh: 0.2, box_thresh: 0.45, unclip_ratio: 1.4, max_candidates: 3000 }
    }
}

/// The longest side the page is read at. A 300 dpi A4 or Letter page (about 2500 × 3500 pixels)
/// is read at about 1800 × 2560: body text stays well above the size the model finds reliably,
/// and detection takes well under a second.
pub(crate) const MAX_SIDE: usize = 2560;
/// The shortest side the page is read at; small images are enlarged to this.
const MIN_SIDE: usize = 64;
/// The model downsamples by 32: its input sides are multiples of this.
const STRIDE: usize = 32;

pub(crate) struct Detector {
    model: rten::Model,
    params: DbParams,
}

impl Detector {
    pub fn new(model: rten::Model) -> Detector {
        Detector { model, params: DbParams::default() }
    }

    /// The text lines in `img`, as boxes in its pixels with their up axis pointing up the image.
    /// `scale` enlarges the image the model sees (small print reads better at 2), within the
    /// model's size limits.
    pub fn detect(&self, img: &Rgb, scale: f32) -> Result<Vec<RotatedRect>, String> {
        self.detect_region_with_params(img, [0, 0, img.width(), img.height()], scale, &self.params)
    }

    /// Like [`Self::detect`], with custom DBNet thresholding / unclipping parameters (e.g.
    /// handwriting-tuned detection).
    pub fn detect_with_params(&self, img: &Rgb, scale: f32, params: &DbParams) -> Result<Vec<RotatedRect>, String> {
        self.detect_region_with_params(img, [0, 0, img.width(), img.height()], scale, params)
    }

    /// Detect text lines inside a sub-rectangle `(rx0, ry0, rw, rh)` of `img`, returning boxes in
    /// full-image pixel coordinates with gentle horizontal end padding so edge letters are not clipped.
    pub fn detect_region(&self, img: &Rgb, rx0: usize, ry0: usize, rw: usize, rh: usize, scale: f32) -> Result<Vec<RotatedRect>, String> {
        self.detect_region_with_params(img, [rx0, ry0, rw, rh], scale, &self.params)
    }

    fn detect_region_with_params(
        &self,
        img: &Rgb,
        [rx0, ry0, rw, rh]: [usize; 4],
        scale: f32,
        params: &DbParams,
    ) -> Result<Vec<RotatedRect>, String> {
        let rw = rw.min(img.width().saturating_sub(rx0));
        let rh = rh.min(img.height().saturating_sub(ry0));
        if rw == 0 || rh == 0 {
            return Ok(Vec::new());
        }
        let k = if scale.is_finite() { scale.clamp(0.25, 4.0) } else { 1.0 };
        let (w, h) = input_size((rw as f32 * k) as usize, (rh as f32 * k) as usize);
        let plane = w.saturating_mul(h);
        let mut data = vec![0f32; 3usize.saturating_mul(plane)];
        let (sx, sy) = (rw as f32 / w as f32, rh as f32 / h as f32);
        let (ox, oy) = (rx0 as f32, ry0 as f32);
        let fill_rows = |dst_b: &mut [f32], dst_g: &mut [f32], dst_r: &mut [f32], y_start: usize, y_end: usize| {
            for y in y_start..y_end {
                let sample_y = oy + (y as f32 + 0.5) * sy;
                let row_off = (y - y_start) * w;
                for x in 0..w {
                    let [r, g, b] = img.sample(ox + (x as f32 + 0.5) * sx, sample_y);
                    let idx = row_off + x;
                    if let (Some(db), Some(dg), Some(dr)) = (dst_b.get_mut(idx), dst_g.get_mut(idx), dst_r.get_mut(idx)) {
                        *db = (b / 255.0 - MEAN[0]) / STD[0];
                        *dg = (g / 255.0 - MEAN[1]) / STD[1];
                        *dr = (r / 255.0 - MEAN[2]) / STD[2];
                    }
                }
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        let threads = if plane >= 300_000 { std::thread::available_parallelism().map(usize::from).unwrap_or(1).clamp(1, 6) } else { 1 };
        #[cfg(target_arch = "wasm32")]
        let threads = 1usize;
        if threads == 1 || data.len() < 3 * plane {
            let (p0, rest) = data.split_at_mut(plane);
            let (p1, p2) = rest.split_at_mut(plane);
            fill_rows(p0, p1, p2, 0, h);
        } else {
            let rows_per = h.div_ceil(threads);
            let (p0, rest) = data.split_at_mut(plane);
            let (p1, p2) = rest.split_at_mut(plane);
            std::thread::scope(|s| {
                for (stripe, ((sb, sg), sr)) in
                    p0.chunks_mut(rows_per * w).zip(p1.chunks_mut(rows_per * w)).zip(p2.chunks_mut(rows_per * w)).enumerate()
                {
                    let y0 = stripe * rows_per;
                    let y1 = (y0 + rows_per).min(h);
                    s.spawn(move || fill_rows(sb, sg, sr, y0, y1));
                }
            });
        }
        let input = NdTensor::try_from_data([1, 3, h, w], data).map_err(|e| format!("{e:?}"))?;
        let out = self.model.run_one(input.view().into(), None).map_err(|e| e.to_string())?;
        let map: NdTensor<f32, 4> = out.try_into().map_err(|_| "the detection model gave an unexpected output".to_string())?;
        let [_, _, mh, mw] = map.shape();
        let probs: Vec<f32> = map.iter().copied().collect();
        let boxes = boxes_from_map(&probs, mw, mh, params);
        let (kx, ky) = (rw as f32 / mw.max(1) as f32, rh as f32 / mh.max(1) as f32);
        let max_w = img.width() as f32;
        let max_h = img.height() as f32;
        Ok(boxes
            .into_iter()
            .filter_map(|r| {
                let corners = r.corners().map(|p| PointF::from_yx(oy + p.y * ky, ox + p.x * kx));
                min_area_rect(&corners)
            })
            .map(|r| {
                let r = r.orient_towards(Vec2::from_xy(0.0, -1.0));
                pad_line_ends(r, max_w, max_h)
            })
            .collect())
    }

    /// Re-detect small-print regions on large pages at native 1:1 resolution (without coarse
    /// downscaling), deduplicate overlapping coarse boxes, and heal colinear horizontal splits on
    /// wide small-print lines (e.g., footnotes). `coarse_scale` is the scale used for `coarse`
    /// (`<= 1.0` when downscaled).
    pub fn refine_small_print(&self, img: &Rgb, coarse: Vec<RotatedRect>, coarse_scale: f32) -> Result<Vec<RotatedRect>, String> {
        let (iw, ih) = (img.width(), img.height());
        let max_side = iw.max(ih) as f32;
        // `detect(img, coarse_scale)` scales by `coarse_scale`, then clamps the longest side to `MAX_SIDE`.
        let eff_scale = coarse_scale.clamp(0.1, 1.0).min(MAX_SIDE as f32 / max_side).max(0.1);
        let downscale = 1.0 / eff_scale;
        if coarse.is_empty() || downscale <= 1.02 {
            // Even when the whole page fits inside MAX_SIDE, retry at 2× only when median text is tiny.
            let mut heights: Vec<f32> = coarse.iter().map(|b| b.width().min(b.height())).filter(|h| h.is_finite()).collect();
            heights.sort_by(f32::total_cmp);
            let median = heights.get(heights.len() / 2).copied().unwrap_or(0.0);
            if median > 0.0 && median < 16.0 && max_side * 1.5 <= MAX_SIDE as f32 {
                return self.detect(img, 2.0);
            }
            return Ok(merge_colinear_fragments(coarse));
        }

        // Lines whose height in the downscaled detector map fell below 15.5 px (typically <= 8 pt
        // footnotes or dense fine print at 300 dpi) risk mid-line splits or dropped words.
        let small_thresh = 15.5 * downscale;
        let mut bands: Vec<(usize, usize)> = Vec::new();
        for b in &coarse {
            let line_h = b.width().min(b.height());
            if line_h < small_thresh {
                let bb = b.bounding_rect();
                let y0 = (bb.top().floor().max(0.0) as usize).saturating_sub(24);
                let y1 = ((bb.bottom().ceil().max(0.0) as usize) + 24).min(ih);
                if y1 > y0 {
                    bands.push((y0, y1));
                }
            }
        }
        if bands.is_empty() {
            return Ok(merge_colinear_fragments(coarse));
        }
        bands.sort_by_key(|b| b.0);
        let mut merged_bands: Vec<(usize, usize)> = Vec::new();
        for (y0, y1) in bands {
            match merged_bands.last_mut() {
                Some(last) if y0 <= last.1 + 64 => last.1 = last.1.max(y1),
                _ => merged_bands.push((y0, y1)),
            }
        }

        let covered_h: usize = merged_bands.iter().map(|(a, b)| b.saturating_sub(*a)).sum();
        if covered_h * 100 > ih * 55 {
            // Whole page is dense small print: run clean 2×2 overlapping tiles at 1:1 resolution.
            let tiled = self.detect_grid_2x2(img)?;
            return Ok(merge_colinear_fragments(tiled));
        }

        // Localized small-print bands (such as dense footnotes at the bottom of an invoice):
        // re-detect ONLY those strips at native 1:1 resolution and drop any coarse box overlapping
        // the refined detections (preventing edge-of-band duplicates).
        let mut refined_all: Vec<RotatedRect> = Vec::new();
        for &(y0, y1) in &merged_bands {
            let bh = y1 - y0;
            if bh < 16 {
                continue;
            }
            refined_all.extend(self.detect_horizontal_band(img, y0, bh)?);
        }
        let refined_bbs: Vec<[f32; 4]> = refined_all
            .iter()
            .map(|r| {
                let bb = r.bounding_rect();
                [bb.left(), bb.top(), bb.right(), bb.bottom()]
            })
            .collect();
        let in_any_band = |cy: f32| merged_bands.iter().any(|&(y0, y1)| cy >= y0 as f32 && cy <= y1 as f32);
        let overlaps_refined = |b: &RotatedRect| {
            let bb = b.bounding_rect();
            let a = [bb.left(), bb.top(), bb.right(), bb.bottom()];
            let area_a = ((a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0)).max(1.0);
            refined_bbs.iter().any(|r| {
                let iw = (a[2].min(r[2]) - a[0].max(r[0])).max(0.0);
                let ih = (a[3].min(r[3]) - a[1].max(r[1])).max(0.0);
                let inter = iw * ih;
                let area_r = ((r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0)).max(1.0);
                inter >= 0.30 * area_a.min(area_r)
            })
        };
        let mut out: Vec<RotatedRect> = coarse.into_iter().filter(|b| !in_any_band(b.center().y) && !overlaps_refined(b)).collect();
        out.extend(refined_all);
        Ok(merge_colinear_fragments(out))
    }

    /// Detect a horizontal band `(0..iw, y0..y0+bh)` at native 1:1 resolution (only splitting
    /// horizontally if wider than `MAX_SIDE`, so a 300 dpi A4 footnote band runs in ONE single
    /// native-resolution pass with zero downscaling and zero seam cuts).
    fn detect_horizontal_band(&self, img: &Rgb, y0: usize, bh: usize) -> Result<Vec<RotatedRect>, String> {
        let iw = img.width();
        if iw <= MAX_SIDE && bh <= MAX_SIDE {
            return self.detect_region(img, 0, y0, iw, bh, 1.0);
        }
        let mid = iw / 2;
        let overlap = (iw / 8).clamp(80, 320);
        let left_w = (mid + overlap).min(iw);
        let right_x0 = mid.saturating_sub(overlap);
        let right_w = iw.saturating_sub(right_x0);
        let mut found = Vec::new();
        for b in self.detect_region(img, 0, y0, left_w, bh, 1.0)? {
            if b.center().x <= mid as f32 {
                found.push(b);
            }
        }
        for b in self.detect_region(img, right_x0, y0, right_w, bh, 1.0)? {
            if b.center().x > mid as f32 {
                found.push(b);
            }
        }
        Ok(found)
    }

    /// 2×2 overlapping tiles covering the whole page at 1:1 resolution, deduplicated by box center.
    fn detect_grid_2x2(&self, img: &Rgb) -> Result<Vec<RotatedRect>, String> {
        let (iw, ih) = (img.width(), img.height());
        let (mx, my) = (iw / 2, ih / 2);
        let ox = (iw / 10).clamp(64, 280);
        let oy = (ih / 10).clamp(64, 280);
        let tiles = [
            (0, 0, (mx + ox).min(iw), (my + oy).min(ih), 0.0, mx as f32, 0.0, my as f32),
            (mx.saturating_sub(ox), 0, iw - mx.saturating_sub(ox), (my + oy).min(ih), mx as f32, iw as f32 + 1.0, 0.0, my as f32),
            (0, my.saturating_sub(oy), (mx + ox).min(iw), ih - my.saturating_sub(oy), 0.0, mx as f32, my as f32, ih as f32 + 1.0),
            (
                mx.saturating_sub(ox),
                my.saturating_sub(oy),
                iw - mx.saturating_sub(ox),
                ih - my.saturating_sub(oy),
                mx as f32,
                iw as f32 + 1.0,
                my as f32,
                ih as f32 + 1.0,
            ),
        ];
        let mut out = Vec::new();
        for (x0, y0, w, h, cx0, cx1, cy0, cy1) in tiles {
            for b in self.detect_region(img, x0, y0, w, h, 1.0)? {
                let c = b.center();
                if c.x >= cx0 && c.x < cx1 && c.y >= cy0 && c.y < cy1 {
                    out.push(b);
                }
            }
        }
        Ok(out)
    }
}

/// Gently pad horizontal line ends (+0.22 × line height each side) so first/last characters are never clipped.
fn pad_line_ends(r: RotatedRect, max_w: f32, max_h: f32) -> RotatedRect {
    let (w, h) = (r.width(), r.height());
    if w <= h * 1.8 {
        return r;
    }
    let pad = (h * 0.22).clamp(2.0, 14.0);
    let expanded = r.expanded(2.0 * pad, 0.0);
    // Keep center/dimensions sensible near page edges by clamping corners back inside image bounds.
    let corners = expanded.corners().map(|p| PointF::from_yx(p.y.clamp(0.0, max_h), p.x.clamp(0.0, max_w)));
    min_area_rect(&corners).map_or(r, |clamped| clamped.orient_towards(Vec2::from_xy(0.0, -1.0)))
}

/// Merge adjacent horizontal line fragments on the exact same baseline (heals DBNet mid-line splits
/// and tile-seam cuts on long small-print lines without ever merging separate table columns).
pub(crate) fn merge_colinear_fragments(boxes: Vec<RotatedRect>) -> Vec<RotatedRect> {
    if boxes.len() < 2 {
        return boxes;
    }
    let mut items: Vec<(RotatedRect, [f32; 4], bool)> = boxes
        .into_iter()
        .map(|r| {
            let bb = r.bounding_rect();
            let horiz = r.width() > r.height() * 1.4 && r.up_axis().y.abs() > 0.92;
            (r, [bb.left(), bb.top(), bb.right(), bb.bottom()], horiz)
        })
        .collect();
    // Sort top-to-bottom, then left-to-right.
    items.sort_by(|a, b| a.1[1].total_cmp(&b.1[1]).then(a.1[0].total_cmp(&b.1[0])));

    let mut used = vec![false; items.len()];
    let mut out = Vec::with_capacity(items.len());
    for i in 0..items.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        let (mut cur_r, mut cur_bb, cur_h) = items[i];
        if !cur_h {
            out.push(cur_r);
            continue;
        }
        // Greedily merge any fragment directly to the right on the exact same line.
        let mut changed = true;
        while changed {
            changed = false;
            let ch = (cur_bb[3] - cur_bb[1]).max(1.0);
            for j in 0..items.len() {
                if used[j] || !items[j].2 {
                    continue;
                }
                let obb = items[j].1;
                let oh = (obb[3] - obb[1]).max(1.0);
                // Must match height closely and share >= 70% vertical overlap.
                if ch.max(oh) > ch.min(oh) * 1.35 {
                    continue;
                }
                let v_ov = cur_bb[3].min(obb[3]) - cur_bb[1].max(obb[1]);
                if v_ov < 0.70 * ch.min(oh) {
                    continue;
                }
                // Horizontal gap must be tiny (tile overlap or mid-sentence break, NOT a column gutter).
                let gap = (obb[0] - cur_bb[2]).max(cur_bb[0] - obb[2]);
                let max_gap = (ch.min(oh) * 1.25).clamp(6.0, 42.0);
                if gap <= max_gap {
                    let mut pts = Vec::with_capacity(8);
                    pts.extend(cur_r.corners());
                    pts.extend(items[j].0.corners());
                    if let Some(merged) = min_area_rect(&pts) {
                        cur_r = merged.orient_towards(Vec2::from_xy(0.0, -1.0));
                        let bb = cur_r.bounding_rect();
                        cur_bb = [bb.left(), bb.top(), bb.right(), bb.bottom()];
                        used[j] = true;
                        changed = true;
                    }
                }
            }
        }
        out.push(cur_r);
    }
    out
}

/// The model's input size for a `width` × `height` image: the longest side at most [`MAX_SIDE`],
/// the shortest at least [`MIN_SIDE`], both multiples of [`STRIDE`].
pub(crate) fn input_size(width: usize, height: usize) -> (usize, usize) {
    let (w, h) = (width.max(1) as f64, height.max(1) as f64);
    let mut s = 1.0f64;
    if w.max(h) > MAX_SIDE as f64 {
        s = MAX_SIDE as f64 / w.max(h);
    }
    if w.min(h) * s < MIN_SIDE as f64 {
        s = MIN_SIDE as f64 / w.min(h);
    }
    let side = |v: f64| (((v * s) / STRIDE as f64).round() as usize).clamp(1, 4 * MAX_SIDE / STRIDE) * STRIDE;
    (side(w), side(h))
}

/// The line boxes in a probability map `probs` (`width` × `height`, row by row), in map pixels.
pub(crate) fn boxes_from_map(probs: &[f32], width: usize, height: usize, p: &DbParams) -> Vec<RotatedRect> {
    if width == 0 || height == 0 || probs.len() < width.saturating_mul(height) {
        return Vec::new();
    }
    let mask: Vec<bool> = probs.iter().take(width * height).map(|&v| v > p.thresh).collect();
    let Ok(mask) = NdTensor::try_from_data([height, width], mask) else { return Vec::new() };
    let contours = find_contours(mask.view(), RetrievalMode::External);
    let mut out = Vec::new();
    for points in contours.iter().take(p.max_candidates) {
        let pts: Vec<PointF> = points.iter().map(|q| q.to_f32()).collect();
        let Some(rect) = min_area_rect(&pts) else { continue };
        if rect.width().min(rect.height()) < 3.0 {
            continue;
        }
        if mean_inside(probs, width, height, &rect) < p.box_thresh {
            continue;
        }
        // Grow the blob (which the model draws shrunk) back to the text's own size.
        let (rw, rh) = (rect.width(), rect.height());
        let d = rw * rh * p.unclip_ratio / (2.0 * (rw + rh)).max(1e-3);
        let grown = rect.expanded(2.0 * d, 2.0 * d);
        if grown.width().min(grown.height()) < 5.0 {
            continue;
        }
        out.push(grown);
    }
    out
}

/// The convex hull of `points`, anticlockwise (y down: clockwise on screen), without collinear
/// points (Andrew's monotone chain, in f64: rten-imageproc's hull sorts by f32 angle, which
/// collapses the outline of a long, thin line of text).
fn convex_hull(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut pts = points.to_vec();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    pts.dedup();
    if pts.len() < 3 {
        return pts;
    }
    let cross = |o: (f64, f64), a: (f64, f64), b: (f64, f64)| (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0);
    let mut hull: Vec<(f64, f64)> = Vec::with_capacity(2 * pts.len());
    for pass in 0..2 {
        let start = hull.len();
        let ordered: Box<dyn Iterator<Item = &(f64, f64)>> = if pass == 0 { Box::new(pts.iter()) } else { Box::new(pts.iter().rev()) };
        for &p in ordered {
            while hull.len() >= start + 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
                hull.pop();
            }
            hull.push(p);
        }
        // The last point of each chain starts the other.
        hull.pop();
    }
    hull
}

/// The rotated rectangle of least area holding `points`: one of its sides lies along an edge of
/// their convex hull.
pub(crate) fn min_area_rect(points: &[PointF]) -> Option<RotatedRect> {
    let pts: Vec<(f64, f64)> = points.iter().map(|p| (f64::from(p.x), f64::from(p.y))).filter(|p| p.0.is_finite() && p.1.is_finite()).collect();
    let hull = convex_hull(&pts);
    let first = *hull.first()?;
    struct Fit {
        area: f64,
        centre: (f64, f64),
        up: (f64, f64),
        width: f64,
        height: f64,
    }
    let mut best: Option<Fit> = None;
    let n = hull.len();
    for i in 0..n.max(1) {
        let (a, b) = (hull[i], hull[(i + 1) % n]);
        let len = (b.0 - a.0).hypot(b.1 - a.1);
        let u = if len > 0.0 { ((b.0 - a.0) / len, (b.1 - a.1) / len) } else { (1.0, 0.0) };
        let v = (-u.1, u.0);
        let (mut lo_u, mut hi_u, mut lo_v, mut hi_v) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
        for p in &hull {
            let d = (p.0 - first.0, p.1 - first.1);
            let (pu, pv) = (d.0 * u.0 + d.1 * u.1, d.0 * v.0 + d.1 * v.1);
            (lo_u, hi_u, lo_v, hi_v) = (lo_u.min(pu), hi_u.max(pu), lo_v.min(pv), hi_v.max(pv));
        }
        let (w, h) = (hi_u - lo_u, hi_v - lo_v);
        if best.as_ref().is_none_or(|b| w * h < b.area) {
            let (cu, cv) = ((lo_u + hi_u) / 2.0, (lo_v + hi_v) / 2.0);
            let c = (first.0 + u.0 * cu + v.0 * cv, first.1 + u.1 * cu + v.1 * cv);
            best = Some(Fit { area: w * h, centre: c, up: v, width: w, height: h });
        }
    }
    let Fit { centre: c, up: v, width: w, height: h, .. } = best?;
    Some(RotatedRect::new(PointF::from_yx(c.1 as f32, c.0 as f32), Vec2::from_xy(v.0 as f32, v.1 as f32), w as f32, h as f32))
}

/// The mean of `probs` over the pixels inside `rect`.
fn mean_inside(probs: &[f32], width: usize, height: usize, rect: &RotatedRect) -> f32 {
    let b = rect.bounding_rect();
    let x0 = (b.left().floor().max(0.0) as usize).min(width);
    let x1 = (b.right().ceil().max(0.0) as usize + 1).min(width);
    let y0 = (b.top().floor().max(0.0) as usize).min(height);
    let y1 = (b.bottom().ceil().max(0.0) as usize + 1).min(height);
    let (mut sum, mut n) = (0f64, 0usize);
    for y in y0..y1 {
        for x in x0..x1 {
            if rect.contains(PointF::from_yx(y as f32, x as f32)) {
                sum += f64::from(probs.get(y * width + x).copied().unwrap_or(0.0));
                n += 1;
            }
        }
    }
    if n == 0 { 0.0 } else { (sum / n as f64) as f32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_sides_are_multiples_of_the_stride_within_the_limits() {
        assert_eq!(input_size(2480, 3508), (1824, 2560));
        assert_eq!(input_size(640, 480), (640, 480));
        // Small images are enlarged so the short side reaches the minimum.
        let (w, h) = input_size(300, 20);
        assert!(h >= MIN_SIDE && w % STRIDE == 0 && h % STRIDE == 0, "{w}×{h}");
        // Degenerate input never yields a zero-sized tensor.
        assert!(input_size(0, 0).0 > 0);
        // A huge image stays bounded.
        let (w, h) = input_size(1_000_000, 1);
        assert!(w <= 4 * MAX_SIDE && h <= 4 * MAX_SIDE);
    }

    fn map_with(rects: &[(usize, usize, usize, usize)], w: usize, h: usize, v: f32) -> Vec<f32> {
        let mut m = vec![0f32; w * h];
        for &(x0, y0, x1, y1) in rects {
            for y in y0..y1 {
                for x in x0..x1 {
                    m[y * w + x] = v;
                }
            }
        }
        m
    }

    #[test]
    fn each_blob_becomes_a_box_grown_to_the_text() {
        let (w, h) = (200, 100);
        let probs = map_with(&[(20, 20, 120, 30), (20, 60, 80, 70)], w, h, 0.9);
        let mut boxes = boxes_from_map(&probs, w, h, &DbParams::default());
        boxes.sort_by(|a, b| a.center().y.total_cmp(&b.center().y));
        assert_eq!(boxes.len(), 2);
        let b = boxes[0].orient_towards(Vec2::from_xy(0.0, -1.0));
        assert!((b.center().x - 69.5).abs() < 1.5 && (b.center().y - 24.5).abs() < 1.5, "{b:?}");
        // Grown on every side: wider and taller than the 100 × 10 blob.
        assert!(b.width() > 100.0 && b.height() > 10.0, "{b:?}");
    }

    #[test]
    fn faint_and_tiny_blobs_are_dropped() {
        let (w, h) = (100, 100);
        // Above the pixel threshold but below the box threshold on average.
        let faint = map_with(&[(10, 10, 90, 20)], w, h, 0.3);
        assert!(boxes_from_map(&faint, w, h, &DbParams::default()).is_empty());
        let tiny = map_with(&[(10, 10, 12, 12)], w, h, 0.9);
        assert!(boxes_from_map(&tiny, w, h, &DbParams::default()).is_empty());
    }

    #[test]
    fn long_thin_lines_and_tilted_boxes_fit_exactly() {
        // A 1500 × 15 line of text: an f32 angle sort collapses this to a sliver.
        let mut pts = Vec::new();
        for x in 0..1500 {
            pts.push(PointF::from_yx(100.0, x as f32 + 50.0));
            pts.push(PointF::from_yx(114.0, x as f32 + 50.0));
        }
        let r = min_area_rect(&pts).unwrap();
        let (w, h) = (r.width().max(r.height()), r.width().min(r.height()));
        assert!((w - 1499.0).abs() < 1e-2 && (h - 14.0).abs() < 1e-2, "{r:?}");
        // A square turned 30°.
        let (c, s) = (30f32.to_radians().cos(), 30f32.to_radians().sin());
        let sq =
            [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0), (5.0, 5.0)].map(|(x, y): (f32, f32)| PointF::from_yx(x * s + y * c, x * c - y * s));
        let r = min_area_rect(&sq).unwrap();
        assert!((r.width() - 10.0).abs() < 1e-3 && (r.height() - 10.0).abs() < 1e-3, "{r:?}");
        assert!(min_area_rect(&[]).is_none());
        assert!(min_area_rect(&[PointF::from_yx(1.0, 1.0)]).is_some());
    }

    #[test]
    fn short_or_empty_maps_give_nothing() {
        assert!(boxes_from_map(&[], 10, 10, &DbParams::default()).is_empty());
        assert!(boxes_from_map(&[1.0; 5], 10, 10, &DbParams::default()).is_empty());
        assert!(boxes_from_map(&[1.0; 5], 0, 10, &DbParams::default()).is_empty());
    }
}
