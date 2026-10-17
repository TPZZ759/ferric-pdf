//! Drawing new letters into a scan, so they look scanned too ("scan-matched" ink): the glyph
//! outlines are filled at the image's own resolution (anti-aliased, from an 8× finer grid), made
//! as heavy as the letters around them (grown or thinned on that grid to the measured stroke),
//! blurred by what the scan's own edges show of its optics, and laid on the paper in the ink's
//! measured colour with its grain. A bi-level image gets them thresholded, as its scanner did.

use pdfcraft_content::{Matrix, parse};
use pdfcraft_fonts::faces::GlyphPath;

use super::look::{Measure, Rng};
use super::raster::Raster;

/// One glyph to draw: its outline (1000-unit em, baseline at 0) and the transform from that em
/// to image pixels (x right, y down).
pub(crate) struct Placed<'a> {
    pub glyph: &'a GlyphPath,
    pub to_px: Matrix,
}

/// Line segments of outlines in pixels: `[x0, y0, x1, y1]`.
fn segments(glyphs: &[Placed]) -> Vec<[f64; 4]> {
    let mut out = Vec::new();
    for g in glyphs {
        let m = g.to_px;
        let mut start: Option<(f64, f64)> = None;
        let mut at: Option<(f64, f64)> = None;
        let close = |out: &mut Vec<[f64; 4]>, at: Option<(f64, f64)>, start: Option<(f64, f64)>| {
            if let (Some(a), Some(s)) = (at, start)
                && a != s
            {
                out.push([a.0, a.1, s.0, s.1]);
            }
        };
        for op in parse(&g.glyph.ops).ops {
            let p = |i: usize| -> Option<(f64, f64)> { Some(m.apply(op.num(i)?, op.num(i + 1)?)) };
            match op.op.as_slice() {
                b"m" => {
                    close(&mut out, at, start);
                    start = p(0);
                    at = start;
                }
                b"l" => {
                    if let (Some(a), Some(b)) = (at, p(0)) {
                        out.push([a.0, a.1, b.0, b.1]);
                        at = Some(b);
                    }
                }
                b"c" | b"v" | b"y" => {
                    let (c1, c2, end) = match op.op.as_slice() {
                        b"c" => (p(0), p(2), p(4)),
                        b"v" => (at, p(0), p(2)),
                        _ => (p(0), p(2), p(2)),
                    };
                    let (Some(a), Some(c1), Some(c2), Some(e)) = (at, c1, c2, end) else { continue };
                    let len = (c1.0 - a.0).hypot(c1.1 - a.1) + (c2.0 - c1.0).hypot(c2.1 - c1.1) + (e.0 - c2.0).hypot(e.1 - c2.1);
                    // Cut into pieces about a third of a pixel long.
                    let n = (len * 3.0).ceil().clamp(1.0, 64.0) as usize;
                    let mut prev = a;
                    for k in 1..=n {
                        let t = k as f64 / n as f64;
                        let u = 1.0 - t;
                        let q = (
                            u * u * u * a.0 + 3.0 * u * u * t * c1.0 + 3.0 * u * t * t * c2.0 + t * t * t * e.0,
                            u * u * u * a.1 + 3.0 * u * u * t * c1.1 + 3.0 * u * t * t * c2.1 + t * t * t * e.1,
                        );
                        out.push([prev.0, prev.1, q.0, q.1]);
                        prev = q;
                    }
                    at = Some(e);
                }
                b"h" => {
                    close(&mut out, at, start);
                    at = start;
                }
                b"re" => {
                    close(&mut out, at, start);
                    if let (Some(x), Some(y), Some(w), Some(h)) = (op.num(0), op.num(1), op.num(2), op.num(3)) {
                        let c = [m.apply(x, y), m.apply(x + w, y), m.apply(x + w, y + h), m.apply(x, y + h)];
                        for (a, b) in c.iter().zip(c.iter().cycle().skip(1)) {
                            out.push([a.0, a.1, b.0, b.1]);
                        }
                        start = Some(c[0]);
                        at = start;
                    }
                }
                _ => {}
            }
        }
        close(&mut out, at, start);
    }
    out.retain(|s| s.iter().all(|v| v.is_finite()));
    out
}

/// A grid of samples over a pixel box.
#[derive(Clone, Debug)]
pub(crate) struct Grid {
    /// Top-left pixel and size (pixels).
    pub x0: i64,
    pub y0: i64,
    pub w: usize,
    pub h: usize,
    pub v: Vec<f32>,
}

/// Subsamples per pixel side.
const SS: usize = 8;
/// Most fine-grid cells one drawing may take (larger ones use a coarser grid).
const MAX_FINE: usize = 48_000_000;

/// The outlines filled (non-zero winding) on a grid `ss` times finer than the pixels of box
/// `[x0, y0, w, h]`.
fn fill(segs: &[[f64; 4]], x0: i64, y0: i64, w: usize, h: usize, ss: usize) -> Vec<bool> {
    let (fw, fh) = (w * ss, h * ss);
    let mut mask = vec![false; fw * fh];
    let step = 1.0 / ss as f64;
    let mut xs: Vec<(f64, i32)> = Vec::new();
    for fy in 0..fh {
        let y = y0 as f64 + (fy as f64 + 0.5) * step;
        xs.clear();
        for s in segs {
            let (ya, yb) = (s[1], s[3]);
            if (ya <= y && yb > y) || (yb <= y && ya > y) {
                let t = (y - ya) / (yb - ya);
                xs.push((s[0] + t * (s[2] - s[0]), if yb > ya { 1 } else { -1 }));
            }
        }
        if xs.is_empty() {
            continue;
        }
        xs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut wind = 0i32;
        for k in 0..xs.len() {
            let Some(&(xa, d)) = xs.get(k) else { continue };
            let before = wind;
            wind += d;
            if before == 0 && wind != 0 {
                // Inside from xa to where the winding returns to zero.
                let mut w2 = wind;
                let mut xb = xa;
                for &(x, d2) in xs.iter().skip(k + 1) {
                    w2 += d2;
                    xb = x;
                    if w2 == 0 {
                        break;
                    }
                }
                // Fine columns whose centre is inside [xa, xb).
                let c0 = ((xa - x0 as f64) * ss as f64 - 0.5).ceil().max(0.0) as usize;
                let c1 = ((xb - x0 as f64) * ss as f64 - 0.5).ceil().max(0.0) as usize;
                let row = fy * fw;
                for c in c0.min(fw)..c1.min(fw) {
                    if let Some(v) = mask.get_mut(row + c) {
                        *v = true;
                    }
                }
            }
        }
    }
    mask
}

/// Grow (`by` > 0) or thin (`by` < 0) a mask by `by` cells, alternating square and cross steps
/// (an octagon, close to a disc).
fn morph(mask: &mut [bool], w: usize, h: usize, by: i64) {
    let grow = by > 0;
    for k in 0..by.unsigned_abs() {
        let prev = mask.to_vec();
        let square = k % 2 == 0;
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if prev.get(i).copied() == Some(grow) {
                    continue;
                }
                let mut hit = false;
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        if (dx == 0 && dy == 0) || (!square && dx != 0 && dy != 0) {
                            continue;
                        }
                        let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                        let v = if nx < 0 || ny < 0 || nx >= w as i64 || ny >= h as i64 {
                            false
                        } else {
                            prev.get(ny as usize * w + nx as usize).copied().unwrap_or(false)
                        };
                        hit |= v == grow;
                    }
                }
                if hit && let Some(m) = mask.get_mut(i) {
                    *m = grow;
                }
            }
        }
    }
}

/// The median length of the horizontal runs of `mask` (in cells) over rows whose centre is in the
/// band `t ∈ band` of the frame given by `origin` and the unit vector `up` (pixels).
fn median_run(mask: &[bool], (w, h, ss): (usize, usize, usize), (x0, y0): (i64, i64), look: &InkLook) -> Option<f64> {
    let (origin, up, band) = (look.origin, look.up, look.band);
    let mut runs: Vec<usize> = Vec::new();
    let step = 1.0 / ss as f64;
    for fy in 0..h {
        let y = y0 as f64 + (fy as f64 + 0.5) * step;
        let mut run = 0usize;
        for fx in 0..w {
            let x = x0 as f64 + (fx as f64 + 0.5) * step;
            let t = (x - origin[0]) * up[0] + (y - origin[1]) * up[1];
            let on = (band.0..=band.1).contains(&t) && mask.get(fy * w + fx).copied().unwrap_or(false);
            if on {
                run += 1;
            } else if run > 0 {
                runs.push(run);
                run = 0;
            }
        }
    }
    if runs.len() < 4 {
        return None;
    }
    let mid = runs.len() / 2;
    runs.select_nth_unstable(mid);
    runs.get(mid).map(|r| *r as f64 / ss as f64)
}

/// A Gaussian blur of `g` by `sigma` pixels (separable, kernel to 3σ).
fn blur(g: &mut Grid, sigma: f64) {
    if sigma.is_nan() || sigma <= 0.05 {
        return;
    }
    let r = (sigma * 3.0).ceil().min(12.0) as i64;
    let k: Vec<f32> = (-r..=r).map(|i| (-(i * i) as f64 / (2.0 * sigma * sigma)).exp() as f32).collect();
    let sum: f32 = k.iter().sum();
    let k: Vec<f32> = k.iter().map(|v| v / sum).collect();
    let (w, h) = (g.w, g.h);
    let mut tmp = vec![0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0;
            for (j, kv) in k.iter().enumerate() {
                let sx = x as i64 + j as i64 - r;
                if sx >= 0 && (sx as usize) < w {
                    acc += kv * g.v.get(y * w + sx as usize).copied().unwrap_or(0.0);
                }
            }
            if let Some(t) = tmp.get_mut(y * w + x) {
                *t = acc;
            }
        }
    }
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0;
            for (j, kv) in k.iter().enumerate() {
                let sy = y as i64 + j as i64 - r;
                if sy >= 0 && (sy as usize) < h {
                    acc += kv * tmp.get(sy as usize * w + x).copied().unwrap_or(0.0);
                }
            }
            if let Some(v) = g.v.get_mut(y * w + x) {
                *v = acc;
            }
        }
    }
}

/// How new letters are made to look like the scan's.
#[derive(Clone, Debug)]
pub(crate) struct InkLook {
    /// The extra blur (pixels, Gaussian σ) on top of a pixel's own area.
    pub blur: f64,
    /// The stroke thickness to match (pixels), and the frame its band is measured in: the
    /// baseline's start, the unit vector up the letters (pixels) and the x-height band (`t`
    /// from the baseline), for the new letters' own stroke.
    pub stroke: Option<f64>,
    /// The letters' own stroke (pixels) as drawn, when known from more letters than these (else
    /// read from them).
    pub own: Option<f64>,
    pub origin: [f64; 2],
    pub up: [f64; 2],
    pub band: (f64, f64),
}

/// The coverage (0–1 per pixel) of `glyphs` drawn the way `look` says, over the pixels they and
/// their blur touch; `None` when there is nothing to draw or it would be too large.
pub(crate) fn coverage(glyphs: &[Placed], look: &InkLook, w_img: usize, h_img: usize) -> Option<Grid> {
    let segs = segments(glyphs);
    if segs.is_empty() {
        return None;
    }
    let pad = (look.blur * 3.0).ceil() + 3.0;
    let (mut lx, mut ly, mut hx, mut hy) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for s in &segs {
        lx = lx.min(s[0].min(s[2]));
        hx = hx.max(s[0].max(s[2]));
        ly = ly.min(s[1].min(s[3]));
        hy = hy.max(s[1].max(s[3]));
    }
    let x0 = ((lx - pad).floor().max(0.0)) as i64;
    let y0 = ((ly - pad).floor().max(0.0)) as i64;
    let x1 = ((hx + pad).ceil().min(w_img as f64)) as i64;
    let y1 = ((hy + pad).ceil().min(h_img as f64)) as i64;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    if w.saturating_mul(h) > MAX_FINE {
        return None;
    }
    let ss = if w * h * SS * SS <= MAX_FINE { SS } else { 2 };
    let (fw, fh) = (w * ss, h * ss);
    let mut mask = fill(&segs, x0, y0, w, h, ss);
    // As heavy as the scan's letters: grown or thinned on the fine grid by half the difference
    // between the strokes on each side (at most a pixel and a half).
    if let Some(target) = look.stroke
        && let Some(own) = look.own.or_else(|| median_run(&mask, (fw, fh, ss), (x0, y0), look))
    {
        let by = ((target - own) / 2.0 * ss as f64).round().clamp(-1.5 * ss as f64, 1.5 * ss as f64) as i64;
        morph(&mut mask, fw, fh, by);
    }
    let area = (ss * ss) as f32;
    let mut v = vec![0f32; w * h];
    for y in 0..fh {
        for x in 0..fw {
            if mask.get(y * fw + x).copied().unwrap_or(false)
                && let Some(c) = v.get_mut((y / ss) * w + x / ss)
            {
                *c += 1.0 / area;
            }
        }
    }
    let mut g = Grid { x0, y0, w, h, v };
    blur(&mut g, look.blur);
    Some(g)
}

/// Lay coverage `g` onto the raster in the ink's colour: continuous samples blend from the paper
/// under them to the ink (with its grain); palette indexes, masks and bi-level samples take the
/// ink where the coverage passes one half.
pub(crate) fn lay(r: &mut Raster, g: &Grid, m: &Measure, rng: &mut Rng) -> usize {
    let n = r.n;
    let continuous = r.continuous();
    let max = f32::from(r.max());
    let mut painted = 0usize;
    for gy in 0..g.h {
        for gx in 0..g.w {
            let c = g.v.get(gy * g.w + gx).copied().unwrap_or(0.0).clamp(0.0, 1.0);
            if c < 0.004 {
                continue;
            }
            let (x, y) = (g.x0 + gx as i64, g.y0 + gy as i64);
            if x < 0 || y < 0 || x as usize >= r.w || y as usize >= r.h {
                continue;
            }
            let p = (y as usize * r.w + x as usize) * n;
            let Some(dst) = r.data.get_mut(p..p + n) else { continue };
            if continuous {
                // Grain: a roughly normal deviate (sum of three uniforms) per pixel.
                let z = ((rng.next() % 1000) as f32 + (rng.next() % 1000) as f32 + (rng.next() % 1000) as f32) / 1000.0 - 1.5;
                for (k, d) in dst.iter_mut().enumerate() {
                    let ink = m.ink_raw.get(k).copied().unwrap_or(0.0) + z * 2.0 * m.ink_sd.get(k).copied().unwrap_or(0.0);
                    let v = f32::from(*d) * (1.0 - c) + ink * c;
                    *d = v.round().clamp(0.0, max) as u8;
                }
            } else if c >= 0.5 {
                for (k, d) in dst.iter_mut().enumerate() {
                    *d = m.ink_raw.get(k).copied().unwrap_or(0.0).round().clamp(0.0, max) as u8;
                }
            } else {
                continue;
            }
            painted += 1;
        }
    }
    painted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(size: f64) -> GlyphPath {
        GlyphPath { ops: format!("0 0 m {size} 0 l {size} {size} l 0 {size} l h").into_bytes(), advance: 1.0, bbox: [0.0, 0.0, size, size] }
    }

    #[test]
    fn a_square_is_filled_with_partial_coverage_at_its_edges() {
        // A 1000-unit square drawn 4.5 px wide from (2, 2): pixels inside are full, the edge
        // column half covered.
        let g = square(1000.0);
        let m = Matrix([0.0045, 0.0, 0.0, -0.0045, 2.0, 6.5]);
        let look = InkLook { blur: 0.0, stroke: None, own: None, origin: [0.0; 2], up: [0.0, -1.0], band: (0.0, 0.0) };
        let grid = coverage(&[Placed { glyph: &g, to_px: m }], &look, 20, 20).unwrap();
        let at = |x: i64, y: i64| grid.v[((y - grid.y0) as usize) * grid.w + (x - grid.x0) as usize];
        assert!((at(3, 4) - 1.0).abs() < 1e-6, "{}", at(3, 4));
        assert!((at(6, 4) - 0.5).abs() < 0.07, "{}", at(6, 4));
        assert!(at(8, 4) < 1e-6);
        let total: f32 = grid.v.iter().sum();
        assert!((total - 4.5 * 4.5).abs() < 0.5, "{total}");
        // Blurred, the total stays and the edge softens.
        let look = InkLook { blur: 1.0, ..look };
        let blurred = coverage(&[Placed { glyph: &g, to_px: m }], &look, 20, 20).unwrap();
        let total2: f32 = blurred.v.iter().sum();
        assert!((total2 - total).abs() < 0.5, "{total2} vs {total}");
        let peak = blurred.v.iter().copied().fold(0.0, f32::max);
        assert!(peak < 1.0 && peak > 0.6, "{peak}");
    }

    #[test]
    fn strokes_are_grown_to_the_measured_weight() {
        // A vertical bar 2 px wide; asked for 4 px it gains a pixel on each side.
        let g = GlyphPath { ops: b"0 0 m 200 0 l 200 1000 l 0 1000 l h".to_vec(), advance: 1.0, bbox: [0.0, 0.0, 200.0, 1000.0] };
        let m = Matrix([0.01, 0.0, 0.0, -0.01, 5.0, 15.0]);
        let look = InkLook { blur: 0.0, stroke: Some(4.0), own: None, origin: [0.0, 15.0], up: [0.0, -1.0], band: (2.0, 8.0) };
        let grid = coverage(&[Placed { glyph: &g, to_px: m }], &look, 30, 30).unwrap();
        let row: f32 = (0..grid.w).map(|x| grid.v[(10 - grid.y0 as usize) * grid.w + x]).sum();
        assert!((row - 4.0).abs() < 0.3, "{row}");
    }
}

#[cfg(test)]
mod calibration {
    use super::*;
    use crate::scan::look::{Frame, edge_blur};
    use crate::scan::raster::{Codec, Model};

    /// Stems 4.3 px wide every 11.7 px drawn at `blur`, paper 230 and ink 20: the softness the
    /// scan's edge reading gives them.
    pub(crate) fn measured(blur: f64) -> f64 {
        let (w, h) = (400usize, 60usize);
        let bar = GlyphPath { ops: b"0 0 m 430 0 l 430 1000 l 0 1000 l h".to_vec(), advance: 1.0, bbox: [0.0, 0.0, 430.0, 1000.0] };
        let placed: Vec<Placed> =
            (0..30).map(|i| Placed { glyph: &bar, to_px: Matrix([0.01, 0.0, 0.0, -0.04, 20.0 + i as f64 * 11.7, 50.0]) }).collect();
        let look = InkLook { blur, stroke: None, own: None, origin: [0.0, 50.0], up: [0.0, -1.0], band: (0.0, 0.0) };
        let g = coverage(&placed, &look, w, h).unwrap();
        let mut data = vec![230u8; w * h];
        for gy in 0..g.h {
            for gx in 0..g.w {
                let c = g.v[gy * g.w + gx];
                let (x, y) = (g.x0 as usize + gx, g.y0 as usize + gy);
                data[y * w + x] = (230.0 - 210.0 * c).round() as u8;
            }
        }
        let r = Raster::for_tests(w, h, 1, 8, data, Model::Gray, Codec::Lossless);
        let line = Frame::of([10.0, 52.0], [390.0, 52.0], [10.0, 8.0]).unwrap();
        edge_blur(&r, &line, (0.0, 190.0), (15.0, 30.0), 230.0, 20.0).unwrap()
    }

    #[test]
    fn crisp_edges_read_as_the_sharp_baseline() {
        let crisp = measured(0.0);
        let soft = measured(1.0);
        eprintln!("CALIBRATION crisp {crisp:.3} soft(1.0) {soft:.3}");
        assert!((crisp - crate::scan::SHARP_EDGE).abs() < 0.06, "{crisp}");
        assert!((crate::scan::extra_blur(Some(soft)) - 1.0).abs() < 0.2, "{soft}");
    }
}
