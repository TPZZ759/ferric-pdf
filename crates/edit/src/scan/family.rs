//! Which face a scan's letters are set in, beyond serif or sans: a few recognised words of the
//! line are compared with the same words drawn in each look-alike family ([`CANDIDATES`]).
//!
//! Two things are compared. The words' *proportions*: how wide their ink is for the height of
//! the line's small letters, against what each face's advances and x-height predict (Calibri is
//! narrow, Verdana and Courier wide), and how steady that ratio is from word to word (a
//! fixed-pitch face's words are as wide as their letter count says, whatever the letters). Then
//! their *shapes*: the words drawn in a face, at the line's x-height, stretched to the ink's
//! width and softened like the scan, correlated with the scan's own pixels (normalised, over a
//! few cells of shift). The cost is bounded: at most [`MAX_RENDERED`] faces are drawn, over at
//! most [`MAX_GLYPHS`] letters.

use pdfcraft_content::Matrix;
use pdfcraft_fonts::faces::{Face, GlyphPath};

use super::ink::{self, InkLook, Placed};
use super::look::{Frame, Measure, lum_at};
use super::raster::Raster;

/// What kind of face a family is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Sans,
    Serif,
    Mono,
}

/// The families a scan's text is matched against, by the base font name whose installed face or
/// look-alike draws it (Arimo for Arial, Carlito for Calibri, DejaVu Sans for Verdana, Fira Sans
/// for Trebuchet, Selawik for Segoe UI, Comic Neue for Comic Sans, Tinos, Gelasio, Caladea,
/// Cousine and Inconsolata).
pub(crate) const CANDIDATES: &[(&str, Kind)] = &[
    ("Arial", Kind::Sans),
    ("Calibri", Kind::Sans),
    ("Verdana", Kind::Sans),
    ("Trebuchet MS", Kind::Sans),
    ("Segoe UI", Kind::Sans),
    ("Comic Sans MS", Kind::Sans),
    ("Times New Roman", Kind::Serif),
    ("Georgia", Kind::Serif),
    ("Cambria", Kind::Serif),
    ("Courier New", Kind::Mono),
    ("Consolas", Kind::Mono),
];

/// Most faces drawn and compared per line.
pub(crate) const MAX_RENDERED: usize = 6;
/// Most letters drawn per face.
pub(crate) const MAX_GLYPHS: usize = 10;
/// Cells per x-height in the comparison canvas.
const CELLS_XH: f64 = 16.0;
/// Canvas rows above and below the baseline (in cells), and columns of margin.
const ROWS_UP: usize = 26;
const ROWS_DOWN: usize = 10;
const PAD: usize = 4;
/// The heights a face is drawn at, over the measured x-height.
const TALL: [f64; 5] = [0.84, 0.92, 1.0, 1.08, 1.16];
/// Most canvas columns per word.
const MAX_COLS: usize = 600;

/// One word of the line: its text and where its ink is along the line (frame pixels).
pub(crate) struct LineWord {
    pub text: String,
    pub ink: (f64, f64),
}

/// How well one family matches a line.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Scored {
    pub name: &'static str,
    pub kind: Kind,
    /// The words' ink width over the face's prediction: the median of the log ratio, and its
    /// spread (median absolute deviation) over the words.
    pub width: f64,
    pub spread: f64,
    /// The words' shapes against the face's (mean normalised correlation), when drawn.
    pub shape: Option<f64>,
    /// The same letter by letter (mean over the letters, each shifted on its own).
    pub letters: Option<f64>,
    /// How much the face had to be stretched along the line to the ink's width, at the height
    /// its shape fits best (log; 0 for a face of the scan's proportions).
    pub stretch: Option<f64>,
    pub score: f64,
}

/// Pixels along a line's frame per pixel across it for the same length on the page.
fn aspect(frame: &Frame) -> f64 {
    if frame.aspect.is_finite() && frame.aspect > 0.0 { frame.aspect } else { 1.0 }
}

/// The face's x-height (em): the top of its `x`.
pub(crate) fn x_height(face: &Face) -> f64 {
    face.glyph('x').map(|g| g.bbox[3] / 1000.0).filter(|v| *v > 0.2 && *v < 1.0).unwrap_or(0.5)
}

/// The width of `text`'s ink in `face` (em), from its first letter's left edge to its last's
/// right; `None` when the face lacks a letter.
fn ink_width(face: &Face, text: &str) -> Option<f64> {
    let glyphs: Vec<GlyphPath> = text.chars().map(|c| face.glyph(c)).collect::<Option<_>>()?;
    let first = glyphs.first()?;
    let last = glyphs.last()?;
    let total: f64 = glyphs.iter().map(|g| g.advance).sum();
    let w = total - first.bbox[0] / 1000.0 - (last.advance - last.bbox[2] / 1000.0);
    (w.is_finite() && w > 0.0).then_some(w)
}

fn median(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

/// Words worth comparing: mostly letters, two to twelve characters.
fn usable(text: &str) -> bool {
    let n = text.chars().count();
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    (2..=12).contains(&n) && letters * 5 >= n * 4
}

/// The words a face's shape is compared on: mid-length ones first, at most [`MAX_GLYPHS`]
/// letters in all (at least one word).
fn shape_words(words: &[LineWord]) -> Vec<&LineWord> {
    let mut v: Vec<&LineWord> = words.iter().filter(|w| usable(&w.text) && w.ink.1 > w.ink.0).collect();
    v.sort_by_key(|w| (w.text.chars().count() as i64 - 6).abs());
    let mut out = Vec::new();
    let mut glyphs = 0usize;
    for w in v {
        let n = w.text.chars().count();
        if glyphs + n > MAX_GLYPHS && !out.is_empty() {
            continue;
        }
        glyphs += n;
        out.push(w);
    }
    out
}

/// The scan's inkiness (0 paper, 1 ink) on a word's canvas: `cols` × ([`ROWS_UP`] +
/// [`ROWS_DOWN`]) cells of `cell` pixels, the baseline under row [`ROWS_UP`], starting
/// [`PAD`] cells before the word's ink.
fn scan_canvas(r: &Raster, frame: &Frame, m: &Measure, ink0: f64, cols: usize, cell: f64) -> Vec<f32> {
    let rows = ROWS_UP + ROWS_DOWN;
    let ink_lum = 0.299 * m.ink[0] + 0.587 * m.ink[1] + 0.114 * m.ink[2];
    let contrast = m.bg_lum - ink_lum;
    let mut out = vec![0f32; cols * rows];
    if contrast.abs() < 1.0 {
        return out;
    }
    for row in 0..rows {
        let up = (ROWS_UP as f64 - row as f64 - 0.5) * cell;
        for c in 0..cols {
            // Cells are square on the page: on oblong pixels, more pixels along than across.
            let s = ink0 + (c as f64 + 0.5 - PAD as f64) * cell * aspect(frame);
            let p = frame.at(s, m.t_at(s, m.base_t + up));
            if let (Some(l), Some(v)) = (lum_at(r, p), out.get_mut(row * cols + c)) {
                *v = ((m.bg_lum - l) / contrast).clamp(0.0, 1.0);
            }
        }
    }
    out
}

/// A word's canvas (row by row) and the columns each of its letters spans.
type Canvas = (Vec<f32>, Vec<(usize, usize)>);

/// `text` drawn in `face` on a word's canvas: x-height `tall` × [`CELLS_XH`] cells, as wide as
/// `stretch` × that, softened by `blur` cells.
fn face_canvas(face: &Face, text: &str, cols: usize, (stretch, tall): (f64, f64), blur: f64) -> Option<Canvas> {
    let rows = ROWS_UP + ROWS_DOWN;
    let em = tall * CELLS_XH / x_height(face);
    let glyphs: Vec<GlyphPath> = text.chars().map(|c| face.glyph(c)).collect::<Option<_>>()?;
    let lsb = glyphs.first()?.bbox[0] / 1000.0;
    let mut pen = -lsb;
    let mut placed = Vec::with_capacity(glyphs.len());
    let mut spans = Vec::with_capacity(glyphs.len());
    for g in &glyphs {
        let x = PAD as f64 + pen * em * stretch;
        placed.push(Matrix([em * stretch / 1000.0, 0.0, 0.0, -em / 1000.0, x, ROWS_UP as f64]));
        let k = em * stretch / 1000.0;
        let (a, b) = ((x + g.bbox[0] * k).floor() - 1.0, (x + g.bbox[2] * k).ceil() + 1.0);
        if b > a + 2.0 && a.is_finite() && b.is_finite() {
            spans.push((a.max(0.0) as usize, (b.max(0.0) as usize).min(cols)));
        }
        pen += g.advance;
    }
    let placed: Vec<Placed> = glyphs.iter().zip(&placed).map(|(g, m)| Placed { glyph: g, to_px: *m }).collect();
    let look = InkLook { blur, stroke: None, own: None, origin: [0.0, ROWS_UP as f64], up: [0.0, -1.0], band: (0.0, 0.0) };
    let grid = ink::coverage(&placed, &look, cols, rows)?;
    let mut out = vec![0f32; cols * rows];
    for gy in 0..grid.h {
        for gx in 0..grid.w {
            let (x, y) = (grid.x0 + gx as i64, grid.y0 + gy as i64);
            if x < 0 || y < 0 || x as usize >= cols || y as usize >= rows {
                continue;
            }
            if let (Some(v), Some(c)) = (out.get_mut(y as usize * cols + x as usize), grid.v.get(gy * grid.w + gx)) {
                *v = c.clamp(0.0, 1.0);
            }
        }
    }
    Some((out, spans))
}

/// The best normalised correlation of `a` and the columns `window` of `b` (both `cols` wide),
/// `b` shifted up to three cells along and two across.
fn best_correlation(a: &[f32], b: &[f32], cols: usize, window: (usize, usize)) -> Option<f64> {
    let rows = a.len().checked_div(cols)?;
    let mut best: Option<f64> = None;
    for dy in -2i64..=2 {
        for dx in -3i64..=3 {
            let (mut n, mut sa, mut sb, mut saa, mut sbb, mut sab) = (0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
            for y in 0..rows {
                let yb = y as i64 - dy;
                if yb < 0 || yb >= rows as i64 {
                    continue;
                }
                for xb in window.0..window.1.min(cols) {
                    let x = xb as i64 + dx;
                    if x < 0 || x >= cols as i64 {
                        continue;
                    }
                    let x = x as usize;
                    let (Some(&va), Some(&vb)) = (a.get(y * cols + x), b.get(yb as usize * cols + xb)) else { continue };
                    let (va, vb) = (f64::from(va), f64::from(vb));
                    n += 1.0;
                    sa += va;
                    sb += vb;
                    saa += va * va;
                    sbb += vb * vb;
                    sab += va * vb;
                }
            }
            if n < 16.0 {
                continue;
            }
            let cov = sab - sa * sb / n;
            let den = ((saa - sa * sa / n) * (sbb - sb * sb / n)).sqrt();
            if den.is_finite() && den > 1e-9 {
                let c = cov / den;
                if best.is_none_or(|b| c > b) {
                    best = Some(c);
                }
            }
        }
    }
    best
}

/// Weights of the score, fitted on the corpus scans (whose source fonts are known: 60% of lines
/// matched to their source's look-alike, 58% leaving each scan out of the fit, against 49% for
/// serif/sans alone): the shape correlations (whole words and letter by letter) count one per
/// unit; the width's distance from the scan's (log ratio) costs half that and its spread over
/// the words four times; the kind the stems' feet and contrast read as ([`Measure::serif`]) earns
/// a little, and fixed pitch, which the widths' spread already tells, costs a little.
const WIDTH_WEIGHT: f64 = 0.5;
const SPREAD_WEIGHT: f64 = 4.0;
const WHOLE_WEIGHT: f64 = 1.0;
const LETTER_WEIGHT: f64 = 1.0;
const KIND_PRIOR: f64 = 0.15;
const MONO_PRIOR: f64 = -0.05;

/// The families of [`CANDIDATES`] that `kinds` allows (the first the kind the letters read as),
/// ranked best first for line `m` (its words `words`, in `bold` and `italic`). `load` gives a
/// family's face. Proportions rank them all; the best [`MAX_RENDERED`] are then drawn and
/// compared by shape. Empty when the line has no usable words.
pub(crate) fn rank(
    r: &Raster,
    frame: &Frame,
    m: &Measure,
    words: &[LineWord],
    style: (bool, bool),
    kinds: &[Kind],
    load: &dyn Fn(&str, bool, bool) -> Option<Face>,
) -> Vec<Scored> {
    let (bold, italic) = style;
    let xh_px = m.x_t - m.base_t;
    if !(xh_px.is_finite() && xh_px >= 4.0) {
        return Vec::new();
    }
    let measured: Vec<&LineWord> = words.iter().filter(|w| usable(&w.text) && w.ink.1 > w.ink.0).collect();
    if measured.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(Scored, Face)> = Vec::new();
    for &(name, kind) in CANDIDATES.iter().filter(|(_, k)| kinds.contains(k)) {
        let Some(face) = load(name, bold, italic) else { continue };
        let xh = x_height(&face);
        let mut ratios: Vec<f64> = measured
            .iter()
            .filter_map(|w| ink_width(&face, &w.text).map(|e| ((w.ink.1 - w.ink.0) / aspect(frame) / (e * xh_px / xh)).ln()))
            .collect();
        let Some(width) = median(&mut ratios.clone()) else { continue };
        let mut dev: Vec<f64> = ratios.iter_mut().map(|v| (*v - width).abs()).collect();
        let spread = if dev.len() >= 3 { median(&mut dev).unwrap_or(0.0) } else { 0.0 };
        let prior =
            if kinds.first() == Some(&kind) && kind != Kind::Mono { KIND_PRIOR } else { 0.0 } + if kind == Kind::Mono { MONO_PRIOR } else { 0.0 };
        let score = prior - WIDTH_WEIGHT * width.abs() - SPREAD_WEIGHT * spread;
        scored.push((Scored { name, kind, width, spread, shape: None, letters: None, stretch: None, score }, face));
    }
    scored.sort_by(|a, b| b.0.score.total_cmp(&a.0.score));
    // Shapes, for the best few.
    let cell = xh_px / CELLS_XH;
    let blur = (m.blur.unwrap_or(0.6) / cell).max(0.35);
    // Widths along the line in pixels across it (oblong pixels: a fax has twice as many along).
    let k_along = aspect(frame);
    let sample = shape_words(words);
    let canvases: Vec<(&LineWord, usize, Vec<f32>)> = sample
        .iter()
        .filter_map(|w| {
            let cols = (((w.ink.1 - w.ink.0) / k_along / cell).ceil() as usize).checked_add(2 * PAD)?;
            (cols <= MAX_COLS).then(|| (*w, cols, scan_canvas(r, frame, m, w.ink.0, cols, cell)))
        })
        .collect();
    for (s, face) in scored.iter_mut().take(MAX_RENDERED) {
        let xh = x_height(face);
        let (mut sum, mut lsum, mut ssum, mut weight) = (0.0, 0.0, 0.0, 0.0);
        for (w, cols, scan) in &canvases {
            let Some(e) = ink_width(face, &w.text) else { continue };
            // The measured x-height may be off by a pixel or so: a few heights are tried, each
            // as wide as the ink.
            let mut best: Option<(f64, f64, f64)> = None;
            for &tall in &TALL {
                let stretch = (((w.ink.1 - w.ink.0) / k_along / cell) / (tall * e * CELLS_XH / xh)).clamp(0.6, 1.6);
                let Some((t, spans)) = face_canvas(face, &w.text, *cols, (stretch, tall), blur) else { continue };
                let Some(whole) = best_correlation(scan, &t, *cols, (0, *cols)) else { continue };
                // Letter by letter, each free to sit a little apart from where its advance puts it.
                let each: Vec<f64> = spans.iter().filter_map(|&sp| best_correlation(scan, &t, *cols, sp)).collect();
                let letters = if each.is_empty() { whole } else { each.iter().sum::<f64>() / each.len() as f64 };
                if best.is_none_or(|b| whole + letters > b.0 + b.1) {
                    best = Some((whole, letters, stretch.ln()));
                }
            }
            if let Some((c, l, st)) = best {
                let n = w.text.chars().count() as f64;
                sum += c * n;
                lsum += l * n;
                ssum += st * n;
                weight += n;
            }
        }
        if weight > 0.0 {
            let shape = sum / weight;
            s.shape = Some(shape);
            s.letters = Some(lsum / weight);
            s.stretch = Some(ssum / weight);
            s.score += WHOLE_WEIGHT * shape + LETTER_WEIGHT * lsum / weight;
        } else {
            // Not drawable: it can't beat a face that was.
            s.score -= 1.0;
        }
    }
    scored.sort_by(|a, b| b.0.score.total_cmp(&a.0.score));
    scored.into_iter().map(|(s, _)| s).collect()
}

/// `text` drawn in `face` at an x-height of `xh` pixels, softened by `blur` (σ, pixels), on a
/// fresh canvas: the coverage grid and the baseline's row.
fn face_grid(face: &Face, text: &str, max_chars: usize, xh: f64, blur: f64) -> Option<(ink::Grid, f64)> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).take(max_chars).collect();
    let em = xh / x_height(face);
    let glyphs: Vec<GlyphPath> = text.chars().map(|c| face.glyph(c)).collect::<Option<_>>()?;
    let base = 2.0 * xh + 4.0;
    let mut pen = 4.0 + 3.0 * blur;
    let mut placed = Vec::with_capacity(glyphs.len());
    for g in &glyphs {
        placed.push(Matrix([em / 1000.0, 0.0, 0.0, -em / 1000.0, pen, base]));
        pen += g.advance * em;
    }
    let placed: Vec<Placed> = glyphs.iter().zip(&placed).map(|(g, m)| Placed { glyph: g, to_px: *m }).collect();
    let look = InkLook { blur, stroke: None, own: None, origin: [0.0, base], up: [0.0, -1.0], band: (0.0, 0.0) };
    let w = (pen + 8.0 + 3.0 * blur).ceil() as usize;
    Some((ink::coverage(&placed, &look, w, (3.0 * xh + 8.0).ceil() as usize)?, base))
}

/// The top of `text`'s tall letters in `face` (em), read the way the scan's are
/// ([`super::look::measure`]: each column's ink followed up without a gap from the top of its ink
/// in the x-height band, the median over the columns that rise well above it), so a dot, an
/// accent or a short stem (a t) counts as it does in the scan. `None` when the face lacks a
/// letter or too few columns rise.
pub(crate) fn face_tall(face: &Face, text: &str) -> Option<f64> {
    let (grid, base) = face_grid(face, text, 40, STROKE_XH, 0.0)?;
    let ink = |x: usize, y: usize| grid.v.get(y * grid.w + x).is_some_and(|v| *v >= 0.5);
    let t_of = |y: usize| base - (grid.y0 as f64 + y as f64 + 0.5);
    let rows: Vec<usize> = (0..grid.h).collect();
    let cols: Vec<usize> = (0..grid.w).collect();
    let top = super::look::tall_top(&rows, &cols, &|y, x| ink(x, y), &|y, _| t_of(y), 1.0, (0.0, STROKE_XH))?;
    Some(top / (STROKE_XH / x_height(face)))
}

/// X-height (pixels) faces are drawn at to read their own stroke.
pub(crate) const STROKE_XH: f64 = 40.0;

/// How heavy `face` draws `text`, read the way the scan's strokes are read
/// ([`super::look::measure`]) on the scan's own pixels: drawn at the line's x-height (`xh_px`,
/// at most [`STROKE_XH`]) and softened by its blur (`blur`, σ in pixels on top of a pixel's
/// area), the median ink of the horizontal runs darker than half its cores across the middle
/// half of the x-height band, in units of its cores' darkness, over the x-height. On a coarse or
/// soft scan, counters close and thin strokes pale as they do in the scan, so a regular face
/// reads as the scan's regular letters do. `None` when the face lacks a letter or draws nothing
/// there.
pub(crate) fn face_stroke(face: &Face, text: &str, xh_px: f64, blur: f64) -> Option<f64> {
    if !(xh_px.is_finite() && xh_px > 0.0 && blur.is_finite()) {
        return None;
    }
    let xh = xh_px.clamp(3.0, STROKE_XH);
    let blur = blur.max(0.0) * xh / xh_px;
    let (grid, base) = face_grid(face, text, 24, xh, blur)?;
    // The cores: the darkest tenth of the ink; ink is what is darker than half of them, and the
    // ink's colour the median of what is within three quarters of them.
    let mut ink: Vec<f32> = grid.v.iter().copied().filter(|v| *v > INK_FLOOR).collect();
    if ink.is_empty() {
        return None;
    }
    ink.sort_by(f32::total_cmp);
    let core = ink.get(ink.len() * 9 / 10).copied().unwrap_or(1.0);
    let threshold = (core / 2.0).max(0.75 * INK_FLOOR);
    let strong: Vec<f32> = ink.iter().copied().filter(|v| *v >= 0.75 * core).collect();
    let full = strong.get(strong.len() / 2).copied().unwrap_or(core).max(1e-3);
    let mut runs: Vec<f64> = Vec::new();
    for gy in 0..grid.h {
        let t = base - (grid.y0 as f64 + gy as f64 + 0.5);
        if !(0.25 * xh..=0.75 * xh).contains(&t) {
            continue;
        }
        let cov = |x: usize| f64::from((grid.v.get(gy * grid.w + x).copied().unwrap_or(0.0) / full).clamp(0.0, 1.0));
        let on = |x: usize| grid.v.get(gy * grid.w + x).is_some_and(|v| *v > threshold);
        let mut run: Option<usize> = None;
        for gx in 0..=grid.w {
            match (gx < grid.w && on(gx), run) {
                (true, None) => run = Some(gx),
                (false, Some(start)) => {
                    runs.push((start.saturating_sub(1)..=gx.min(grid.w.saturating_sub(1))).map(cov).sum::<f64>().max(0.25));
                    run = None;
                }
                _ => {}
            }
        }
    }
    if runs.len() < 4 {
        return None;
    }
    median(&mut runs).map(|r| r / xh)
}

/// Coverage below this is paper to [`face_stroke`] (as a scan's pixels within its noise are).
const INK_FLOOR: f32 = 0.11;
