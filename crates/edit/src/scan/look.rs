//! Reading how scanned text looks, and taking it off the page.
//!
//! Everything here works in the page image's pixels. A line of words is looked at in its own
//! frame (along the baseline, up the letters), so a crooked or rotated scan reads the same as a
//! straight one: the paper's colour and grain from a ring around the line, the ink's colour,
//! where the baseline and the tops of the letters are, and how thick the strokes are. Erasing a
//! word repaints only the pixels that aren't paper (the ink, its anti-aliased edge and any JPEG
//! ringing), from the paper around them plus grain sampled from the ring, so the rest of the
//! box keeps its texture.

use super::raster::Raster;

/// A word's frame in image pixels: `o` is its box's bottom-left corner (as read), `ax` the unit
/// vector along the baseline and `ay` the unit vector up the letters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Frame {
    pub o: [f64; 2],
    pub ax: [f64; 2],
    pub ay: [f64; 2],
    /// Length along `ax` and height along `ay`, in pixels.
    pub len: f64,
    pub height: f64,
}

impl Frame {
    /// The frame of a box given by three corners (pixels): bottom-left, bottom-right, top-left.
    pub fn of(bl: [f64; 2], br: [f64; 2], tl: [f64; 2]) -> Option<Frame> {
        let along = [br[0] - bl[0], br[1] - bl[1]];
        let up = [tl[0] - bl[0], tl[1] - bl[1]];
        let (len, height) = (along[0].hypot(along[1]), up[0].hypot(up[1]));
        let ok = len.is_finite() && height.is_finite() && len > 0.5 && height > 0.5;
        ok.then(|| Frame { o: bl, ax: [along[0] / len, along[1] / len], ay: [up[0] / height, up[1] / height], len, height })
    }

    /// The pixel position at `s` along and `t` up.
    pub fn at(&self, s: f64, t: f64) -> [f64; 2] {
        [self.o[0] + s * self.ax[0] + t * self.ay[0], self.o[1] + s * self.ax[1] + t * self.ay[1]]
    }

    /// Where pixel position `p` is in the frame (`s`, `t`).
    pub fn local(&self, p: [f64; 2]) -> Option<(f64, f64)> {
        let det = self.ax[0] * self.ay[1] - self.ax[1] * self.ay[0];
        if det.abs() < 1e-9 {
            return None;
        }
        let (dx, dy) = (p[0] - self.o[0], p[1] - self.o[1]);
        Some(((dx * self.ay[1] - dy * self.ay[0]) / det, (self.ax[0] * dy - self.ax[1] * dx) / det))
    }
}

/// Where one word's ink is along its line (pixels from the line frame's origin).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WordInk {
    /// The word's box along the line.
    pub box_s: (f64, f64),
    /// The first and last ink along the line, if the word has any.
    pub ink_s: Option<(f64, f64)>,
    /// The word's own baseline (`t`), for the line's slope.
    pub base_t: Option<f64>,
}

/// What a line of scanned text looks like, measured in its frame (pixels).
#[derive(Clone, Debug)]
pub(crate) struct Measure {
    /// The paper: colour (RGB 0–255), lightness, its grain (robust standard deviation) and its
    /// raw samples (median, or most common value for palettes and masks).
    pub bg: [f32; 3],
    pub bg_lum: f32,
    pub noise: f32,
    pub bg_raw: Vec<u8>,
    /// Paper pixels from the ring as deviations from their mean (raw units), for grain.
    pub grain: Vec<Vec<f32>>,
    /// The ink's colour.
    pub ink: [f32; 3],
    /// How far from the paper's lightness a pixel is "not paper" (and erased).
    pub erase_dev: f32,
    /// Baseline, x-height (top of the dense band) and top of the ink, as `t` in the frame.
    pub base_t: f64,
    pub x_t: f64,
    pub top_t: f64,
    /// Lowest ink (descenders), as `t`.
    pub bottom_t: f64,
    /// Median stroke thickness across (horizontal runs) and along (vertical runs), pixels.
    pub stroke: f64,
    pub stroke_v: Option<f64>,
    pub words: Vec<WordInk>,
}

impl Measure {
    /// The line's slope (`t` per `s`) from its words' baselines, when it has enough of them.
    pub fn slope(&self) -> f64 {
        let pts: Vec<(f64, f64)> =
            self.words.iter().filter_map(|w| Some((w.ink_s.map_or((w.box_s.0 + w.box_s.1) / 2.0, |(a, b)| (a + b) / 2.0), w.base_t?))).collect();
        if pts.len() < 3 {
            return 0.0;
        }
        let n = pts.len() as f64;
        let (ms, mt) = (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
        let (mut num, mut den) = (0.0, 0.0);
        for (s, t) in &pts {
            num += (s - ms) * (t - mt);
            den += (s - ms) * (s - ms);
        }
        let b = if den > 1e-9 { num / den } else { 0.0 };
        // A slope only counts when the words agree on it (less than ~6°), and a tiny one is noise.
        if !b.is_finite() || b.abs() > 0.1 || b.abs() < 0.002 { 0.0 } else { b }
    }

    /// Whether the strokes have the contrast of a serif face (thin horizontals, thick verticals).
    pub fn serif(&self) -> bool {
        self.stroke_v.is_some_and(|v| self.stroke > 0.0 && v / self.stroke < 0.62)
    }
}

/// Deterministic noise for grain (xorshift).
pub(crate) struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed | 1)
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn median(v: &mut [f32]) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    let mid = v.len() / 2;
    v.select_nth_unstable_by(mid, f32::total_cmp);
    v.get(mid).copied()
}

fn pixel_at(r: &Raster, p: [f64; 2]) -> Option<usize> {
    let (x, y) = (p[0].floor(), p[1].floor());
    if !(x >= 0.0 && y >= 0.0 && (x as usize) < r.w && (y as usize) < r.h) {
        return None;
    }
    Some(y as usize * r.w + x as usize)
}

/// Most cells a measured patch may have (larger lines are sampled more coarsely).
const MAX_CELLS: f64 = 4.0e6;

/// Measure a line given its frame and its words' boxes along it (`s` ranges, pixels).
pub(crate) fn measure(r: &Raster, line: &Frame, words: &[(f64, f64)]) -> Option<Measure> {
    let h = line.height;
    let (pad_t, pad_s) = (0.35 * h, 0.5 * h);
    let (s0, s1, t0, t1) = (-pad_s, line.len + pad_s, -pad_t, h + pad_t);
    let area = (s1 - s0) * (t1 - t0);
    let step = (area / MAX_CELLS).sqrt().max(1.0);
    let cols = ((s1 - s0) / step).ceil() as usize;
    let rows = ((t1 - t0) / step).ceil() as usize;
    if cols == 0 || rows == 0 {
        return None;
    }
    let s_of = |c: usize| s0 + (c as f64 + 0.5) * step;
    let t_of = |row: usize| t1 - (row as f64 + 0.5) * step;
    // Lightness of every cell (NaN off the image), and the pixel it samples.
    let mut cells: Vec<(f32, Option<usize>)> = Vec::with_capacity(rows * cols);
    for row in 0..rows {
        for c in 0..cols {
            let p = pixel_at(r, line.at(s_of(c), t_of(row)));
            cells.push((p.map_or(f32::NAN, |p| r.lum(p)), p));
        }
    }
    // The ring: outside the box (by a tenth of its height), inside the patch.
    let margin = 0.1 * h;
    let in_ring = |s: f64, t: f64| t > h + margin || t < -margin || s < -margin || s > line.len + margin;
    let mut ring: Vec<(f32, usize)> = Vec::new();
    for row in 0..rows {
        for c in 0..cols {
            if let Some((l, Some(p))) = cells.get(row * cols + c).copied()
                && in_ring(s_of(c), t_of(row))
            {
                ring.push((l, p));
            }
        }
    }
    if ring.len() < 8 {
        return None;
    }
    let mut ls: Vec<f32> = ring.iter().map(|x| x.0).collect();
    let bg_lum = median(&mut ls)?;
    let mut dev: Vec<f32> = ring.iter().map(|x| (x.0 - bg_lum).abs()).collect();
    let noise = (median(&mut dev)? * 1.4826).max(1.0);
    // Paper pixels of the ring: within three noise levels of the median.
    let paper: Vec<usize> = ring.iter().filter(|x| (x.0 - bg_lum).abs() <= 3.0 * noise).map(|x| x.1).collect();
    let bg_raw = typical_raw(r, &paper)?;
    let bg = mean_rgb(r, &paper);
    // Grain: paper pixels' deviations from their mean (zero-mean, so the fill isn't darker or
    // lighter on average). Clean paper (a rendered or JPEG-smoothed page) gets none.
    let mut grain: Vec<Vec<f32>> = Vec::new();
    if noise >= 2.0 {
        let every = (paper.len() / 2048).max(1);
        let samples: Vec<&[u8]> = paper.iter().step_by(every).filter_map(|&p| r.data.get(p * r.n..(p + 1) * r.n)).collect();
        let mean: Vec<f32> = (0..r.n)
            .map(|c| samples.iter().map(|px| f32::from(px.get(c).copied().unwrap_or(0))).sum::<f32>() / samples.len().max(1) as f32)
            .collect();
        grain = samples.iter().map(|px| px.iter().zip(&mean).map(|(v, m)| f32::from(*v) - m).collect()).collect();
    }

    // The ink: cells in the box far from the paper; the darker (or lighter) side of the paper.
    let in_box = |s: f64, t: f64| (-0.1 * h..=1.1 * h).contains(&t) && (0.0..=line.len).contains(&s);
    let far = (6.0 * noise).max(24.0);
    let mut darker = 0usize;
    let mut lighter = 0usize;
    for row in 0..rows {
        for c in 0..cols {
            let Some((l, Some(_))) = cells.get(row * cols + c).copied() else { continue };
            if in_box(s_of(c), t_of(row)) {
                if l < bg_lum - far {
                    darker += 1;
                } else if l > bg_lum + far {
                    lighter += 1;
                }
            }
        }
    }
    let dark = darker >= lighter;
    if darker.max(lighter) < 4 {
        return None;
    }
    // Ink strength: how far from the paper, for each ink cell; the core is the strongest tenth.
    let mut strength: Vec<f32> = Vec::new();
    for row in 0..rows {
        for c in 0..cols {
            let Some((l, Some(_))) = cells.get(row * cols + c).copied() else { continue };
            let d = if dark { bg_lum - l } else { l - bg_lum };
            if in_box(s_of(c), t_of(row)) && d > far {
                strength.push(d);
            }
        }
    }
    strength.sort_by(f32::total_cmp);
    let core = strength.get(strength.len() * 9 / 10).copied().unwrap_or(far);
    let ink_dev = (core / 2.0).max(far * 0.75);
    let erase_dev = (3.0 * noise).max(0.12 * core).max(8.0);
    let is_ink = |l: f32| if dark { bg_lum - l > ink_dev } else { l - bg_lum > ink_dev };
    // The ink's colour: the strong half of the ink.
    let strong: Vec<usize> = cells
        .iter()
        .enumerate()
        .filter(|(i, (l, p))| p.is_some() && in_box(s_of(i % cols), t_of(i / cols)) && (if dark { bg_lum - l } else { l - bg_lum }) >= core * 0.75)
        .filter_map(|(_, (_, p))| *p)
        .collect();
    let ink = median_rgb(r, &strong).unwrap_or([0.0; 3]);

    // The profile: ink cells per row, over the box (rows a little above and below it too).
    let ink_at = |row: usize, c: usize| cells.get(row * cols + c).is_some_and(|(l, p)| p.is_some() && is_ink(*l));
    let rows_in: Vec<usize> = (0..rows).filter(|&row| (-0.15 * h..=1.15 * h).contains(&t_of(row))).collect();
    let cols_in: Vec<usize> = (0..cols).filter(|&c| (0.0..=line.len).contains(&s_of(c))).collect();
    let profile: Vec<(usize, usize)> = rows_in.iter().map(|&row| (row, cols_in.iter().filter(|&&c| ink_at(row, c)).count())).collect();
    let prefer = 0.42 * h;
    let (base_t, x_t, top_t, bottom_t) = bands(&profile, &t_of, step, prefer)?;

    // Stroke thickness: horizontal runs of ink in the middle of the x-height band, and vertical
    // runs in its columns (thin horizontal strokes show in serif faces).
    let (band_lo, band_hi) = (base_t + 0.25 * (x_t - base_t), x_t - 0.25 * (x_t - base_t));
    let mut runs: Vec<f32> = Vec::new();
    for &row in &rows_in {
        let t = t_of(row);
        if !(band_lo..=band_hi).contains(&t) {
            continue;
        }
        let mut run = 0usize;
        for &c in &cols_in {
            if ink_at(row, c) {
                run += 1;
            } else if run > 0 {
                runs.push(run as f32);
                run = 0;
            }
        }
    }
    let stroke = f64::from(median(&mut runs).unwrap_or(1.0)) * step;
    let mut vruns: Vec<f32> = Vec::new();
    let band_rows: Vec<usize> = rows_in.iter().copied().filter(|&row| (base_t..=x_t).contains(&t_of(row))).collect();
    for &c in &cols_in {
        let mut run = 0usize;
        let mut started = false;
        for &row in &band_rows {
            if ink_at(row, c) {
                run += 1;
            } else if run > 0 {
                // Runs that end at the band's edge may be stems seen end-on; inner ones are bars.
                if started {
                    vruns.push(run as f32);
                }
                run = 0;
                started = true;
            } else {
                started = true;
            }
        }
    }
    // A stem (a full-height vertical run) is not a horizontal bar.
    let band_h = ((x_t - base_t) / step).max(1.0) as f32;
    vruns.retain(|v| *v < band_h * 0.5);
    let stroke_v = if vruns.len() >= 12 { median(&mut vruns).map(|v| f64::from(v) * step) } else { None };

    // Each word's ink along the line, and its own baseline. A column has the word's ink when it
    // has ink in the core band (every letter does; neighbouring lines' ascenders and descenders
    // don't). Recognised boxes are approximate, so the ink found in the box grows outwards over
    // columns of ink and gaps narrower than a letter's spacing, up to half way to the next box.
    let core_rows: Vec<usize> = rows_in.iter().copied().filter(|&row| (base_t..=x_t).contains(&t_of(row))).collect();
    let inked_col = |c: usize| core_rows.iter().any(|&row| ink_at(row, c));
    let tol = (0.25 * (x_t - base_t)).max(step);
    let mut out_words = Vec::with_capacity(words.len());
    for (wi, &(ws0, ws1)) in words.iter().enumerate() {
        let wc: Vec<usize> = cols_in.iter().copied().filter(|&c| (ws0..=ws1).contains(&s_of(c))).collect();
        let inked: Vec<usize> = wc.iter().copied().filter(|&c| inked_col(c)).collect();
        let left_lim = wi.checked_sub(1).and_then(|p| words.get(p)).map_or(f64::NEG_INFINITY, |p| (p.1 + ws0) / 2.0);
        let right_lim = words.get(wi + 1).map_or(f64::INFINITY, |n| (ws1 + n.0) / 2.0);
        let grow = |from: usize, dir: i64| -> usize {
            let mut last = from;
            let mut c = from as i64;
            loop {
                c += dir;
                if c < 0 || c as usize >= cols {
                    break;
                }
                let cu = c as usize;
                let s = s_of(cu);
                if s < left_lim || s > right_lim || (s - s_of(last)).abs() > tol {
                    break;
                }
                if inked_col(cu) {
                    last = cu;
                }
            }
            last
        };
        let ink_s = match (inked.first(), inked.last()) {
            (Some(&a), Some(&b)) => Some((s_of(grow(a, -1)) - step / 2.0, s_of(grow(b, 1)) + step / 2.0)),
            _ => None,
        };
        let wp: Vec<(usize, usize)> = rows_in.iter().map(|&row| (row, wc.iter().filter(|&&c| ink_at(row, c)).count())).collect();
        let base = if wc.len() >= 3 { bands(&wp, &t_of, step, (base_t + x_t) / 2.0).map(|b| b.0) } else { None };
        out_words.push(WordInk { box_s: (ws0, ws1), ink_s, base_t: base });
    }
    Some(Measure { bg, bg_lum, noise, bg_raw, grain, ink, erase_dev, base_t, x_t, top_t, bottom_t, stroke, stroke_v, words: out_words })
}

/// From a profile (row, ink count) top to bottom: the baseline, the x-height, the top and the
/// bottom of the ink, as `t`. The profile may hold parts of the lines above and below (boxes are
/// generous, leading tight, a crooked scan's boxes tall): the line is the dense band (rows with at
/// least 40% of the peak) with the most ink near `prefer`, and its ascenders and descenders are
/// the ink joined to it, within reach of its height.
fn bands(profile: &[(usize, usize)], t_of: &impl Fn(usize) -> f64, step: f64, prefer: f64) -> Option<(f64, f64, f64, f64)> {
    let counts: Vec<f64> = profile.iter().map(|p| p.1 as f64).collect();
    let n = counts.len();
    // Smoothed over three rows.
    let smooth: Vec<f64> = (0..n)
        .map(|i| {
            let lo = i.saturating_sub(1);
            let hi = (i + 2).min(n);
            counts.get(lo..hi).map_or(0.0, |v| v.iter().sum::<f64>() / v.len().max(1) as f64)
        })
        .collect();
    let max = smooth.iter().copied().fold(0.0, f64::max);
    if max <= 0.0 {
        return None;
    }
    let row = |i: usize| profile.get(i).map(|p| p.0);
    // Dense runs (gaps of two rows joined), and the one that is this line.
    let dense = |i: usize| smooth.get(i).is_some_and(|v| *v >= 0.4 * max);
    let mut runs: Vec<(usize, usize, f64)> = Vec::new();
    for i in 0..n {
        if !dense(i) {
            continue;
        }
        match runs.last_mut() {
            Some(r) if i <= r.1 + 3 => {
                r.1 = i;
                r.2 += counts.get(i).copied().unwrap_or(0.0);
            }
            _ => runs.push((i, i, counts.get(i).copied().unwrap_or(0.0))),
        }
    }
    let span = (n as f64 * step).max(step);
    let score = |r: &(usize, usize, f64)| {
        let mid = (row(r.0).map_or(0.0, t_of) + row(r.1).map_or(0.0, t_of)) / 2.0;
        r.2 / (1.0 + (mid - prefer).abs() / (0.12 * span))
    };
    let &(first, last, _) = runs.iter().max_by(|a, b| score(a).total_cmp(&score(b)))?;
    let band = (last - first + 1) as f64;
    // Ink joined to the band: lit rows with gaps of at most a few rows, up to 0.9 of the band's
    // height above it (capitals, ascenders, accents) and 0.7 below (descenders).
    let lit = |i: usize| counts.get(i).is_some_and(|v| *v >= 1.0);
    let gap = (band * 0.12).ceil().max(2.0) as usize;
    let reach_up = (band * 0.9).ceil() as usize;
    let reach_down = (band * 0.7).ceil() as usize;
    let mut top = first;
    let mut i = first;
    while i > 0 && first - (i - 1) <= reach_up && top - (i - 1) <= gap + 1 {
        i -= 1;
        if lit(i) {
            top = i;
        }
    }
    let mut bottom = last;
    let mut i = last;
    while i + 1 < n && (i + 1) - last <= reach_down && (i + 1) - bottom <= gap + 1 {
        i += 1;
        if lit(i) {
            bottom = i;
        }
    }
    // Rows' t is their centre; the baseline is below the last dense row, the tops above.
    let base_t = t_of(row(last)?) - step / 2.0;
    let x_t = t_of(row(first)?) + step / 2.0;
    let top_t = t_of(row(top)?) + step / 2.0;
    let bottom_t = t_of(row(bottom)?) - step / 2.0;
    Some((base_t, x_t.max(base_t + step), top_t.max(x_t), bottom_t.min(base_t)))
}

fn mean_rgb(r: &Raster, px: &[usize]) -> [f32; 3] {
    if px.is_empty() {
        return [255.0; 3];
    }
    let mut s = [0f64; 3];
    for &p in px {
        let c = r.rgb(p);
        for k in 0..3 {
            s[k] += f64::from(c[k]);
        }
    }
    s.map(|v| (v / px.len() as f64) as f32)
}

fn median_rgb(r: &Raster, px: &[usize]) -> Option<[f32; 3]> {
    if px.is_empty() {
        return None;
    }
    let mut ch: [Vec<f32>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for &p in px {
        let c = r.rgb(p);
        for k in 0..3 {
            ch[k].push(c[k]);
        }
    }
    let [a, b, c] = &mut ch;
    Some([median(a)?, median(b)?, median(c)?])
}

/// The typical raw pixel of `px`: the per-channel median, or the most common value for palette
/// indexes and mask bits.
fn typical_raw(r: &Raster, px: &[usize]) -> Option<Vec<u8>> {
    if px.is_empty() {
        return None;
    }
    (0..r.n)
        .map(|c| {
            let mut hist = [0u32; 256];
            for &p in px {
                if let Some(v) = r.data.get(p * r.n + c) {
                    hist[usize::from(*v)] += 1;
                }
            }
            if r.continuous() {
                let half = px.len() as u32 / 2;
                let mut acc = 0u32;
                hist.iter().position(|h| {
                    acc += h;
                    acc > half
                })
            } else {
                hist.iter().enumerate().max_by_key(|(_, h)| **h).map(|(i, _)| i)
            }
            .map(|v| v as u8)
        })
        .collect()
}

/// What erasing changed: the pixel box (inclusive) and how many pixels were repainted.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Erased {
    pub bbox: Option<[usize; 4]>,
    pub pixels: usize,
}

/// Most pixels one erase may repaint (bounds the work on a huge region).
const MAX_ERASE: usize = 40_000_000;

/// Erase a word's ink: the region is `s ∈ lim`, `t ∈ t` of `frame`; the word's letters are the
/// pieces of ink there (connected off-paper pixels) that reach into `word` along the line and
/// either touch the line's core band (baseline to x-height) or lie wholly inside the region
/// (dots, accents, commas). Pieces cut by the region's top or bottom without touching the core
/// band belong to the lines above and below, and stay. The letters and the pixels next to them
/// are repainted from the paper around them.
pub(crate) fn erase(r: &mut Raster, frame: &Frame, word: (f64, f64), lim: (f64, f64), t: (f64, f64), m: &Measure, rng: &mut Rng) -> Erased {
    let s = lim;
    let corners = [frame.at(s.0, t.0), frame.at(s.1, t.0), frame.at(s.0, t.1), frame.at(s.1, t.1)];
    let lo = |k: usize| corners.iter().map(|c| c[k]).fold(f64::INFINITY, f64::min);
    let hi = |k: usize| corners.iter().map(|c| c[k]).fold(f64::NEG_INFINITY, f64::max);
    let clamp = |v: f64, max: usize| (v.floor().max(0.0) as usize).min(max.saturating_sub(1));
    if !(lo(0).is_finite() && hi(0).is_finite() && lo(1).is_finite() && hi(1).is_finite()) || r.w == 0 || r.h == 0 {
        return Erased::default();
    }
    if hi(0) < 0.0 || hi(1) < 0.0 || lo(0) >= r.w as f64 || lo(1) >= r.h as f64 {
        return Erased::default();
    }
    // The pixel box, with room for the dilation and the fill's neighbourhood.
    let grow = (m.stroke * 0.6).round().clamp(2.0, 6.0) as usize;
    let pad = grow + 3;
    let (x0, y0) = (clamp(lo(0), r.w).saturating_sub(pad), clamp(lo(1), r.h).saturating_sub(pad));
    let (x1, y1) = ((clamp(hi(0), r.w) + pad).min(r.w - 1), (clamp(hi(1), r.h) + pad).min(r.h - 1));
    let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
    if bw.saturating_mul(bh) > MAX_ERASE {
        return Erased::default();
    }
    // Indexes below are built from x0..=x1 and y0..=y1, so they are always inside the box.
    let idx = |x: usize, y: usize| (y - y0) * bw + (x - x0);
    let local = |x: usize, y: usize| frame.local([x as f64 + 0.5, y as f64 + 0.5]);
    let not_paper = |r: &Raster, x: usize, y: usize| (r.lum(y * r.w + x) - m.bg_lum).abs() > m.erase_dev;
    let mut region = vec![false; bw * bh];
    let mut seed = vec![false; bw * bh];
    for y in y0..=y1 {
        for x in x0..=x1 {
            if local(x, y).is_some_and(|(ps, pt)| (s.0..=s.1).contains(&ps) && (t.0..=t.1).contains(&pt)) {
                region[idx(x, y)] = true;
                seed[idx(x, y)] = not_paper(r, x, y);
            }
        }
    }
    // The pieces of ink (8-connected), each kept or erased whole.
    let edge = 1.5;
    let core = (m.base_t, m.x_t.max(m.base_t + 1.0));
    let mut chosen = vec![false; bw * bh];
    let mut seen = vec![false; bw * bh];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut piece: Vec<(usize, usize)> = Vec::new();
    for y in y0..=y1 {
        for x in x0..=x1 {
            if !seed[idx(x, y)] || seen[idx(x, y)] {
                continue;
            }
            seen[idx(x, y)] = true;
            stack.push((x, y));
            piece.clear();
            let (mut in_word, mut in_core, mut cut) = (false, false, false);
            while let Some((px, py)) = stack.pop() {
                piece.push((px, py));
                if let Some((ps, pt)) = local(px, py) {
                    in_word |= (word.0..=word.1).contains(&ps);
                    in_core |= (core.0..=core.1).contains(&pt);
                    cut |= pt <= t.0 + edge || pt >= t.1 - edge;
                }
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        let (nx, ny) = (px as i64 + dx, py as i64 + dy);
                        if nx < x0 as i64 || ny < y0 as i64 || nx > x1 as i64 || ny > y1 as i64 {
                            continue;
                        }
                        let i = idx(nx as usize, ny as usize);
                        if seed[i] && !seen[i] {
                            seen[i] = true;
                            stack.push((nx as usize, ny as usize));
                        }
                    }
                }
            }
            if in_word && (in_core || !cut) {
                for &(px, py) in &piece {
                    chosen[idx(px, py)] = true;
                }
            }
        }
    }
    // The letters' faint fringe (anti-aliasing, JPEG ringing) goes too: pixels a little off the
    // paper that join the chosen pieces, within a couple of stroke widths of them.
    let weak_dev = (3.0 * m.noise).max(3.0);
    let reach = (m.stroke * 3.0).ceil().clamp(3.0, 16.0) as usize;
    let mut mask = chosen;
    for _ in 0..reach {
        let prev = mask.clone();
        let mut changed = false;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let i = idx(x, y);
                if prev[i] || !region[i] || (r.lum(y * r.w + x) - m.bg_lum).abs() <= weak_dev {
                    continue;
                }
                let near = (-1i64..=1).any(|dy| {
                    (-1i64..=1).any(|dx| {
                        let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                        nx >= x0 as i64 && ny >= y0 as i64 && nx <= x1 as i64 && ny <= y1 as i64 && prev[idx(nx as usize, ny as usize)]
                    })
                });
                if near {
                    mask[i] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    for _ in 0..grow {
        let prev = mask.clone();
        for y in y0..=y1 {
            for x in x0..=x1 {
                let i = idx(x, y);
                if prev[i] || !region[i] {
                    continue;
                }
                let near = [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)].iter().any(|(dx, dy)| {
                    let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                    nx >= x0 as i64 && ny >= y0 as i64 && nx <= x1 as i64 && ny <= y1 as i64 && prev[idx(nx as usize, ny as usize)]
                });
                if near {
                    mask[i] = true;
                }
            }
        }
    }
    let total = mask.iter().filter(|v| **v).count();
    if total == 0 {
        return Erased::default();
    }
    // Known pixels a fill may draw on: not masked and paper (ink next to the region, such as a
    // neighbouring word or its fringe, must not bleed in).
    let mut known: Vec<bool> = (0..bw * bh).map(|i| !mask[i]).collect();
    for y in y0..=y1 {
        for x in x0..=x1 {
            let i = idx(x, y);
            if known[i] && (r.lum(y * r.w + x) - m.bg_lum).abs() > weak_dev {
                known[i] = false;
            }
        }
    }
    let n = r.n;
    let continuous = r.continuous();
    let max = f32::from(r.max());
    let mut left: Vec<(usize, usize)> = (y0..=y1).flat_map(|y| (x0..=x1).map(move |x| (x, y))).filter(|&(x, y)| mask[idx(x, y)]).collect();
    let mut bbox = [usize::MAX, usize::MAX, 0, 0];
    let mut painted = 0usize;
    // Onion peeling: each round fills the masked pixels that touch known paper.
    for _round in 0..(bw + bh) {
        if left.is_empty() {
            break;
        }
        let mut fills: Vec<(usize, usize, Vec<u8>)> = Vec::new();
        let mut rest = Vec::new();
        for &(x, y) in &left {
            let mut acc = vec![0f64; n];
            let mut weight = 0f64;
            let mut votes: Vec<(Vec<u8>, u32)> = Vec::new();
            for dy in -2i64..=2 {
                for dx in -2i64..=2 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                    if nx < x0 as i64 || ny < y0 as i64 || nx > x1 as i64 || ny > y1 as i64 || !known[idx(nx as usize, ny as usize)] {
                        continue;
                    }
                    let p = (ny as usize * r.w + nx as usize) * n;
                    let Some(px) = r.data.get(p..p + n) else { continue };
                    if continuous {
                        let wgt = 1.0 / (dx * dx + dy * dy) as f64;
                        for (a, v) in acc.iter_mut().zip(px) {
                            *a += f64::from(*v) * wgt;
                        }
                        weight += wgt;
                    } else if let Some(v) = votes.iter_mut().find(|v| v.0 == px) {
                        v.1 += 1;
                    } else {
                        votes.push((px.to_vec(), 1));
                    }
                }
            }
            let value = if continuous && weight > 0.0 {
                // Grain: the paper's variation around its median, from a random ring pixel.
                let g = if m.grain.is_empty() { None } else { m.grain.get((rng.next() % m.grain.len() as u64) as usize) };
                Some(
                    acc.iter()
                        .enumerate()
                        .map(|(c, a)| {
                            let mut base = (a / weight) as f32;
                            // On clean paper (no grain) what is nearly paper is paper: faint
                            // fringe values carried in from around the letters would otherwise
                            // leave a ghost of them.
                            let paper = f32::from(m.bg_raw.get(c).copied().unwrap_or(0));
                            if m.grain.is_empty() && (base - paper).abs() <= 3.0 * m.noise {
                                base = paper;
                            }
                            let d = g.and_then(|g| g.get(c)).copied().unwrap_or(0.0);
                            (base + d * 0.8).round().clamp(0.0, max) as u8
                        })
                        .collect(),
                )
            } else if !continuous {
                votes.into_iter().max_by_key(|v| v.1).map(|v| v.0)
            } else {
                None
            };
            match value {
                Some(v) => fills.push((x, y, v)),
                None => rest.push((x, y)),
            }
        }
        if fills.is_empty() {
            break;
        }
        for (x, y, v) in fills {
            let p = (y * r.w + x) * n;
            if let Some(dst) = r.data.get_mut(p..p + n) {
                dst.copy_from_slice(&v);
            }
            known[idx(x, y)] = true;
            painted += 1;
            bbox = [bbox[0].min(x), bbox[1].min(y), bbox[2].max(x), bbox[3].max(y)];
        }
        left = rest;
    }
    // Anything the peeling couldn't reach becomes plain paper.
    for (x, y) in left {
        let p = (y * r.w + x) * n;
        if let Some(dst) = r.data.get_mut(p..p + n)
            && m.bg_raw.len() == n
        {
            dst.copy_from_slice(&m.bg_raw);
            painted += 1;
            bbox = [bbox[0].min(x), bbox[1].min(y), bbox[2].max(x), bbox[3].max(y)];
        }
    }
    Erased { bbox: (painted > 0).then_some(bbox), pixels: painted }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::raster::{Codec, Model};

    /// A grey test raster: paper 230 with ±`grain` noise, black bars where `ink` says.
    fn raster(w: usize, h: usize, grain: u8, ink: impl Fn(usize, usize) -> bool) -> Raster {
        let mut rng = Rng::new(7);
        let data = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                if ink(x, y) { 20 } else { 230u8.saturating_sub((rng.next() % (u64::from(grain) * 2 + 1)) as u8).saturating_add(grain) }
            })
            .collect();
        Raster::for_tests(w, h, 1, 8, data, Model::Gray, Codec::Lossless)
    }

    #[test]
    fn frames_map_both_ways() {
        let f = Frame::of([10.0, 50.0], [110.0, 50.0], [10.0, 30.0]).unwrap();
        assert_eq!(f.at(0.0, 0.0), [10.0, 50.0]);
        assert_eq!(f.at(100.0, 20.0), [110.0, 30.0]);
        let (s, t) = f.local([60.0, 40.0]).unwrap();
        assert!((s - 50.0).abs() < 1e-9 && (t - 10.0).abs() < 1e-9);
        assert!(Frame::of([0.0; 2], [0.0; 2], [0.0, 1.0]).is_none());
    }

    #[test]
    fn a_line_is_measured_and_erased_leaving_the_paper() {
        // "Letters": stems 4 px wide from baseline y=60 up to y=30 (x-height 40), every 12 px,
        // and an "ascender" every 48 px up to y=24.
        let ink = |x: usize, y: usize| (20..300).contains(&x) && x % 12 < 4 && (y < 60 && (y >= 40 || (x % 48 < 4 && y >= 24)));
        let mut r = raster(340, 90, 3, ink);
        let before = r.data.clone();
        let line = Frame::of([16.0, 66.0], [304.0, 66.0], [16.0, 20.0]).unwrap();
        let m = measure(&r, &line, &[(0.0, 140.0), (150.0, 288.0)]).unwrap();
        assert!((m.bg_lum - 230.0).abs() < 4.0 && m.noise < 5.0, "{m:?}");
        assert!(m.ink[0] < 40.0);
        // Baseline at y=60 → t = 6; x-height y=40 → t = 26; top y=24 → t = 42.
        assert!((m.base_t - 6.0).abs() <= 1.0, "{}", m.base_t);
        assert!((m.top_t - 42.0).abs() <= 1.0, "{}", m.top_t);
        assert!((m.stroke - 4.0).abs() <= 0.5, "{}", m.stroke);
        assert_eq!(m.words.len(), 2);
        let w0 = m.words[0].ink_s.unwrap();
        assert!((w0.0 - 8.0).abs() <= 1.0, "{w0:?}");
        // Erase the first word only.
        let e = erase(&mut r, &line, w0, (w0.0 - 3.0, w0.1 + 3.0), (-4.0, 46.0), &m, &mut Rng::new(1));
        assert!(e.pixels > 0);
        let [x0, _, x1, _] = e.bbox.unwrap();
        assert!(x0 >= 20 && x1 <= 151, "{e:?}");
        for y in 0..90 {
            for x in 0..340 {
                let (a, b) = (before[y * 340 + x], r.data[y * 340 + x]);
                if x < 152 {
                    assert!(b > 200, "ink left at {x},{y}: {b}");
                } else {
                    assert_eq!(a, b, "changed outside the word at {x},{y}");
                }
            }
        }
        // The fill has grain: not one flat value.
        let filled: std::collections::HashSet<u8> = (40..60).map(|y| r.data[y * 340 + 25]).collect();
        assert!(filled.len() > 1);
    }

    #[test]
    fn a_bilevel_image_is_erased_with_its_paper_value() {
        let ink = |x: usize, y: usize| (10..50).contains(&x) && (10..30).contains(&y) && x % 6 < 2;
        let data: Vec<u8> = (0..60 * 40).map(|i| u8::from(!ink(i % 60, i / 60))).collect();
        let mut r = Raster::for_tests(60, 40, 1, 1, data, Model::Gray, Codec::Lossless);
        let line = Frame::of([5.0, 35.0], [55.0, 35.0], [5.0, 5.0]).unwrap();
        let m = measure(&r, &line, &[(0.0, 50.0)]).unwrap();
        assert_eq!(m.bg_raw, [1]);
        erase(&mut r, &line, (0.0, 50.0), (0.0, 50.0), (-5.0, 35.0), &m, &mut Rng::new(3));
        assert!(r.data.iter().all(|v| *v == 1));
    }
}
