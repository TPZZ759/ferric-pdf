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
    /// Pixels along `ax` per pixel along `ay` for the same length on the page: 1 for square
    /// pixels, 2 along the line of a 200 × 100 dpi fax. Lengths along the line that are read
    /// from heights across it (letter and word spacing from the x-height) are scaled by it.
    pub aspect: f64,
}

impl Frame {
    /// The frame of a box given by three corners (pixels): bottom-left, bottom-right, top-left.
    pub fn of(bl: [f64; 2], br: [f64; 2], tl: [f64; 2]) -> Option<Frame> {
        let along = [br[0] - bl[0], br[1] - bl[1]];
        let up = [tl[0] - bl[0], tl[1] - bl[1]];
        let (len, height) = (along[0].hypot(along[1]), up[0].hypot(up[1]));
        let ok = len.is_finite() && height.is_finite() && len > 0.5 && height > 0.5;
        ok.then(|| Frame { o: bl, ax: [along[0] / len, along[1] / len], ay: [up[0] / height, up[1] / height], len, height, aspect: 1.0 })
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
    /// The ink's colour; its raw samples (per channel: the median, or the most common value for
    /// palettes and masks) and their spread (robust standard deviation, raw units).
    pub ink: [f32; 3],
    pub ink_raw: Vec<f32>,
    pub ink_sd: Vec<f32>,
    /// How soft the letters' edges are: the Gaussian σ (pixels) that the 10–90% rise of their
    /// strokes' edges reads as, when enough clean edges were seen.
    pub blur: Option<f64>,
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
    /// How much wider the stems' ink is at their feet than across the x-height (median ratio),
    /// when the scan is fine enough to tell.
    pub serif_feet: Option<f64>,
    /// How far the letters' upright strokes lean from square to the baseline (the tangent of the
    /// angle, positive leaning forwards).
    pub slant: Option<f64>,
    /// The line's slope (`t` per `s`; non-zero on a crooked scan) and where along the line the
    /// heights across it are measured from: every height above (`base_t`, `x_t`, …) is `t'`,
    /// the height over the slope through `s_ref` ([`Measure::across`]).
    pub slope: f64,
    pub s_ref: f64,
    pub words: Vec<WordInk>,
}

impl Measure {
    /// The height across the line of frame point (`s`, `t`), over its slope: `t'`.
    pub fn across(&self, s: f64, t: f64) -> f64 {
        t - self.slope * (s - self.s_ref)
    }

    /// The frame `t` of height `t'` across the line at `s`.
    pub fn t_at(&self, s: f64, tp: f64) -> f64 {
        tp + self.slope * (s - self.s_ref)
    }

    /// The baseline as `t = a + b·s`.
    pub fn baseline(&self) -> (f64, f64) {
        (self.base_t - self.slope * self.s_ref, self.slope)
    }

    /// Whether the letters lean like an italic (more than about 7°).
    pub fn italic(&self) -> bool {
        self.slant.is_some_and(|s| s > 0.12)
    }

    /// Whether the face has serifs, weighing two pieces of evidence: feet on its stems (wider
    /// than [`SERIF_FEET`] times the stem) and the stroke contrast of a serif face (horizontals
    /// thinner than [`SERIF_CONTRAST`] of the verticals), the contrast counting four times as
    /// much per unit of its spread (it survives blur and low resolution better). Fitted on the
    /// corpus scans, whose source fonts are known: 88% of sans/serif lines right (86% leaving
    /// each scan out of the fit), against 74% for feet alone.
    pub fn serif(&self) -> bool {
        let feet = self.serif_feet.map_or(0.0, |f| 0.5 * (f - SERIF_FEET) / 0.4);
        let contrast = self.stroke_v.filter(|_| self.stroke > 0.0).map_or(0.0, |v| 2.0 * (SERIF_CONTRAST - v / self.stroke) / 0.15);
        feet + contrast > 0.0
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
    // The line's height in pixels along it (more than across it on oblong pixels).
    let aspect = if line.aspect.is_finite() { line.aspect.clamp(0.1, 10.0) } else { 1.0 };
    let h_along = h * aspect;
    let (pad_t, pad_s) = (0.35 * h, 0.5 * h_along);
    let area = (line.len + 2.0 * pad_s) * (h + 2.0 * pad_t);
    let step = (area / MAX_CELLS).sqrt().max(1.0);
    // Along the line the patch reaches [`ALIGN_REACH`] further, a whole number of cells, to find
    // letters the recognised boxes sit off ([`align_boxes`]); only the ink there is read.
    let extra = (ALIGN_REACH * h_along / step).ceil() * step;
    let (s0, s1, t0, t1) = (-pad_s - extra, line.len + pad_s + extra, -pad_t, h + pad_t);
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
    let in_ring =
        |s: f64, t: f64| (-pad_s..=line.len + pad_s).contains(&s) && (t > h + margin || t < -margin || s < -margin || s > line.len + margin);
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
    let (ink_raw, ink_sd) = raw_stats(r, &strong);
    // The ink's own grain is no more than the paper's (the scanner's noise): more spread among
    // the strong ink cells is the soft edges of strokes, not texture.
    let ink_sd: Vec<f32> = ink_sd.into_iter().map(|v| v.min(noise)).collect();

    // The line's slope (a crooked scan), from the ink in the box: the slope that lines the ink
    // up best along the line (the sharpest profile across it). Everything across the line is
    // then measured as `t'`, the height over that slope through the middle of the line.
    let ink_at = |row: usize, c: usize| cells.get(row * cols + c).is_some_and(|(l, p)| p.is_some() && is_ink(*l));
    let rows_in: Vec<usize> = (0..rows).filter(|&row| (-0.15 * h..=1.15 * h).contains(&t_of(row))).collect();
    let cols_in: Vec<usize> = (0..cols).filter(|&c| (0.0..=line.len).contains(&s_of(c))).collect();
    let s_ref = line.len / 2.0;
    let inked: Vec<(f64, f64)> =
        rows_in.iter().flat_map(|&row| cols_in.iter().filter(move |&&c| ink_at(row, c)).map(move |&c| (s_of(c) - s_ref, t_of(row)))).collect();
    let slope = fit_slope(&inked, step, line.len);
    let tp = |row: usize, c: usize| t_of(row) - slope * (s_of(c) - s_ref);
    // The profile across the line: ink cells per band of `t'` (top first).
    let reach = slope.abs() * line.len / 2.0;
    let (lo_t, hi_t) = (-0.15 * h - reach, 1.15 * h + reach);
    let bins = ((hi_t - lo_t) / step).ceil().max(1.0) as usize;
    let bin_t = |k: usize| hi_t - (k as f64 + 0.5) * step;
    let bin_of = |t: f64| -> Option<usize> {
        let k = ((hi_t - t) / step).floor();
        (k >= 0.0 && (k as usize) < bins).then_some(k as usize)
    };
    let profile_of = |cols: &[usize]| -> Vec<(usize, usize)> {
        let mut counts = vec![0usize; bins];
        for &row in &rows_in {
            for &c in cols {
                if ink_at(row, c)
                    && let Some(k) = bin_of(tp(row, c))
                    && let Some(n) = counts.get_mut(k)
                {
                    *n += 1;
                }
            }
        }
        counts.into_iter().enumerate().collect()
    };
    let profile = profile_of(&cols_in);
    let prefer = 0.42 * h;
    let (base_t, x_t, top_t, bottom_t) = bands(&profile, &bin_t, step, prefer)?;

    // Stroke thickness: horizontal runs of ink in the middle of the x-height band, and vertical
    // runs in its columns (thin horizontal strokes show in serif faces).
    let (band_lo, band_hi) = (base_t + 0.25 * (x_t - base_t), x_t - 0.25 * (x_t - base_t));
    let mut runs: Vec<f32> = Vec::new();
    for &row in &rows_in {
        let mut run = 0usize;
        for &c in &cols_in {
            if ink_at(row, c) && (band_lo..=band_hi).contains(&tp(row, c)) {
                run += 1;
            } else if run > 0 {
                runs.push(run as f32);
                run = 0;
            }
        }
    }
    let stroke = f64::from(median(&mut runs).unwrap_or(1.0)) * step;
    let mut vruns: Vec<f32> = Vec::new();
    for &c in &cols_in {
        let mut run = 0usize;
        let mut started = false;
        for &row in &rows_in {
            if !(base_t..=x_t).contains(&tp(row, c)) {
                continue;
            }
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

    // Slant: the shear (`s` per `t'`) that stands the strokes of the x-height band upright best,
    // then measured against the baseline in the image (the frame may be oblique and the line
    // crooked): the tangent of the lean, positive leaning forwards.
    let xh = x_t - base_t;
    let mid = base_t + 0.5 * xh;
    let band_ink: Vec<(f64, f64)> = rows_in
        .iter()
        .flat_map(|&row| cols_in.iter().map(move |&c| (row, c)))
        .filter(|&(row, c)| ink_at(row, c) && (base_t + 0.12 * xh..=x_t - 0.12 * xh).contains(&tp(row, c)))
        .map(|(row, c)| (s_of(c), tp(row, c) - mid))
        .collect();
    let shear = fit_shear(&band_ink, step, xh);
    let slant = shear.and_then(|k| {
        let e = [k * line.ax[0] + line.ay[0], k * line.ax[1] + line.ay[1]];
        let d = [line.ax[0] + slope * line.ay[0], line.ax[1] + slope * line.ay[1]];
        let dl = d[0].hypot(d[1]);
        if dl.is_nan() || dl <= 1e-9 {
            return None;
        }
        let d = [d[0] / dl, d[1] / dl];
        // "Up" across the baseline: `ay` without its part along it.
        let along = line.ay[0] * d[0] + line.ay[1] * d[1];
        let n = [line.ay[0] - along * d[0], line.ay[1] - along * d[1]];
        let nl = n[0].hypot(n[1]);
        let up = e[0] * n[0] / nl.max(1e-9) + e[1] * n[1] / nl.max(1e-9);
        (up > 1e-9 && nl > 1e-9).then(|| (e[0] * d[0] + e[1] * d[1]) / up)
    });

    // Serifs: where a stem crosses the middle of the x-height band, how much wider its ink is
    // just above the baseline (feet). Sans faces' stems end as wide as they are (or run into a
    // bowl); serif faces' end in feet two or three times as wide. The median over the stems;
    // too small a scan (x-height under 12 pixels) can't show feet.
    let row_at = |c: usize, t: f64| -> Option<usize> {
        let t = t + slope * (s_of(c) - s_ref);
        let r = ((t1 - t) / step - 0.5).round();
        (r >= 0.0 && (r as usize) < rows).then_some(r as usize)
    };
    let ink_tp = |c: usize, t: f64| row_at(c, t).is_some_and(|row| ink_at(row, c));
    let run_at = |c: usize, t: f64| -> usize {
        if !ink_tp(c, t) {
            return 0;
        }
        let mut n = 1usize;
        let mut k = c;
        while k > 0 && ink_tp(k - 1, t) {
            k -= 1;
            n += 1;
        }
        let mut k = c;
        while k + 1 < cols && ink_tp(k + 1, t) {
            k += 1;
            n += 1;
        }
        n
    };
    let mut feet: Vec<f32> = Vec::new();
    if xh / step >= 12.0 {
        let k = shear.unwrap_or(0.0);
        let stem_max = (2.2 * stroke / step).ceil() as usize;
        let mut c = cols_in.first().copied().unwrap_or(0);
        let last_col = cols_in.last().copied().unwrap_or(0);
        while c <= last_col {
            if !ink_tp(c, mid) {
                c += 1;
                continue;
            }
            let start = c;
            while c <= last_col && ink_tp(c, mid) {
                c += 1;
            }
            let width = c - start;
            if width == 0 || width > stem_max {
                continue;
            }
            let centre = start as f64 + width as f64 / 2.0;
            // The stem reaches down to the baseline (not an x-height bar or a hanging stroke).
            let at = |t: f64| (centre - k * (mid - t) / step).round().max(0.0) as usize;
            if !ink_tp(at(base_t + 0.25 * xh), base_t + 0.25 * xh) {
                continue;
            }
            let foot = (1..=4).map(|i| base_t + xh * 0.035 * f64::from(i)).map(|t| run_at(at(t), t)).max().unwrap_or(0);
            if foot > 0 {
                feet.push(foot as f32 / width as f32);
            }
        }
    }
    let serif_feet = if feet.len() >= 8 { median(&mut feet).map(f64::from) } else { None };

    // Each word's ink along the line, and its own baseline. A column has the word's ink when it
    // has ink in the core band (every letter does; neighbouring lines' ascenders and descenders
    // don't). Recognised boxes are approximate, so the ink found in the box grows outwards over
    // columns of ink and gaps narrower than a letter's spacing, up to half way to the next box.
    let inked_col = |c: usize| rows_in.iter().any(|&row| ink_at(row, c) && (base_t..=x_t).contains(&tp(row, c)));
    // Spacing along the line read from the x-height across it: in pixels along the line.
    let xh_along = (x_t - base_t) * aspect;
    let tol = (0.25 * xh_along).max(step);
    let inked_cols: Vec<bool> = (0..cols).map(inked_col).collect();
    let words = &align_boxes(words, &inked_cols, &s_of, step, ALIGN_REACH * h_along);
    let mut out_words = Vec::with_capacity(words.len());
    for (wi, &(ws0, ws1)) in words.iter().enumerate() {
        let wc: Vec<usize> = (0..cols).filter(|&c| (ws0..=ws1).contains(&s_of(c))).collect();
        let mut inked: Vec<usize> = wc.iter().copied().filter(|&c| inked_cols.get(c).copied().unwrap_or(false)).collect();
        // A recognised box often reaches over the last letter of the word before or the first
        // of the word after: ink at the box's ends cut off by a word space (wider than half
        // the x-height), and narrower than the rest, belongs to the neighbour.
        let space = 0.45 * xh_along / step;
        let gaps: Vec<usize> = inked.windows(2).enumerate().filter(|(_, w)| (w[1] - w[0]) as f64 > space).map(|(i, _)| i).collect();
        let width = |v: &[usize]| v.first().zip(v.last()).map_or(0, |(a, b)| b - a + 1);
        if let Some(&g) = gaps.first() {
            let (head, rest) = inked.split_at(g + 1);
            if width(head) * 2 < width(rest) {
                inked = rest.to_vec();
            }
        }
        let gaps: Vec<usize> = inked.windows(2).enumerate().filter(|(_, w)| (w[1] - w[0]) as f64 > space).map(|(i, _)| i).collect();
        if let Some(&g) = gaps.last() {
            let (rest, tail) = inked.split_at(g + 1);
            if width(tail) * 2 < width(rest) {
                inked = rest.to_vec();
            }
        }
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
                if inked_cols.get(cu).copied().unwrap_or(false) {
                    last = cu;
                }
            }
            last
        };
        let ink_s = match (inked.first(), inked.last()) {
            (Some(&a), Some(&b)) => Some((s_of(grow(a, -1)) - step / 2.0, s_of(grow(b, 1)) + step / 2.0)),
            _ => None,
        };
        let base = if wc.len() >= 3 { bands(&profile_of(&wc), &bin_t, step, (base_t + x_t) / 2.0).map(|b| b.0) } else { None };
        out_words.push(WordInk { box_s: (ws0, ws1), ink_s, base_t: base });
    }
    let ink_lum = 0.299 * ink[0] + 0.587 * ink[1] + 0.114 * ink[2];
    let blur = edge_blur(r, line, (slope, s_ref), (base_t + 0.3 * (x_t - base_t), x_t - 0.3 * (x_t - base_t)), bg_lum, ink_lum);
    Some(Measure {
        bg,
        bg_lum,
        noise,
        bg_raw,
        grain,
        ink,
        ink_raw,
        ink_sd,
        blur,
        erase_dev,
        base_t,
        x_t,
        top_t,
        bottom_t,
        stroke,
        stroke_v,
        serif_feet,
        slant,
        slope,
        s_ref,
        words: out_words,
    })
}

/// How far (in line heights) recognised boxes may sit off their letters along the line and still
/// be found ([`align_boxes`]).
const ALIGN_REACH: f64 = 0.7;
/// The stretches of the boxes tried ([`align_boxes`]): a text layer set in other metrics than the
/// scan's letters.
const ALIGN_STRETCH: [f64; 7] = [0.94, 0.96, 0.98, 1.0, 1.02, 1.04, 1.06];

/// Where the recognised words' boxes (`s` ranges along the line) match the letters best: the
/// shift (up to `reach`) and stretch (about the first box's start, [`ALIGN_STRETCH`]) that puts
/// the most inked columns (`inked`, cell `c` at `s_of(c)`) inside the boxes and the fewest in the
/// gaps between them. A text layer written for another rendering of the page, or shifted, sits
/// off the letters; erasing and redrawing where it says would cut words in two. The boxes stay as
/// they are unless another fit is clearly better (by a tenth of the line's inked columns and at
/// least three).
pub(crate) fn align_boxes(words: &[(f64, f64)], inked: &[bool], s_of: &dyn Fn(usize) -> f64, step: f64, reach: f64) -> Vec<(f64, f64)> {
    let boxes: Vec<(f64, f64)> = words.iter().copied().filter(|w| w.1 > w.0).collect();
    let (Some(first), Some(last)) = (boxes.first().map(|b| b.0), boxes.iter().map(|b| b.1).reduce(f64::max)) else { return words.to_vec() };
    if boxes.windows(2).any(|w| w[1].0 < w[0].0) || !(reach.is_finite() && reach > 0.0 && step > 0.0) {
        return words.to_vec();
    }
    // +1 for an inked column inside a box, -1 inside a gap between boxes, 0 outside the line.
    let weight = |s: f64| -> i64 {
        if s < first || s > last {
            return 0;
        }
        let i = boxes.partition_point(|b| b.0 <= s);
        match i.checked_sub(1).and_then(|j| boxes.get(j)) {
            Some(b) if s <= b.1 => 1,
            _ => -1,
        }
    };
    let ink: Vec<f64> = inked.iter().enumerate().filter(|(_, v)| **v).map(|(c, _)| s_of(c)).collect();
    let score = |k: f64, d: f64| -> i64 { ink.iter().map(|&s| weight(first + (s - d - first) / k)).sum() };
    let here = score(1.0, 0.0);
    let line_ink = ink.iter().filter(|s| (first..=last).contains(*s)).count() as i64;
    let shift = step.max(reach / 24.0);
    let n = (reach / shift).floor() as i64;
    let mut best = (here, 1.0, 0.0);
    for &k in &ALIGN_STRETCH {
        for i in -n..=n {
            let d = i as f64 * shift;
            let v = score(k, d);
            if v > best.0 {
                best = (v, k, d);
            }
        }
    }
    let (v, k, d) = best;
    if v - here < (line_ink / 10).max(3) {
        return words.to_vec();
    }
    words.iter().map(|&(a, b)| if b > a { (first + (a - first) * k + d, first + (b - first) * k + d) } else { (a, b) }).collect()
}

/// Where a line's letters were (frame pixels), for a line whose ink is no longer in the scan
/// ([`blank`]): the baseline (`t` at `s_ref`, and its slope), x-height, top and bottom of the
/// letters, stroke, blur and lean, and the ink's colour (RGB 0–255).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Known {
    pub base_t: f64,
    pub slope: f64,
    pub s_ref: f64,
    pub x_t: f64,
    pub top_t: f64,
    pub bottom_t: f64,
    pub stroke: f64,
    pub blur: Option<f64>,
    pub slant: f64,
    pub ink: [f32; 3],
}

/// Most image pixels looked at for the ink's raw value.
const INK_SAMPLES: usize = 40_000;

/// A line measured from what is `known` of it, its letters having been drawn over the scan
/// (and erased from it) by an earlier edit: the paper is read from the patch, the ink's raw
/// value from the image's pixels nearest its colour (else from the colour itself), the rest is
/// `known`.
/// Each word's ink is its box.
pub(crate) fn blank(r: &Raster, line: &Frame, words: &[(f64, f64)], known: &Known) -> Option<Measure> {
    let h = line.height;
    let (s0, s1, t0, t1) = (-0.2 * h, line.len + 0.2 * h, -0.2 * h, 1.2 * h);
    let area = (s1 - s0) * (t1 - t0);
    if !area.is_finite() || area <= 0.0 {
        return None;
    }
    let step = (area / MAX_CELLS).sqrt().max(1.0);
    let (cols, rows) = (((s1 - s0) / step).ceil() as usize, ((t1 - t0) / step).ceil() as usize);
    let mut px: Vec<(f32, usize)> = Vec::new();
    for row in 0..rows {
        for c in 0..cols {
            let p = line.at(s0 + (c as f64 + 0.5) * step, t1 - (row as f64 + 0.5) * step);
            if let Some(i) = pixel_at(r, p) {
                px.push((r.lum(i), i));
            }
        }
    }
    if px.len() < 8 {
        return None;
    }
    let mut ls: Vec<f32> = px.iter().map(|x| x.0).collect();
    let bg_lum = median(&mut ls)?;
    let mut dev: Vec<f32> = px.iter().map(|x| (x.0 - bg_lum).abs()).collect();
    let noise = (median(&mut dev)? * 1.4826).max(1.0);
    let paper: Vec<usize> = px.iter().filter(|x| (x.0 - bg_lum).abs() <= 3.0 * noise).map(|x| x.1).collect();
    let bg_raw = typical_raw(r, &paper)?;
    let bg = mean_rgb(r, &paper);
    let mut grain: Vec<Vec<f32>> = Vec::new();
    if noise >= 2.0 {
        let every = (paper.len() / 2048).max(1);
        let samples: Vec<&[u8]> = paper.iter().step_by(every).filter_map(|&p| r.data.get(p * r.n..(p + 1) * r.n)).collect();
        let mean: Vec<f32> =
            (0..r.n).map(|c| samples.iter().map(|s| f32::from(s.get(c).copied().unwrap_or(0))).sum::<f32>() / samples.len().max(1) as f32).collect();
        grain = samples.iter().map(|s| s.iter().zip(&mean).map(|(v, m)| f32::from(*v) - m).collect()).collect();
    }
    // The ink's raw samples: pixels of the image near its colour, else its darkest.
    let total = r.w.saturating_mul(r.h);
    let every = (total / INK_SAMPLES).max(1);
    let near: Vec<usize> = (0..total)
        .step_by(every)
        .filter(|&p| {
            let c = r.rgb(p);
            (0..3).all(|k| (c[k] - known.ink[k]).abs() <= 24.0)
        })
        .collect();
    let (ink_raw, ink_sd) = if near.len() >= 8 {
        let (raw, sd) = raw_stats(r, &near);
        (raw, sd.into_iter().map(|v| v.min(noise)).collect())
    } else {
        (r.raw_for(known.ink).into_iter().map(f32::from).collect(), vec![0.0; r.n])
    };
    let core = (bg_lum - (0.299 * known.ink[0] + 0.587 * known.ink[1] + 0.114 * known.ink[2])).abs();
    Some(Measure {
        bg,
        bg_lum,
        noise,
        bg_raw,
        grain,
        ink: known.ink,
        ink_raw,
        ink_sd,
        blur: known.blur,
        erase_dev: (3.0 * noise).max(0.12 * core).max(8.0),
        base_t: known.base_t,
        x_t: known.x_t,
        top_t: known.top_t,
        bottom_t: known.bottom_t,
        stroke: known.stroke,
        stroke_v: None,
        serif_feet: None,
        slant: Some(known.slant),
        slope: known.slope,
        s_ref: known.s_ref,
        words: words.iter().map(|&(a, b)| WordInk { box_s: (a, b), ink_s: (b > a).then_some((a, b)), base_t: None }).collect(),
    })
}

/// Per channel, the typical raw sample of `px` ([`typical_raw`]) and its spread (1.4826 × the
/// median absolute deviation; none for palettes and masks).
fn raw_stats(r: &Raster, px: &[usize]) -> (Vec<f32>, Vec<f32>) {
    let typical: Vec<f32> = typical_raw(r, px).map(|v| v.into_iter().map(f32::from).collect()).unwrap_or_else(|| vec![0.0; r.n]);
    if !r.continuous() || px.is_empty() {
        return (typical, vec![0.0; r.n]);
    }
    let sd = (0..r.n)
        .map(|c| {
            let t = typical.get(c).copied().unwrap_or(0.0);
            let mut dev: Vec<f32> = px.iter().filter_map(|&p| r.data.get(p * r.n + c)).map(|v| (f32::from(*v) - t).abs()).collect();
            median(&mut dev).unwrap_or(0.0) * 1.4826
        })
        .collect();
    (typical, sd)
}

/// Lightness at a fractional pixel position (bilinear); `None` off the image.
pub(crate) fn lum_at(r: &Raster, p: [f64; 2]) -> Option<f32> {
    let (x, y) = (p[0] - 0.5, p[1] - 0.5);
    let (fx, fy) = (x.floor(), y.floor());
    if !(fx >= 0.0 && fy >= 0.0 && fx + 1.0 < r.w as f64 && fy + 1.0 < r.h as f64) {
        return None;
    }
    let (ix, iy) = (fx as usize, fy as usize);
    let (ax, ay) = ((x - fx) as f32, (y - fy) as f32);
    let l = |dx: usize, dy: usize| r.lum((iy + dy) * r.w + ix + dx);
    Some((l(0, 0) * (1.0 - ax) + l(1, 0) * ax) * (1.0 - ay) + (l(0, 1) * (1.0 - ax) + l(1, 1) * ax) * ay)
}

/// Fewest stroke edges a blur is read from.
const MIN_EDGES: usize = 8;

/// How soft a line's letter edges are: along rows of its x-height band (`band`, `t`), each place
/// where the profile crosses half way between the paper and the ink is an edge; where it rises
/// from 10% to 90% within a few pixels (a stroke wide enough to reach full ink), that rise is the
/// edge's width. The median width over the edges, as the σ of a Gaussian blurring a step
/// (10–90% rise = 2.563 σ).
pub(crate) fn edge_blur(r: &Raster, line: &Frame, (slope, s_ref): (f64, f64), band: (f64, f64), bg_lum: f32, ink_lum: f32) -> Option<f64> {
    let contrast = bg_lum - ink_lum;
    if contrast.abs() < 20.0 || line.len.is_nan() || line.len <= 4.0 {
        return None;
    }
    let step = 0.25;
    let n = (line.len / step).ceil() as usize;
    if n > 400_000 {
        return None;
    }
    let mut widths: Vec<f32> = Vec::new();
    for k in 0..5 {
        let t = band.0 + (band.1 - band.0) * (k as f64 + 0.5) / 5.0;
        // The profile as "inkiness": 0 paper, 1 ink.
        let prof: Vec<f32> = (0..n)
            .map(|i| {
                let s = i as f64 * step;
                lum_at(r, line.at(s, t + slope * (s - s_ref))).map_or(f32::NAN, |l| (bg_lum - l) / contrast)
            })
            .collect();
        let reach = (6.0 / step) as usize;
        let mut i = 1usize;
        while i < prof.len() {
            let (Some(&a), Some(&b)) = (prof.get(i - 1), prof.get(i)) else { break };
            if a.is_nan() || b.is_nan() || (a < 0.5) == (b < 0.5) {
                i += 1;
                continue;
            }
            // Walk to the paper side (below 10%) and the ink side (above 90%).
            let rising = b >= 0.5;
            let (paper_dir, ink_dir): (i64, i64) = if rising { (-1, 1) } else { (1, -1) };
            let find = |from: usize, dir: i64, level: f32, above: bool| -> Option<f64> {
                let mut j = from as i64;
                for _ in 0..reach {
                    let next = j + dir;
                    let (Some(&v0), Some(&v1)) = (prof.get(j as usize), prof.get(usize::try_from(next).ok()?)) else { return None };
                    if v1.is_nan() {
                        return None;
                    }
                    if (above && v1 >= level) || (!above && v1 <= level) {
                        // Interpolated crossing between j and next.
                        let f = if (v1 - v0).abs() > 1e-6 { (level - v0) / (v1 - v0) } else { 0.0 };
                        return Some((j as f64 + dir as f64 * f64::from(f.clamp(0.0, 1.0))) * step);
                    }
                    j = next;
                }
                None
            };
            let (pi, ii) = if rising { (i - 1, i) } else { (i, i - 1) };
            if let (Some(p10), Some(p90)) = (find(pi, paper_dir, 0.1, false), find(ii, ink_dir, 0.9, true)) {
                widths.push((p90 - p10).abs() as f32);
            }
            i += 1;
        }
    }
    if widths.len() < MIN_EDGES {
        return None;
    }
    median(&mut widths).map(|w| f64::from(w) / 2.563)
}

/// The slope (`t` per `s`, within about ±7°) that lines up `ink` (cells as (`s`, `t`), `s` from
/// the middle of the line) best: the one whose profile across the line, in bins of `step`, has
/// the largest sum of squares. A slope that barely beats level (or under 0.1°) is level, and so
/// is a line too short to tell a slope from its letters' shapes.
fn fit_slope(ink: &[(f64, f64)], step: f64, len: f64) -> f64 {
    if ink.len() < 16 || step.is_nan() || step <= 0.0 || len < 40.0 * step.max(1.0) {
        return 0.0;
    }
    let score = |b: f64| -> f64 {
        let mut bins: std::collections::HashMap<i64, f64> = std::collections::HashMap::new();
        for &(s, t) in ink {
            *bins.entry(((t - b * s) / step).floor() as i64).or_insert(0.0) += 1.0;
        }
        bins.values().map(|c| c * c).sum()
    };
    let level = score(0.0);
    let mut best = (0.0, level);
    for k in -48i32..=48 {
        let b = f64::from(k) * 0.0025;
        let sc = score(b);
        if sc > best.1 {
            best = (b, sc);
        }
    }
    let coarse = best.0;
    for k in -5i32..=5 {
        let b = coarse + f64::from(k) * 0.0005;
        let sc = score(b);
        if sc > best.1 {
            best = (b, sc);
        }
    }
    if best.1 < level * 1.03 || best.0.abs() < 0.0017 { 0.0 } else { best.0 }
}

/// Feet this much wider than their stems (median) speak for serifs.
const SERIF_FEET: f64 = 1.6;
/// Horizontal strokes thinner than this share of the vertical ones speak for serifs.
const SERIF_CONTRAST: f64 = 0.7;

/// The shear `k` (`s` per `t`, about -22° to +27°) that stands `ink` (cells as (`s`, `t`), `t`
/// from the middle of the band) upright best: the sharpest profile along the line of
/// `s - k·t`. `None` with too little ink or a band too short to show a lean.
fn fit_shear(ink: &[(f64, f64)], step: f64, band: f64) -> Option<f64> {
    if ink.len() < 64 || step.is_nan() || step <= 0.0 || band / step < 6.0 {
        return None;
    }
    let score = |k: f64| -> f64 {
        let mut bins: std::collections::HashMap<i64, f64> = std::collections::HashMap::new();
        for &(s, t) in ink {
            *bins.entry(((s - k * t) / step).floor() as i64).or_insert(0.0) += 1.0;
        }
        bins.values().map(|c| c * c).sum()
    };
    let mut best = (0.0, score(0.0));
    for i in -40i32..=50 {
        let k = f64::from(i) * 0.01;
        let sc = score(k);
        if sc > best.1 {
            best = (k, sc);
        }
    }
    let coarse = best.0;
    for i in -5i32..=5 {
        let k = coarse + f64::from(i) * 0.002;
        let sc = score(k);
        if sc > best.1 {
            best = (k, sc);
        }
    }
    Some(best.0)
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
/// (dots, accents, commas), and the pieces touching the core band that lie between the region's
/// ends (between the neighbours). Pieces cut by the region's top or bottom without touching the core
/// band belong to the lines above and below, and stay. The letters and the pixels next to them
/// are repainted from the paper around them.
pub(crate) fn erase(r: &mut Raster, frame: &Frame, word: (f64, f64), lim: (f64, f64), t: (f64, f64), m: &Measure, rng: &mut Rng) -> Erased {
    match ink_mask(r, frame, word, lim, t, m) {
        Some(mask) => fill(r, &mask, m, rng),
        None => Erased::default(),
    }
}

/// The pixels a word's letters cover (see [`erase`]): a box of the picture (inclusive corner
/// `x0`, `y0`, `bw × bh` pixels) and which of its pixels are the letters, their fringe and a
/// little paper around them.
pub(crate) struct InkMask {
    pub x0: usize,
    pub y0: usize,
    pub bw: usize,
    pub bh: usize,
    pub mask: Vec<bool>,
}

/// The letters [`erase`] takes off: their mask, or `None` when there are none.
pub(crate) fn ink_mask(r: &Raster, frame: &Frame, word: (f64, f64), lim: (f64, f64), t: (f64, f64), m: &Measure) -> Option<InkMask> {
    let s = lim;
    let corners = [(s.0, t.0), (s.1, t.0), (s.0, t.1), (s.1, t.1)].map(|(a, b)| frame.at(a, m.t_at(a, b)));
    let lo = |k: usize| corners.iter().map(|c| c[k]).fold(f64::INFINITY, f64::min);
    let hi = |k: usize| corners.iter().map(|c| c[k]).fold(f64::NEG_INFINITY, f64::max);
    let clamp = |v: f64, max: usize| (v.floor().max(0.0) as usize).min(max.saturating_sub(1));
    if !(lo(0).is_finite() && hi(0).is_finite() && lo(1).is_finite() && hi(1).is_finite()) || r.w == 0 || r.h == 0 {
        return None;
    }
    if hi(0) < 0.0 || hi(1) < 0.0 || lo(0) >= r.w as f64 || lo(1) >= r.h as f64 {
        return None;
    }
    // The pixel box, with room for the dilation and the fill's neighbourhood.
    let grow = (m.stroke * 0.6).round().clamp(2.0, 6.0) as usize;
    let pad = grow + 3;
    let (x0, y0) = (clamp(lo(0), r.w).saturating_sub(pad), clamp(lo(1), r.h).saturating_sub(pad));
    let (x1, y1) = ((clamp(hi(0), r.w) + pad).min(r.w - 1), (clamp(hi(1), r.h) + pad).min(r.h - 1));
    let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
    if bw.saturating_mul(bh) > MAX_ERASE {
        return None;
    }
    // Indexes below are built from x0..=x1 and y0..=y1, so they are always inside the box.
    let idx = |x: usize, y: usize| (y - y0) * bw + (x - x0);
    let local = |x: usize, y: usize| frame.local([x as f64 + 0.5, y as f64 + 0.5]);
    let not_paper = |r: &Raster, x: usize, y: usize| (r.lum(y * r.w + x) - m.bg_lum).abs() > m.erase_dev;
    let mut region = vec![false; bw * bh];
    let mut seed = vec![false; bw * bh];
    for y in y0..=y1 {
        for x in x0..=x1 {
            if local(x, y).is_some_and(|(ps, pt)| (s.0..=s.1).contains(&ps) && (t.0..=t.1).contains(&m.across(ps, pt))) {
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
            let (mut in_word, mut in_core, mut cut, mut ends) = (false, false, false, false);
            while let Some((px, py)) = stack.pop() {
                piece.push((px, py));
                if let Some((ps, pt)) = local(px, py) {
                    let pt = m.across(ps, pt);
                    in_word |= (word.0..=word.1).contains(&ps);
                    in_core |= (core.0..=core.1).contains(&pt);
                    cut |= pt <= t.0 + edge || pt >= t.1 - edge;
                    ends |= ps <= s.0 + edge || ps >= s.1 - edge;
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
            // A piece on the line's letters wholly between the neighbours (the region's ends) is
            // the word's too, though it lies past the ink found for it: a letter broken off by
            // noise or blur, or one the recognised box stops short of.
            if in_word && (in_core || !cut) || in_core && !cut && !ends {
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
    mask.iter().any(|v| *v).then_some(InkMask { x0, y0, bw, bh, mask })
}

/// Repaint the pixels of `mask` from the paper around them (with its grain).
pub(crate) fn fill(r: &mut Raster, mask: &InkMask, m: &Measure, rng: &mut Rng) -> Erased {
    let InkMask { x0, y0, bw, bh, .. } = *mask;
    let mask = &mask.mask;
    if bw == 0 || bh == 0 || mask.len() != bw * bh || x0 + bw > r.w || y0 + bh > r.h {
        return Erased::default();
    }
    let (x1, y1) = (x0 + bw - 1, y0 + bh - 1);
    let idx = |x: usize, y: usize| (y - y0) * bw + (x - x0);
    let weak_dev = (3.0 * m.noise).max(3.0);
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

/// Move the letters of `mask` by `shift` (whole pixels across and down, so every pixel keeps its
/// value): copied, repainted from the paper where they were ([`fill`]), and pasted at the new
/// place, the little paper around them included.
pub(crate) fn move_ink(r: &mut Raster, mask: &InkMask, shift: (i64, i64), m: &Measure, rng: &mut Rng) -> Erased {
    let n = r.n;
    let bw = mask.bw.max(1);
    let copy: Vec<(usize, usize, Vec<u8>)> = mask
        .mask
        .iter()
        .enumerate()
        .filter(|(_, v)| **v)
        .filter_map(|(i, _)| {
            let (x, y) = (mask.x0 + i % bw, mask.y0 + i / bw);
            let p = (y * r.w + x) * n;
            Some((x, y, r.data.get(p..p + n)?.to_vec()))
        })
        .collect();
    let mut erased = fill(r, mask, m, rng);
    let mut bbox = erased.bbox.unwrap_or([usize::MAX, usize::MAX, 0, 0]);
    for (x, y, v) in copy {
        let (nx, ny) = (x as i64 + shift.0, y as i64 + shift.1);
        if nx < 0 || ny < 0 || nx >= r.w as i64 || ny >= r.h as i64 {
            continue;
        }
        let (nx, ny) = (nx as usize, ny as usize);
        let p = (ny * r.w + nx) * n;
        if let Some(dst) = r.data.get_mut(p..p + n) {
            dst.copy_from_slice(&v);
            erased.pixels += 1;
            bbox = [bbox[0].min(nx), bbox[1].min(ny), bbox[2].max(nx), bbox[3].max(ny)];
        }
    }
    erased.bbox = (erased.pixels > 0).then_some(bbox);
    erased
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
