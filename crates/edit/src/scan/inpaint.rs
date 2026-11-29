//! Ruled-line and grid-preserving paper inpainting for scan & handwriting editing.
//!
//! Standard onion-peel paper fills erase notebook ruled lines, form underlines, and table borders
//! whenever handwriting crosses them, leaving visible broken gaps. This module:
//! 1. Detects thin structural horizontal and vertical rules spanning outside an edit box on both
//!    sides (handling slight scan tilt and uneven scanner lighting gradients).
//! 2. Prevents ink connected-component extraction from flooding sideways along a detected rule.
//! 3. Reconstructs the anti-aliased rule cross-section delta cleanly over freshly inpainted paper
//!    grain after ink erasure.

use super::look::InkMask;
use super::raster::Raster;

/// Margin (pixels) outside the edit box sampled on each side to anchor structural rules.
const SAMPLE_SPAN: usize = 96;
/// Gap (pixels) immediately outside the box skipped so ink fringes don't pollute rule anchors.
const SAMPLE_GAP: usize = 3;
/// Maximum thickness (pixels) of a thin structural rule (avoids confusing dark bands/photos).
const MAX_RULE_THICKNESS: usize = 7;

/// Per-channel planar lighting model (`c0 + cx * dx + cy * dy`) fitted to clean paper pixels
/// surrounding an edit region so shadowed gradients (e.g. uneven scanner / desk lighting) match
/// seamlessly with zero rectangular patches.
#[derive(Clone, Debug)]
pub(crate) struct PaperPlane {
    pub origin_x: f64,
    pub origin_y: f64,
    /// Per channel `[c0, cx, cy]`.
    pub coeffs: Vec<[f64; 3]>,
}

impl PaperPlane {
    /// Fit a robust least-squares plane per channel from `(x, y, px_bytes)` paper samples,
    /// falling back to flat `fallback` if fewer than 6 non-collinear samples exist.
    pub(crate) fn fit(r: &Raster, samples: &[(usize, usize)], fallback: &[u8]) -> Self {
        let n = r.n;
        if samples.len() < 6 {
            return Self { origin_x: 0.0, origin_y: 0.0, coeffs: fallback.iter().map(|&v| [f64::from(v), 0.0, 0.0]).collect() };
        }
        let inv_m = 1.0 / samples.len() as f64;
        let ox = samples.iter().map(|&(x, _)| x as f64).sum::<f64>() * inv_m;
        let oy = samples.iter().map(|&(_, y)| y as f64).sum::<f64>() * inv_m;

        // Solve normal equations for centred `(dx, dy)` using 3x3 symmetric system.
        let (mut s_xx, mut s_xy, mut s_yy) = (0.0f64, 0.0f64, 0.0f64);
        for &(x, y) in samples {
            let dx = x as f64 - ox;
            let dy = y as f64 - oy;
            s_xx += dx * dx;
            s_xy += dx * dy;
            s_yy += dy * dy;
        }
        let det = s_xx * s_yy - s_xy * s_xy;
        let mut coeffs = Vec::with_capacity(n);
        for c in 0..n {
            let (mut sz, mut sxz, mut syz) = (0.0f64, 0.0f64, 0.0f64);
            for &(x, y) in samples {
                let z = f64::from(r.data.get((y * r.w + x) * n + c).copied().unwrap_or(245));
                let dx = x as f64 - ox;
                let dy = y as f64 - oy;
                sz += z;
                sxz += dx * z;
                syz += dy * z;
            }
            let c0 = sz * inv_m;
            if det.abs() > 1e-3 {
                // Clamp slope so noisy outliers never run away across wide regions.
                let cx = ((s_yy * sxz - s_xy * syz) / det).clamp(-0.35, 0.35);
                let cy = ((s_xx * syz - s_xy * sxz) / det).clamp(-0.35, 0.35);
                coeffs.push([c0, cx, cy]);
            } else {
                coeffs.push([c0, 0.0, 0.0]);
            }
        }
        Self { origin_x: ox, origin_y: oy, coeffs }
    }

    /// Expected paper channel `c` value at pixel `(x, y)`.
    #[inline]
    pub(crate) fn channel_at(&self, x: usize, y: usize, c: usize) -> f32 {
        let Some(&[c0, cx, cy]) = self.coeffs.get(c) else { return 245.0 };
        (c0 + cx * (x as f64 - self.origin_x) + cy * (y as f64 - self.origin_y)).clamp(0.0, 255.0) as f32
    }

    /// Expected paper luminance at pixel `(x, y)` (ITU-R BT.601 for RGB, channel 0 for Gray).
    #[inline]
    pub(crate) fn lum_at(&self, x: usize, y: usize) -> f32 {
        if self.coeffs.len() >= 3 {
            0.299 * self.channel_at(x, y, 0) + 0.587 * self.channel_at(x, y, 1) + 0.114 * self.channel_at(x, y, 2)
        } else {
            self.channel_at(x, y, 0)
        }
    }
}

/// One horizontal or vertical structural line anchored on both sides of an edit box.
#[derive(Clone, Debug)]
pub(crate) struct DetectedRule {
    pub horizontal: bool,
    /// Coordinate along the line axis where `start` and `end` profiles were sampled.
    pub axis_start: f64,
    pub axis_end: f64,
    /// Perpendicular centre coordinate at `axis_start` and `axis_end` (allows slight tilt).
    pub pos_start: f64,
    pub pos_end: f64,
    /// Integer perpendicular coordinate corresponding to index `radius` of `delta_start` / `delta_end`.
    pub anchor_start: f64,
    pub anchor_end: f64,
    /// Half-width of the cross-section in pixels (profile length = `2 * radius + 1`).
    pub radius: usize,
    /// Per-offset, per-channel delta (`rule_sample - local_paper`) at `axis_start`.
    pub delta_start: Vec<Vec<f32>>,
    /// Per-offset, per-channel delta (`rule_sample - local_paper`) at `axis_end`.
    pub delta_end: Vec<Vec<f32>>,
    /// Expected raw RGB/grey colour of the pure rule at start and end (for spillover guarding).
    pub color_start: Vec<f32>,
    pub color_end: Vec<f32>,
    /// Local surrounding paper colour at start and end (for anti-aliased rule-fringe projection).
    pub paper_start: Vec<f32>,
    pub paper_end: Vec<f32>,
}

impl DetectedRule {
    /// Interpolate the perpendicular centre at `axis_coord`.
    fn centre_at(&self, axis_coord: f64) -> (f64, f64) {
        let span = (self.axis_end - self.axis_start).max(1.0);
        let t = ((axis_coord - self.axis_start) / span).clamp(0.0, 1.0);
        (self.pos_start + (self.pos_end - self.pos_start) * t, t)
    }

    /// True when pixel `(x, y)` lies on this rule (core OR anti-aliased fringe) and its colour
    /// lies close to the `[local_paper, pure_rule]` blending segment (meaning it is pure rule or
    /// rule-over-paper AA, NOT darker/different-hue pen ink crossing the rule!).
    pub(crate) fn is_pure_rule_pixel(&self, r: &Raster, x: usize, y: usize, tol: f32) -> bool {
        let (axis, perp) = if self.horizontal { (x as f64, y as f64) } else { (y as f64, x as f64) };
        let (centre, t) = self.centre_at(axis);
        if (perp - centre).abs() > self.radius as f64 + 1.25 {
            return false;
        }
        let n = r.n;
        let p = (y * r.w + x) * n;
        let Some(px) = r.data.get(p..p + n) else { return false };
        let tf = t as f32;

        // Project `px - paper` onto `dir = rule - paper`.
        let mut dot = 0.0f32;
        let mut dir_sq = 0.0f32;
        let mut paper = [0.0f32; 4];
        let mut dir = [0.0f32; 4];
        let nc = n.min(4);
        for c in 0..nc {
            let pc = self.paper_start.get(c).copied().unwrap_or(245.0) * (1.0 - tf) + self.paper_end.get(c).copied().unwrap_or(245.0) * tf;
            let rc = self.color_start.get(c).copied().unwrap_or(0.0) * (1.0 - tf) + self.color_end.get(c).copied().unwrap_or(0.0) * tf;
            paper[c] = pc;
            dir[c] = rc - pc;
            dot += (f32::from(px[c]) - pc) * dir[c];
            dir_sq += dir[c] * dir[c];
        }
        if dir_sq < 16.0 {
            return false;
        }
        // `u` is how far along paper (0.0) -> pure rule (1.0) this pixel sits.
        let u = (dot / dir_sq).clamp(0.0, 1.15);
        let mut max_res = 0.0f32;
        for c in 0..nc {
            let expected = paper[c] + u * dir[c];
            max_res = max_res.max((f32::from(px[c]) - expected).abs());
        }
        // Also reject pixels that overshoot way past the rule darkness (e.g. black ink on a light grey rule).
        let raw_u = dot / dir_sq;
        max_res <= tol && raw_u <= 1.22
    }
}

/// Per-channel median of a slice of pixels sampled along a 1D strip.
fn strip_median(r: &Raster, coords: impl Iterator<Item = (usize, usize)>) -> Option<Vec<f32>> {
    let n = r.n;
    let mut chans: Vec<Vec<u8>> = (0..n).map(|_| Vec::new()).collect();
    for (x, y) in coords {
        if x >= r.w || y >= r.h {
            continue;
        }
        let p = (y * r.w + x) * n;
        if let Some(px) = r.data.get(p..p + n) {
            for (c, &v) in px.iter().enumerate() {
                chans[c].push(v);
            }
        }
    }
    if chans.first().is_none_or(|v| v.len() < 4) {
        return None;
    }
    Some(
        chans
            .into_iter()
            .map(|mut v| {
                v.sort_unstable();
                f32::from(v[v.len() / 2])
            })
            .collect(),
    )
}

fn color_dist(a: &[f32], b: &[f32]) -> f32 {
    let mut sum = 0.0f32;
    for (x, y) in a.iter().zip(b) {
        let d = x - y;
        sum += d * d;
    }
    (sum / a.len().max(1) as f32).sqrt()
}

/// Estimate local paper colour at a strip around `centre` by taking the 75th percentile (bright
/// paper side) of rows `6..=16` pixels away from `centre`.
fn local_paper(r: &Raster, horizontal: bool, axis_range: (usize, usize), centre: usize) -> Option<Vec<f32>> {
    let n = r.n;
    let mut chans: Vec<Vec<u8>> = (0..n).map(|_| Vec::new()).collect();
    let max_perp = if horizontal { r.h } else { r.w };
    for sign in [-1isize, 1isize] {
        for off in (6isize..=16).step_by(2) {
            let p_coord = centre as isize + sign * off;
            if p_coord < 0 || p_coord as usize >= max_perp {
                continue;
            }
            let p_u = p_coord as usize;
            for a in (axis_range.0..=axis_range.1).step_by(2) {
                let (x, y) = if horizontal { (a, p_u) } else { (p_u, a) };
                if x >= r.w || y >= r.h {
                    continue;
                }
                let idx = (y * r.w + x) * n;
                if let Some(px) = r.data.get(idx..idx + n) {
                    for (c, &v) in px.iter().enumerate() {
                        chans[c].push(v);
                    }
                }
            }
        }
    }
    if chans.first().is_none_or(|v| v.len() < 8) {
        return None;
    }
    Some(
        chans
            .into_iter()
            .map(|mut v| {
                v.sort_unstable();
                // 70th percentile avoids picking up occasional nearby text strokes.
                f32::from(v[(v.len() * 7) / 10])
            })
            .collect(),
    )
}

/// Detect horizontal and vertical structural rules crossing `[x0..=x1, y0..=y1]`.
pub(crate) fn detect_rules(r: &Raster, x0: usize, y0: usize, x1: usize, y1: usize, noise: f32) -> Vec<DetectedRule> {
    if !r.continuous() || r.w < 16 || r.h < 16 {
        return Vec::new();
    }
    let mut rules = Vec::new();
    let min_dev = (2.2 * noise).max(6.0);

    // Horizontal rules (e.g. lined notebook paper, form underlines, horizontal table rules).
    let left_end = x0.saturating_sub(SAMPLE_GAP);
    let left_start = left_end.saturating_sub(SAMPLE_SPAN);
    let right_start = (x1 + SAMPLE_GAP).min(r.w.saturating_sub(1));
    let right_end = (right_start + SAMPLE_SPAN).min(r.w.saturating_sub(1));
    if left_end >= left_start + 8 && right_end >= right_start + 8 {
        rules.extend(scan_axis(r, true, (left_start, left_end), (right_start, right_end), (y0, y1), min_dev));
    }

    // Vertical rules (e.g. red margin lines, table column borders).
    let top_end = y0.saturating_sub(SAMPLE_GAP);
    let top_start = top_end.saturating_sub(SAMPLE_SPAN);
    let bot_start = (y1 + SAMPLE_GAP).min(r.h.saturating_sub(1));
    let bot_end = (bot_start + SAMPLE_SPAN).min(r.h.saturating_sub(1));
    if top_end >= top_start + 8 && bot_end >= bot_start + 8 {
        rules.extend(scan_axis(r, false, (top_start, top_end), (bot_start, bot_end), (x0, x1), min_dev));
    }

    rules
}

fn scan_axis(
    r: &Raster,
    horizontal: bool,
    start_span: (usize, usize),
    end_span: (usize, usize),
    perp_range: (usize, usize),
    min_dev: f32,
) -> Vec<DetectedRule> {
    let n = r.n;
    let max_perp = if horizontal { r.h } else { r.w };
    let p_lo = perp_range.0.saturating_sub(2);
    let p_hi = (perp_range.1 + 2).min(max_perp.saturating_sub(1));
    if p_hi <= p_lo {
        return Vec::new();
    }
    let len = p_hi - p_lo + 1;

    // Sample median strip colour at each perpendicular position on both sides.
    let mut start_meds: Vec<Option<Vec<f32>>> = Vec::with_capacity(len);
    let mut end_meds: Vec<Option<Vec<f32>>> = Vec::with_capacity(len);
    let mut start_paper: Vec<Option<Vec<f32>>> = Vec::with_capacity(len);
    let mut end_paper: Vec<Option<Vec<f32>>> = Vec::with_capacity(len);
    for p in p_lo..=p_hi {
        let sm = if horizontal {
            strip_median(r, (start_span.0..=start_span.1).map(|a| (a, p)))
        } else {
            strip_median(r, (start_span.0..=start_span.1).map(|a| (p, a)))
        };
        let em = if horizontal {
            strip_median(r, (end_span.0..=end_span.1).map(|a| (a, p)))
        } else {
            strip_median(r, (end_span.0..=end_span.1).map(|a| (p, a)))
        };
        start_paper.push(local_paper(r, horizontal, start_span, p));
        end_paper.push(local_paper(r, horizontal, end_span, p));
        start_meds.push(sm);
        end_meds.push(em);
    }

    // Find runs of non-paper rows on the start side.
    let is_dev = |meds: &[Option<Vec<f32>>], papers: &[Option<Vec<f32>>], i: usize| -> f32 {
        match (meds.get(i).and_then(|o| o.as_ref()), papers.get(i).and_then(|o| o.as_ref())) {
            (Some(m), Some(p)) => color_dist(m, p),
            _ => 0.0,
        }
    };

    let mut out = Vec::new();
    let mut i = 0usize;
    while i < len {
        if is_dev(&start_meds, &start_paper, i) <= min_dev {
            i += 1;
            continue;
        }
        let run_start = i;
        while i < len && is_dev(&start_meds, &start_paper, i) > min_dev {
            i += 1;
        }
        let run_end = i - 1;
        let thickness = run_end - run_start + 1;
        if thickness > MAX_RULE_THICKNESS {
            continue;
        }
        // Centre of start run (weighted by deviation from local paper).
        let (mut wsum, mut csum) = (0.0f64, 0.0f64);
        let mut peak_i = run_start;
        let mut peak_d = 0.0f32;
        for k in run_start..=run_end {
            let d = is_dev(&start_meds, &start_paper, k);
            wsum += f64::from(d);
            csum += f64::from(d) * (p_lo + k) as f64;
            if d > peak_d {
                peak_d = d;
                peak_i = k;
            }
        }
        if wsum <= 0.0 {
            continue;
        }
        let pos_start = csum / wsum;
        let Some(start_col) = start_meds[peak_i].as_ref() else { continue };
        let Some(sp) = start_paper[peak_i].as_ref() else { continue };

        // Find matching run on the end side within ±3 pixels (allowing slight scan skew).
        let mut best_end: Option<(usize, f32)> = None;
        for shift in -3isize..=3 {
            let cand = peak_i as isize + shift;
            if cand < 0 || cand as usize >= len {
                continue;
            }
            let ci = cand as usize;
            let ed = is_dev(&end_meds, &end_paper, ci);
            if ed <= min_dev {
                continue;
            }
            let (Some(ec), Some(ep)) = (end_meds[ci].as_ref(), end_paper[ci].as_ref()) else { continue };
            // Compare deltas from local paper (so lighting gradient between left & right still matches!).
            let ds: Vec<f32> = start_col.iter().zip(sp).map(|(a, b)| a - b).collect();
            let de: Vec<f32> = ec.iter().zip(ep).map(|(a, b)| a - b).collect();
            let delta_diff = color_dist(&ds, &de);
            if delta_diff < 36.0 && best_end.is_none_or(|(_, b)| delta_diff < b) {
                best_end = Some((ci, delta_diff));
            }
        }
        let Some((end_peak, _)) = best_end else { continue };
        // Refine end centre over contiguous deviating pixels around `end_peak`.
        let mut e0 = end_peak;
        while e0 > 0 && is_dev(&end_meds, &end_paper, e0 - 1) > min_dev && end_peak - (e0 - 1) <= MAX_RULE_THICKNESS {
            e0 -= 1;
        }
        let mut e1 = end_peak;
        while e1 + 1 < len && is_dev(&end_meds, &end_paper, e1 + 1) > min_dev && (e1 + 1) - e0 < MAX_RULE_THICKNESS {
            e1 += 1;
        }
        if e1 - e0 + 1 > MAX_RULE_THICKNESS {
            continue;
        }
        let (mut ew, mut ec_sum) = (0.0f64, 0.0f64);
        for k in e0..=e1 {
            let d = is_dev(&end_meds, &end_paper, k);
            ew += f64::from(d);
            ec_sum += f64::from(d) * (p_lo + k) as f64;
        }
        if ew <= 0.0 {
            continue;
        }
        let pos_end = ec_sum / ew;
        let radius = ((thickness.max(e1 - e0 + 1)) / 2 + 1).min(4);

        // Extract exact anti-aliased cross-section delta profile at start and end.
        let mut delta_start = Vec::with_capacity(2 * radius + 1);
        let mut delta_end = Vec::with_capacity(2 * radius + 1);
        for off in -(radius as isize)..=(radius as isize) {
            let si = (peak_i as isize + off).clamp(0, len as isize - 1) as usize;
            let ei = (end_peak as isize + off).clamp(0, len as isize - 1) as usize;
            let ds = match (start_meds[si].as_ref(), start_paper[si].as_ref()) {
                (Some(m), Some(p)) => m.iter().zip(p).map(|(a, b)| a - b).collect(),
                _ => vec![0.0; n],
            };
            let de = match (end_meds[ei].as_ref(), end_paper[ei].as_ref()) {
                (Some(m), Some(p)) => m.iter().zip(p).map(|(a, b)| a - b).collect(),
                _ => vec![0.0; n],
            };
            delta_start.push(ds);
            delta_end.push(de);
        }
        let Some(end_col) = end_meds[end_peak].as_ref() else { continue };
        let Some(ep) = end_paper[end_peak].as_ref() else { continue };
        out.push(DetectedRule {
            horizontal,
            axis_start: (start_span.0 + start_span.1) as f64 * 0.5,
            axis_end: (end_span.0 + end_span.1) as f64 * 0.5,
            pos_start,
            pos_end,
            anchor_start: (p_lo + peak_i) as f64,
            anchor_end: (p_lo + end_peak) as f64,
            radius,
            delta_start,
            delta_end,
            color_start: start_col.clone(),
            color_end: end_col.clone(),
            paper_start: sp.clone(),
            paper_end: ep.clone(),
        });
    }
    out
}

fn sample_profile(prof: &[Vec<f32>], pos: f64, c: usize) -> f32 {
    if pos < 0.0 || pos > (prof.len().saturating_sub(1)) as f64 {
        return 0.0;
    }
    let i0 = pos.floor() as usize;
    let i1 = (i0 + 1).min(prof.len().saturating_sub(1));
    let f = (pos - pos.floor()) as f32;
    prof[i0][c] * (1.0 - f) + prof[i1][c] * f
}

/// Reconstruct every detected structural rule across pixels repainted inside `mask`, adding the
/// interpolated anti-aliased rule delta onto the freshly filled paper-grain pixels.
pub(crate) fn reconstruct_rules(r: &mut Raster, mask: &InkMask, rules: &[DetectedRule]) {
    if rules.is_empty() || !r.continuous() {
        return;
    }
    let n = r.n;
    let max = f32::from(r.max());
    let (x0, y0, bw, bh) = (mask.x0, mask.y0, mask.bw, mask.bh);
    let (x1, y1) = (x0 + bw.saturating_sub(1), y0 + bh.saturating_sub(1));
    let idx = |x: usize, y: usize| (y - y0) * bw + (x - x0);

    for rule in rules {
        let rad = rule.radius as isize;
        let rad_f = rule.radius as f64;
        if rule.horizontal {
            for x in x0..=x1 {
                let (centre, t) = rule.centre_at(x as f64);
                let y_lo = (centre.floor() as isize - rad - 1).max(y0 as isize);
                let y_hi = (centre.ceil() as isize + rad + 1).min(y1 as isize);
                for y in y_lo..=y_hi {
                    let yu = y as usize;
                    if !mask.mask.get(idx(x, yu)).copied().unwrap_or(false) {
                        continue;
                    }
                    let d_perp = y as f64 - centre;
                    let prof_s = (rule.pos_start + d_perp - rule.anchor_start) + rad_f;
                    let prof_e = (rule.pos_end + d_perp - rule.anchor_end) + rad_f;
                    let p = (yu * r.w + x) * n;
                    let Some(dst) = r.data.get_mut(p..p + n) else { continue };
                    for (c, d) in dst.iter_mut().enumerate() {
                        let ds = sample_profile(&rule.delta_start, prof_s, c);
                        let de = sample_profile(&rule.delta_end, prof_e, c);
                        let delta = ds * (1.0 - t as f32) + de * (t as f32);
                        *d = (f32::from(*d) + delta).round().clamp(0.0, max) as u8;
                    }
                }
            }
        } else {
            for y in y0..=y1 {
                let (centre, t) = rule.centre_at(y as f64);
                let x_lo = (centre.floor() as isize - rad - 1).max(x0 as isize);
                let x_hi = (centre.ceil() as isize + rad + 1).min(x1 as isize);
                for x in x_lo..=x_hi {
                    let xu = x as usize;
                    if !mask.mask.get(idx(xu, y)).copied().unwrap_or(false) {
                        continue;
                    }
                    let d_perp = x as f64 - centre;
                    let prof_s = (rule.pos_start + d_perp - rule.anchor_start) + rad_f;
                    let prof_e = (rule.pos_end + d_perp - rule.anchor_end) + rad_f;
                    let p = (y * r.w + xu) * n;
                    let Some(dst) = r.data.get_mut(p..p + n) else { continue };
                    for (c, d) in dst.iter_mut().enumerate() {
                        let ds = sample_profile(&rule.delta_start, prof_s, c);
                        let de = sample_profile(&rule.delta_end, prof_e, c);
                        let delta = ds * (1.0 - t as f32) + de * (t as f32);
                        *d = (f32::from(*d) + delta).round().clamp(0.0, max) as u8;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::raster::{Codec, Model};

    #[test]
    fn detects_and_reconstructs_horizontal_ruled_line_across_erased_handwriting() {
        let (w, h) = (260usize, 100usize);
        let mut data = vec![0u8; w * h * 3];
        // Cream paper with lighting gradient + teal ruled line at y = 60..=61
        for y in 0..h {
            for x in 0..w {
                let grad = (x as f32 / w as f32) * 20.0;
                let mut rgb = [248.0 - grad, 240.0 - grad, 200.0 - grad];
                if y == 60 || y == 61 {
                    rgb = [70.0 - grad * 0.5, 130.0 - grad * 0.5, 180.0 - grad * 0.5];
                }
                let p = (y * w + x) * 3;
                data[p] = rgb[0].round() as u8;
                data[p + 1] = rgb[1].round() as u8;
                data[p + 2] = rgb[2].round() as u8;
            }
        }
        let orig = data.clone();
        // Paint dark ink smudge crossing y=60..=61 at x=100..=150
        for y in 40..=75 {
            for x in 100..=150 {
                let p = (y * w + x) * 3;
                data[p] = 30;
                data[p + 1] = 45;
                data[p + 2] = 140;
            }
        }
        let mut r = Raster::for_tests(w, h, 3, 8, data, Model::Rgb, Codec::Lossless);
        let rules = detect_rules(&r, 95, 35, 155, 80, 1.5);
        assert_eq!(rules.len(), 1, "expected 1 horizontal rule: {rules:?}");
        assert!(rules[0].horizontal);
        assert!((rules[0].pos_start - 60.5).abs() <= 1.0);

        // Simulate paper fill over the smudge box, then reconstruct the ruled line
        let (x0, y0, bw, bh) = (95, 35, 61, 46);
        let mut mask = vec![false; bw * bh];
        for y in 40..=75 {
            for x in 100..=150 {
                let grad = (x as f32 / w as f32) * 20.0;
                let p = (y * w + x) * 3;
                r.data[p] = (248.0 - grad).round() as u8;
                r.data[p + 1] = (240.0 - grad).round() as u8;
                r.data[p + 2] = (200.0 - grad).round() as u8;
                mask[(y - y0) * bw + (x - x0)] = true;
            }
        }
        let im = InkMask { x0, y0, bw, bh, mask };
        reconstruct_rules(&mut r, &im, &rules);

        // Verify reconstructed ruled line at x=125, y=60 matches original ruled line within 3 levels!
        let p = (60 * w + 125) * 3;
        for c in 0..3 {
            let diff = (i16::from(r.data[p + c]) - i16::from(orig[p + c])).abs();
            assert!(diff <= 4, "channel {c} diff too large: got {} expected {}", r.data[p + c], orig[p + c]);
        }
    }
}
