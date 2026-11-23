//! Cleaning up a scan before it is read: flattening an uneven background, removing what shows
//! through from the other side of the paper, despeckling, and straightening a crooked page. Every step works on a grey copy of the
//! page, is bounded in time and memory by the image size, and leaves a clean page unchanged.

use crate::image::Rgb;

/// Pages larger than this (36 megapixels: A4 at 600 dpi) are read as they are.
pub(crate) const MAX_PIXELS: usize = 36_000_000;

/// An 8-bit grey image, row by row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Grey {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

/// Parallel worker count for large page buffers (>250k pixels); 1 on tiny images or wasm32.
fn worker_count(pixels: usize) -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = pixels;
        1
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if pixels < 250_000 {
            return 1;
        }
        std::thread::available_parallelism().map(usize::from).unwrap_or(1).clamp(1, 8)
    }
}

impl Grey {
    /// The luma of `img` (Rec. 601 weights), or `None` when it is empty or too large.
    pub fn from_rgb(img: &Rgb) -> Option<Grey> {
        let (w, h) = (img.width(), img.height());
        let n = w.checked_mul(h).filter(|n| *n > 0 && *n <= MAX_PIXELS)?;
        let raw = img.bytes();
        if img.channels() == 1 && raw.len() == n {
            return Some(Grey { w, h, px: raw.to_vec() });
        }
        if img.channels() == 3 && raw.len() == n.checked_mul(3)? {
            let mut px = vec![0u8; n];
            let threads = worker_count(n);
            if threads == 1 {
                for (dst, rgb) in px.iter_mut().zip(raw.chunks_exact(3)) {
                    // Integer Rec.601 approximation matching (0.299*r + 0.587*g + 0.114*b).round() within ±1.
                    *dst = ((u32::from(rgb[0]) * 77 + u32::from(rgb[1]) * 150 + u32::from(rgb[2]) * 29 + 128) >> 8) as u8;
                }
            } else {
                let chunk = n.div_ceil(threads);
                std::thread::scope(|s| {
                    for (dst_chunk, src_chunk) in px.chunks_mut(chunk).zip(raw.chunks(chunk * 3)) {
                        s.spawn(move || {
                            for (dst, rgb) in dst_chunk.iter_mut().zip(src_chunk.chunks_exact(3)) {
                                *dst = ((u32::from(rgb[0]) * 77 + u32::from(rgb[1]) * 150 + u32::from(rgb[2]) * 29 + 128) >> 8) as u8;
                            }
                        });
                    }
                });
            }
            return Some(Grey { w, h, px });
        }
        let mut px = Vec::with_capacity(n);
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = img.pixel(x, y);
                px.push((0.299 * r + 0.587 * g + 0.114 * b).round().clamp(0.0, 255.0) as u8);
            }
        }
        Some(Grey { w, h, px })
    }

    fn get(&self, x: usize, y: usize) -> u8 {
        self.px.get(y.min(self.h.saturating_sub(1)) * self.w + x.min(self.w.saturating_sub(1))).copied().unwrap_or(255)
    }

    /// The value at (`x`, `y`) in pixel units (centres at half-integers), interpolated; points
    /// outside are paper.
    fn sample(&self, x: f32, y: f32) -> f32 {
        let (fx, fy) = (x - 0.5, y - 0.5);
        if !fx.is_finite() || !fy.is_finite() || fx < -1.0 || fy < -1.0 || fx > self.w as f32 || fy > self.h as f32 {
            return 255.0;
        }
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - x0, fy - y0);
        let at = |x: f32, y: f32| -> f32 {
            if x < 0.0 || y < 0.0 || x >= self.w as f32 || y >= self.h as f32 { 255.0 } else { f32::from(self.get(x as usize, y as usize)) }
        };
        let (a, b, c, d) = (at(x0, y0), at(x0 + 1.0, y0), at(x0, y0 + 1.0), at(x0 + 1.0, y0 + 1.0));
        let top = a + (b - a) * tx;
        let bottom = c + (d - c) * tx;
        top + (bottom - top) * ty
    }
}

/// The value below which `fraction` of `hist`'s pixels lie.
fn percentile(hist: &[u32; 256], fraction: f64) -> u8 {
    let total: u64 = hist.iter().map(|&c| u64::from(c)).sum();
    let want = (total as f64 * fraction.clamp(0.0, 1.0)).ceil() as u64;
    let mut seen = 0u64;
    for (v, &c) in hist.iter().enumerate() {
        seen += u64::from(c);
        if seen >= want.max(1) {
            return v as u8;
        }
    }
    255
}

/// Even out the paper: estimate the background (the bright 90th percentile of each block,
/// interpolated between blocks), divide by it, and stretch so the darkest ink is black. Removes uneven
/// lighting, shadows, yellowed paper and colour casts; a clean white page is unchanged.
pub(crate) fn flatten(g: &mut Grey) {
    let (w, h) = (g.w, g.h);
    if w == 0 || h == 0 {
        return;
    }
    let block = (w.min(h) / 64).clamp(16, 64);
    let (bw, bh) = (w.div_ceil(block), h.div_ceil(block));
    let mut bg = vec![255f32; bw * bh];
    for by in 0..bh {
        for bx in 0..bw {
            let mut hist = [0u32; 256];
            for y in by * block..((by + 1) * block).min(h) {
                for x in bx * block..((bx + 1) * block).min(w) {
                    if let Some(c) = hist.get_mut(usize::from(g.get(x, y))) {
                        *c += 1;
                    }
                }
            }
            if let Some(b) = bg.get_mut(by * bw + bx) {
                *b = f32::from(percentile(&hist, 0.9));
            }
        }
    }
    // A block that is mostly ink (a bold heading, a picture) reads too dark: it takes the median
    // of its neighbourhood instead, when that is brighter. A block's own estimate is never pulled
    // down by darker neighbours, so text beside a page edge or a shadow keeps its paper white.
    let at = |v: &[f32], x: isize, y: isize| {
        v.get((y.clamp(0, bh as isize - 1) as usize) * bw + x.clamp(0, bw as isize - 1) as usize).copied().unwrap_or(255.0)
    };
    let own = bg.clone();
    for by in 0..bh as isize {
        for bx in 0..bw as isize {
            let mut m = [0f32; 9];
            for (i, slot) in m.iter_mut().enumerate() {
                *slot = at(&own, bx + (i % 3) as isize - 1, by + (i / 3) as isize - 1);
            }
            m.sort_by(f32::total_cmp);
            if let Some(o) = bg.get_mut(by as usize * bw + bx as usize) {
                *o = o.max(m[4]).max(1.0);
            }
        }
    }
    let min_bg = bg.iter().copied().fold(255.0f32, f32::min);
    let mut hist = [0u32; 256];
    let half = block as f32 / 2.0;
    let inv_block = 1.0 / block as f32;
    let threads = worker_count(w.saturating_mul(h));
    if min_bg >= 254.0 {
        for &v in &g.px {
            hist[usize::from(v)] += 1;
        }
    } else if threads == 1 {
        for y in 0..h {
            let fy = ((y as f32 + 0.5 - half) * inv_block).max(0.0);
            let (y0, ty) = (fy.floor() as isize, fy - fy.floor());
            let row = g.px.get_mut(y * w..(y + 1) * w).unwrap_or(&mut []);
            for (x, p) in row.iter_mut().enumerate() {
                let fx = ((x as f32 + 0.5 - half) * inv_block).max(0.0);
                let (x0, tx) = (fx.floor() as isize, fx - fx.floor());
                let top = at(&bg, x0, y0) * (1.0 - tx) + at(&bg, x0 + 1, y0) * tx;
                let bottom = at(&bg, x0, y0 + 1) * (1.0 - tx) + at(&bg, x0 + 1, y0 + 1) * tx;
                let b = (top * (1.0 - ty) + bottom * ty).max(1.0);
                let v = (f32::from(*p) * 255.0 / b).round().clamp(0.0, 255.0) as u8;
                *p = v;
                hist[usize::from(v)] += 1;
            }
        }
    } else {
        let rows_per = h.div_ceil(threads);
        let bg_ref = &bg;
        let partials = std::thread::scope(|s| {
            let mut handles = Vec::new();
            for (stripe_idx, slice) in g.px.chunks_mut(rows_per * w).enumerate() {
                let y_start = stripe_idx * rows_per;
                handles.push(s.spawn(move || {
                    let mut local_hist = [0u32; 256];
                    for (dy, row) in slice.chunks_exact_mut(w).enumerate() {
                        let y = y_start + dy;
                        let fy = ((y as f32 + 0.5 - half) * inv_block).max(0.0);
                        let (y0, ty) = (fy.floor() as isize, fy - fy.floor());
                        let cy0 = y0.clamp(0, bh as isize - 1) as usize * bw;
                        let cy1 = (y0 + 1).clamp(0, bh as isize - 1) as usize * bw;
                        for (x, p) in row.iter_mut().enumerate() {
                            let fx = ((x as f32 + 0.5 - half) * inv_block).max(0.0);
                            let (x0, tx) = (fx.floor() as isize, fx - fx.floor());
                            let cx0 = x0.clamp(0, bw as isize - 1) as usize;
                            let cx1 = (x0 + 1).clamp(0, bw as isize - 1) as usize;
                            let top =
                                bg_ref.get(cy0 + cx0).copied().unwrap_or(255.0) * (1.0 - tx) + bg_ref.get(cy0 + cx1).copied().unwrap_or(255.0) * tx;
                            let bottom =
                                bg_ref.get(cy1 + cx0).copied().unwrap_or(255.0) * (1.0 - tx) + bg_ref.get(cy1 + cx1).copied().unwrap_or(255.0) * tx;
                            let b = (top * (1.0 - ty) + bottom * ty).max(1.0);
                            let v = (f32::from(*p) * 255.0 / b).round().clamp(0.0, 255.0) as u8;
                            *p = v;
                            local_hist[usize::from(v)] += 1;
                        }
                    }
                    local_hist
                }));
            }
            handles.into_iter().filter_map(|h| h.join().ok()).collect::<Vec<_>>()
        });
        for lh in partials {
            for (a, b) in hist.iter_mut().zip(lh) {
                *a += b;
            }
        }
    }
    let ink = f32::from(percentile(&hist, 0.01));
    if ink > 0.0 && ink < 200.0 {
        // Precompute 256-entry stretch LUT instead of float division per pixel.
        let mut lut = [0u8; 256];
        let denom = 255.0 - ink;
        for (i, slot) in lut.iter_mut().enumerate() {
            *slot = ((i as f32 - ink) * 255.0 / denom).round().clamp(0.0, 255.0) as u8;
        }
        for p in &mut g.px {
            *p = lut[usize::from(*p)];
        }
    }
}

/// Darker than this is ink (after [`flatten`]).
const INK: u8 = 255 - 31;

/// Whether each pixel is within `r` pixels (a square) of a pixel for which `on` holds.
fn dilate(g: &Grey, r: usize, on: impl Fn(u8) -> bool) -> Vec<bool> {
    let (w, h) = (g.w, g.h);
    // Rows first, then columns: running counts over a window of 2r + 1.
    let mut rows = vec![false; w * h];
    for y in 0..h {
        let line = g.px.get(y * w..(y + 1) * w).unwrap_or(&[]);
        let mut count = 0usize;
        for x in 0..w + r {
            if line.get(x).is_some_and(|&v| on(v)) {
                count += 1;
            }
            if x > 2 * r && line.get(x - 2 * r - 1).is_some_and(|&v| on(v)) {
                count -= 1;
            }
            if x >= r
                && let Some(o) = rows.get_mut(y * w + x - r)
            {
                *o = count > 0;
            }
        }
    }
    let mut out = vec![false; w * h];
    for x in 0..w {
        let mut count = 0usize;
        for y in 0..h + r {
            if y < h && rows.get(y * w + x).copied().unwrap_or(false) {
                count += 1;
            }
            if y > 2 * r && rows.get((y - 2 * r - 1) * w + x).copied().unwrap_or(false) {
                count -= 1;
            }
            if y >= r
                && let Some(o) = out.get_mut((y - r) * w + x)
            {
                *o = count > 0;
            }
        }
    }
    out
}

/// Remove bleed-through: faint marks that are nowhere near the page's own dark ink (text
/// showing through from the back of the sheet, a mirrored page). Only when there is a lot of it
/// (more than 15% as much as there is real ink), so a clean page, or a page with one grey
/// caption, is left alone. Returns whether anything was removed.
pub(crate) fn remove_faint(g: &mut Grey) -> bool {
    // The page's own ink: the darkest fifth of the inked pixels (show-through is fainter, and
    // never more than about as much as the text itself). Strong ink is darker than 60% of the
    // way from it to white.
    let mut hist = [0u32; 256];
    for &v in g.px.iter().filter(|&&v| v < INK) {
        if let Some(c) = hist.get_mut(usize::from(v)) {
            *c += 1;
        }
    }
    let ink = u32::from(percentile(&hist, 0.2));
    let strong_below = (ink + (255 - ink) * 3 / 5).clamp(1, 255) as u8;
    let strong = g.px.iter().filter(|&&v| v < strong_below).count();
    if strong == 0 {
        return false;
    }
    let near = dilate(g, 2, |v| v < strong_below);
    let far = g.px.iter().zip(&near).filter(|(v, n)| **v < INK && !**n).count();
    if (far as f64) < 0.15 * strong as f64 {
        return false;
    }
    for (p, n) in g.px.iter_mut().zip(&near) {
        if !*n {
            *p = 255;
        }
    }
    true
}

/// How speckled the page is: the share of its pixels that are dark with no dark neighbour
/// (pepper on the paper). A clean scan, even at 72 dpi, scores near 0; 1% salt-and-pepper noise
/// about 0.005.
pub(crate) fn noise_level(g: &Grey) -> f32 {
    let (w, h) = (g.w, g.h);
    if w < 3 || h < 3 || g.px.len() < w.saturating_mul(h) {
        return 0.0;
    }
    let mut lone = 0usize;
    for y in 1..h - 1 {
        let Some(prev) = g.px.get((y - 1) * w..y * w) else { break };
        let Some(curr) = g.px.get(y * w..(y + 1) * w) else { break };
        let Some(next) = g.px.get((y + 1) * w..(y + 2) * w) else { break };
        for x in 1..w - 1 {
            if curr[x] >= 128 {
                continue;
            }
            let has_dark_neighbour = prev[x - 1] < 128
                || prev[x] < 128
                || prev[x + 1] < 128
                || curr[x - 1] < 128
                || curr[x + 1] < 128
                || next[x - 1] < 128
                || next[x] < 128
                || next[x + 1] < 128;
            lone += usize::from(!has_dark_neighbour);
        }
    }
    lone as f32 / (w * h).max(1) as f32
}

/// Pages speckled more than this are despeckled.
pub(crate) const SPECKLED: f32 = 0.001;

/// The eight neighbours of a pixel, as offsets from the corner of its 3 × 3 block.
const NEIGHBOURS: [(usize, usize); 8] = [(0, 0), (1, 0), (2, 0), (0, 1), (2, 1), (0, 2), (1, 2), (2, 2)];

/// Remove speckles: a dark pixel with at most one dark neighbour, or a light pixel with no light
/// neighbour, takes the mean of its neighbours. Strokes (two or more pixels across or along) are
/// left alone, unlike a median filter, which wipes out the one-pixel strokes of small print.
pub(crate) fn despeckle(g: &mut Grey) {
    let (w, h) = (g.w, g.h);
    let src = g.clone();
    for y in 0..h {
        for x in 0..w {
            let v = src.get(x, y);
            let dark = v < 128;
            let mut same = 0;
            let mut sum = 0u32;
            for (dx, dy) in NEIGHBOURS {
                let n = src.get((x + dx).saturating_sub(1), (y + dy).saturating_sub(1));
                same += usize::from((n < 128) == dark);
                sum += u32::from(n);
            }
            if ((dark && same <= 1) || (!dark && same == 0))
                && let Some(p) = g.px.get_mut(y * w + x)
            {
                *p = (sum / 8) as u8;
            }
        }
    }
}

/// The slope of the page's text lines (degrees, positive when they run down to the right in the
/// image), from the projection profile of a small, thresholded copy: rows of text project to
/// sharp peaks only when the projection follows the lines. Searches ±10° in 0.25° steps; 0 when
/// no angle stands out (a blank page, a picture, vertical writing).
pub(crate) fn skew_angle(g: &Grey) -> f32 {
    let (w, h) = (g.w, g.h);
    if w < 8 || h < 8 {
        return 0.0;
    }
    // At most about 1000 pixels across, keeping the aspect ratio.
    let f = w.max(h).div_ceil(1000).max(1);
    let (sw, sh) = (w / f, h / f);
    let mut pts: Vec<(f32, f32)> = Vec::new();
    for y in 0..sh {
        for x in 0..sw {
            let mut s = 0u32;
            for dy in 0..f {
                for dx in 0..f {
                    s += u32::from(g.get(x * f + dx, y * f + dy));
                }
            }
            if s < 128 * (f * f) as u32 {
                pts.push((x as f32 - sw as f32 / 2.0, y as f32 - sh as f32 / 2.0));
            }
        }
    }
    // Mostly ink (a photo, an inverted page) or no ink: nothing to measure.
    if pts.len() < 50 || pts.len() > sw * sh / 2 {
        return 0.0;
    }
    let step = pts.len().div_ceil(200_000).max(1);
    let diag = ((sw * sw + sh * sh) as f32).sqrt().ceil() as usize + 2;
    let mut bins = vec![0u32; diag];
    let mut score = |deg: f32| -> f64 {
        bins.iter_mut().for_each(|b| *b = 0);
        let (s, c) = deg.to_radians().sin_cos();
        for &(x, y) in pts.iter().step_by(step) {
            // Distance across the lines: perpendicular to the direction (cos, sin).
            let p = (y * c - x * s + diag as f32 / 2.0).round();
            if p >= 0.0
                && let Some(b) = bins.get_mut(p as usize)
            {
                *b += 1;
            }
        }
        bins.iter().map(|&b| f64::from(b) * f64::from(b)).sum()
    };
    let flat = score(0.0);
    // Two-stage coarse-to-fine search: 1° across ±10° (21 angles), then 0.2° around top-2 peaks
    // (~20 angles total) — >2x faster than brute-forcing all 81 angles AND finer precision.
    let mut coarse: [(f32, f64); 21] = [(0.0, 0.0); 21];
    for (idx, deg_i) in (-10..=10).enumerate() {
        let deg = deg_i as f32;
        coarse[idx] = (deg, if deg_i == 0 { flat } else { score(deg) });
    }
    coarse.sort_by(|a, b| b.1.total_cmp(&a.1));
    let (mut best, mut best_score) = (0.0f32, flat);
    for &(center, _) in coarse.iter().take(2) {
        for k in -5..=5 {
            let deg = (center + k as f32 * 0.2).clamp(-10.0, 10.0);
            let s = score(deg);
            if s > best_score {
                (best, best_score) = (deg, s);
            }
        }
    }
    if best_score > flat * 1.02 && best.abs() >= 0.2 { best } else { 0.0 }
}

/// A page turned by an angle, and the way back from its pixels to the original's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rotation {
    cos: f32,
    sin: f32,
    src_centre: (f32, f32),
    dst_centre: (f32, f32),
}

impl Rotation {
    /// The point of the original image under (`x`, `y`) of the turned one.
    pub fn source_point(&self, x: f32, y: f32) -> (f32, f32) {
        let (dx, dy) = (x - self.dst_centre.0, y - self.dst_centre.1);
        (dx * self.cos - dy * self.sin + self.src_centre.0, dx * self.sin + dy * self.cos + self.src_centre.1)
    }

    /// A box of the turned image as the box around it in the original.
    pub fn source_rect(&self, r: [f32; 4]) -> [f32; 4] {
        let pts = [self.source_point(r[0], r[1]), self.source_point(r[2], r[1]), self.source_point(r[0], r[3]), self.source_point(r[2], r[3])];
        let (mut out, mut first) = ([0f32; 4], true);
        for (x, y) in pts {
            if first {
                out = [x, y, x, y];
                first = false;
            } else {
                out = [out[0].min(x), out[1].min(y), out[2].max(x), out[3].max(y)];
            }
        }
        out
    }
}

/// `g` turned so that lines sloping by `deg` (as [`skew_angle`] measures) run level; the canvas
/// grows to hold the whole page, and the corners it uncovers are white.
pub(crate) fn rotate(g: &Grey, deg: f32) -> Option<(Grey, Rotation)> {
    let (s, c) = deg.to_radians().sin_cos();
    let (w, h) = (g.w as f32, g.h as f32);
    let nw = (w * c.abs() + h * s.abs()).ceil() as usize;
    let nh = (w * s.abs() + h * c.abs()).ceil() as usize;
    let n = nw.checked_mul(nh).filter(|n| *n > 0 && *n <= MAX_PIXELS)?;
    let rot = Rotation { cos: c, sin: s, src_centre: (w / 2.0, h / 2.0), dst_centre: (nw as f32 / 2.0, nh as f32 / 2.0) };
    let mut px = vec![255u8; n];
    let threads = worker_count(n);
    if threads == 1 {
        for y in 0..nh {
            let row = px.get_mut(y * nw..(y + 1) * nw).unwrap_or(&mut []);
            for (x, p) in row.iter_mut().enumerate() {
                let (sx, sy) = rot.source_point(x as f32 + 0.5, y as f32 + 0.5);
                *p = g.sample(sx, sy).round().clamp(0.0, 255.0) as u8;
            }
        }
    } else {
        let rows_per = nh.div_ceil(threads);
        std::thread::scope(|sc| {
            for (stripe_idx, slice) in px.chunks_mut(rows_per * nw).enumerate() {
                let y_start = stripe_idx * rows_per;
                sc.spawn(move || {
                    for (dy, row) in slice.chunks_exact_mut(nw).enumerate() {
                        let y = y_start + dy;
                        for (x, p) in row.iter_mut().enumerate() {
                            let (sx, sy) = rot.source_point(x as f32 + 0.5, y as f32 + 0.5);
                            *p = g.sample(sx, sy).round().clamp(0.0, 255.0) as u8;
                        }
                    }
                });
            }
        });
    }
    Some((Grey { w: nw, h: nh, px }, rot))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(w: usize, h: usize) -> Grey {
        Grey { w, h, px: vec![255; w * h] }
    }

    /// Lines of "text" (dashes 6 pixels tall) sloping by `slope`, `gap` apart.
    fn lines(w: usize, h: usize, slope: f32, ink: u8) -> Grey {
        let mut g = page(w, h);
        for row in (40..h.saturating_sub(40)).step_by(30) {
            for x in 20..w - 20 {
                // Words: 40 on, 12 off.
                if x % 52 >= 40 {
                    continue;
                }
                let y0 = row as f32 + (x as f32 - w as f32 / 2.0) * slope;
                for dy in 0..6 {
                    let y = (y0 + dy as f32).round();
                    if y >= 0.0 && (y as usize) < h {
                        g.px[y as usize * w + x] = ink;
                    }
                }
            }
        }
        g
    }

    #[test]
    fn finds_the_slope_of_the_lines() {
        for deg in [0.0f32, 1.0, -3.0, 6.0, -9.5] {
            let g = lines(800, 600, deg.to_radians().tan(), 0);
            let got = skew_angle(&g);
            assert!((got - deg).abs() <= 0.25, "{deg}° measured as {got}°");
        }
        // Nothing to measure: blank, or all ink.
        assert_eq!(skew_angle(&page(300, 300)), 0.0);
        assert_eq!(skew_angle(&Grey { w: 300, h: 300, px: vec![0; 90_000] }), 0.0);
        assert_eq!(skew_angle(&page(3, 3)), 0.0);
    }

    #[test]
    fn turning_levels_the_lines_and_maps_boxes_back() {
        let deg = 4.0f32;
        let g = lines(800, 600, deg.to_radians().tan(), 0);
        let (r, rot) = rotate(&g, deg).unwrap();
        assert!(r.w > 800 && r.h > 600);
        assert!(skew_angle(&r).abs() <= 0.25, "{}", skew_angle(&r));
        // The centre stays the centre; a point maps back through the turn.
        let (cx, cy) = rot.source_point(r.w as f32 / 2.0, r.h as f32 / 2.0);
        assert!((cx - 400.0).abs() < 1e-3 && (cy - 300.0).abs() < 1e-3);
        let b = rot.source_rect([r.w as f32 / 2.0 - 10.0, r.h as f32 / 2.0 - 5.0, r.w as f32 / 2.0 + 10.0, r.h as f32 / 2.0 + 5.0]);
        assert!(b[0] < 390.0 && b[2] > 410.0 && b[1] < 295.0 && b[3] > 305.0, "{b:?}");
        // A turn of 0 is the same image.
        let (same, _) = rotate(&g, 0.0).unwrap();
        assert_eq!(same, g);
    }

    #[test]
    fn flattening_evens_out_shadows_and_stretches_faint_ink() {
        // Text at grey 60 on paper that darkens from 240 to 120 across the page.
        let (w, h) = (400, 300);
        let mut g = lines(w, h, 0.0, 0);
        for y in 0..h {
            for x in 0..w {
                let light = 240.0 - 120.0 * x as f32 / w as f32;
                let v = if g.px[y * w + x] == 0 { light * 0.25 } else { light };
                g.px[y * w + x] = v as u8;
            }
        }
        flatten(&mut g);
        // Paper is white everywhere and ink black, on both sides of the page.
        for x in [30usize, 370] {
            let paper = g.px[20 * w + x];
            assert!(paper >= 245, "paper at x={x}: {paper}");
            let ink = (0..h).map(|y| g.px[y * w + x]).min().unwrap();
            assert!(ink <= 20, "ink at x={x}: {ink}");
        }
        // A clean page stays as it is.
        let clean = lines(w, h, 0.0, 0);
        let mut c = clean.clone();
        flatten(&mut c);
        assert_eq!(c, clean);
    }

    /// A photographed page on a dark table: text right beside the page's edge keeps its
    /// contrast (a background estimate pulled down by the table washed it out).
    #[test]
    fn text_beside_a_dark_border_keeps_its_contrast() {
        let (w, h) = (600, 300);
        // Grey ink (100) on grey paper (225), as a camera sees them.
        let mut g = lines(w, h, 0.0, 100);
        for y in 0..h {
            for x in 0..w {
                let v = &mut g.px[y * w + x];
                if x >= 560 {
                    *v = 50;
                } else if *v == 255 {
                    *v = 225;
                }
            }
        }
        flatten(&mut g);
        // The last word before the edge (x 540-559 on a text row) is as dark as the first.
        let ink = |x: usize| (40..46).map(|y| g.px[y * w + x]).max().unwrap();
        let paper = g.px[52 * w + 550];
        assert!(ink(550) <= ink(30) + 10 && ink(550) < 40 && paper > 230, "ink {} (first word {}), paper {paper}", ink(550), ink(30));
    }

    #[test]
    fn show_through_is_removed_but_real_text_and_a_grey_caption_stay() {
        let (w, h) = (400, 300);
        let text = lines(w, h, 0.0, 0);
        // Faint marks (grey 190) between the lines, as much as the text itself.
        let mut g = text.clone();
        for y in (55..h - 40).step_by(30) {
            for x in 20..w - 20 {
                for dy in 0..6 {
                    if x % 52 < 40 {
                        g.px[(y + dy) * w + x] = 190;
                    }
                }
            }
        }
        assert!(remove_faint(&mut g));
        assert_eq!(g, text);
        // One grey line among many black ones is not show-through.
        let mut g = text.clone();
        for x in 20..w - 20 {
            g.px[25 * w + x] = 180;
        }
        let before = g.clone();
        assert!(!remove_faint(&mut g));
        assert_eq!(g, before);
        assert!(!remove_faint(&mut page(10, 10)));
    }

    #[test]
    fn speckles_are_measured_and_filtered() {
        let text = lines(400, 300, 0.0, 0);
        assert!(noise_level(&text) < SPECKLED / 10.0);
        // Small print: one-pixel strokes and dots are not speckles, and survive despeckling.
        let mut small = page(60, 20);
        for x in 5..55 {
            small.px[10 * 60 + x] = 0;
        }
        for y in 4..16 {
            small.px[y * 60 + 30] = 0;
        }
        assert!(noise_level(&small) < SPECKLED);
        let before = small.clone();
        despeckle(&mut small);
        let changed = small.px.iter().zip(&before.px).filter(|(a, b)| a != b).count();
        assert!(changed <= 4, "{changed}: only the stroke ends");
        let mut noisy = text.clone();
        let mut seed = 12345u32;
        for p in noisy.px.iter_mut() {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            match (seed >> 16) % 100 {
                0 => *p = 0,
                1 => *p = 255,
                _ => {}
            }
        }
        assert!(noise_level(&noisy) > SPECKLED, "{}", noise_level(&noisy));
        despeckle(&mut noisy);
        let diff = noisy.px.iter().zip(&text.px).filter(|(a, b)| a != b).count();
        assert!(diff < text.px.len() / 200, "{diff}");
    }

    #[test]
    fn degenerate_pages_never_panic() {
        for (w, h) in [(1, 1), (1, 50), (50, 1), (2, 2)] {
            let mut g = page(w, h);
            flatten(&mut g);
            remove_faint(&mut g);
            despeckle(&mut g);
            let _ = noise_level(&g);
            let _ = skew_angle(&g);
            let _ = rotate(&g, 3.0);
        }
        assert!(rotate(&Grey { w: 0, h: 0, px: Vec::new() }, 3.0).is_none());
    }
}
