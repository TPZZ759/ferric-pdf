//! Text recognition. Each line box is cut out of the page, straightened and scaled to the
//! recognition model's height; the model gives, for each column step, how likely each character
//! is, and CTC decoding (best path: drop repeats and blanks) turns that into text. The step a
//! character was read at says where it is, which places each word.

use rten_imageproc::{RotatedRect, Vec2};
use rten_tensor::NdTensor;
use rten_tensor::prelude::*;

use crate::Word;
use crate::image::Rgb;

/// The model's input height.
pub(crate) const HEIGHT: usize = 48;
/// The narrowest input: short words are padded to the width the model was trained at.
const MIN_WIDTH: usize = 320;
/// The widest line cut out (longer lines are squeezed).
const MAX_WIDTH: usize = 3200;
/// Lines read in one run of the model.
const BATCH: usize = 8;
/// Lines read with less mean confidence than this are dropped (noise, pictures, rules).
const MIN_CONFIDENCE: f32 = 0.5;
/// A box this much taller than wide is vertical text, read turned a quarter turn.
const VERTICAL: f32 = 1.5;
/// How far past its ends a cut may be taken ([`Crop::beyond`]), in lengths of the cut.
const BEYOND: f32 = 50.0;

/// The character list of a recognition model, from its `inference.yml`
/// (`PostProcess` ▸ `character_dict`: one character per item, plain or single-quoted).
pub(crate) fn parse_dict(yml: &str) -> Result<Vec<String>, String> {
    let mut lines = yml.lines().skip_while(|l| l.trim() != "character_dict:");
    if lines.next().is_none() {
        return Err("no character_dict in the model's inference.yml".into());
    }
    let mut out = Vec::new();
    for l in lines {
        let Some(v) = l.strip_prefix("  - ") else { break };
        let v = match v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            Some(q) if v.len() >= 2 => q.replace("''", "'"),
            _ => v.to_string(),
        };
        out.push(v);
    }
    if out.is_empty() {
        return Err("the model's character_dict is empty".into());
    }
    Ok(out)
}

/// A character list given as plain text, one character a line (a trailing newline ends the
/// list).
pub(crate) fn parse_list(text: &str) -> Result<Vec<String>, String> {
    let out: Vec<String> = text.lines().map(|l| l.strip_suffix('\r').unwrap_or(l).to_string()).collect();
    if out.is_empty() || out.iter().all(String::is_empty) {
        return Err("the model's character list is empty".into());
    }
    Ok(out)
}

/// Where a line box is cut from: its centre, the unit axes along (`u`, the reading direction)
/// and across (`v`, top to bottom) the text, their lengths, and the width it is scaled to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Crop {
    center: Vec2,
    u: Vec2,
    v: Vec2,
    lu: f32,
    lv: f32,
    pub width: usize,
}

impl Crop {
    /// The cut for `rect` (up axis pointing up the image).
    pub fn new(rect: &RotatedRect) -> Crop {
        let c = rect.center();
        let up = rect.up_axis();
        let right = Vec2::from_xy(-up.y, up.x);
        let down = Vec2::from_xy(-up.x, -up.y);
        let (w, h) = (rect.width().max(1.0), rect.height().max(1.0));
        let (u, v, lu, lv) = if h >= w * VERTICAL {
            // Top to bottom, as the model reads the box turned a quarter turn anticlockwise.
            (down, Vec2::from_xy(-right.x, -right.y), h, w)
        } else {
            (right, down, w, h)
        };
        let width = ((HEIGHT as f32 * lu / lv).round() as usize).clamp(8, MAX_WIDTH);
        Crop { center: Vec2::from_xy(c.x, c.y), u, v, lu, lv, width }
    }

    /// The cut for `rect` read as text on a page turned `quarter_turns` quarter turns
    /// counter-clockwise (so that turning the page that many quarter turns clockwise makes it
    /// upright): 0 reads left to right, 1 bottom to top, 2 right to left upside down, 3 top to
    /// bottom.
    pub fn turned(rect: &RotatedRect, quarter_turns: u8) -> Crop {
        let want = match quarter_turns % 4 {
            1 => Vec2::from_xy(0.0, -1.0),
            2 => Vec2::from_xy(-1.0, 0.0),
            3 => Vec2::from_xy(0.0, 1.0),
            _ => Vec2::from_xy(1.0, 0.0),
        };
        // Along the box's own side nearest that direction (a crooked line stays one line).
        let up = rect.up_axis();
        let right = Vec2::from_xy(-up.y, up.x);
        let (w, h) = (rect.width().max(1.0), rect.height().max(1.0));
        let sides = [(right, w, h), (Vec2::from_xy(-right.x, -right.y), w, h), (up, h, w), (Vec2::from_xy(-up.x, -up.y), h, w)];
        let dot = |a: Vec2| a.x * want.x + a.y * want.y;
        let (u, lu, lv) = sides.into_iter().fold(sides[0], |best, s| if dot(s.0) > dot(best.0) { s } else { best });
        // Down the letters: a quarter turn clockwise from the reading direction (y down).
        let v = Vec2::from_xy(-u.y, u.x);
        let c = rect.center();
        let width = ((HEIGHT as f32 * lu / lv).round() as usize).clamp(8, MAX_WIDTH);
        Crop { center: Vec2::from_xy(c.x, c.y), u, v, lu, lv, width }
    }

    /// The middle of the cut, at most `heights` times as long as it is high.
    pub fn middle(&self, heights: f32) -> Crop {
        let keep = (heights * self.lv / self.lu.max(1.0)).min(1.0);
        if keep >= 1.0 || !keep.is_finite() { *self } else { self.sub(0.5 - keep / 2.0, 0.5 + keep / 2.0) }
    }

    /// Whether the cut is at least as long along its reading direction as it is high.
    pub fn along_text(&self) -> bool {
        self.lu >= self.lv
    }

    /// The part of the cut from `fu0` to `fu1` (fractions along it), as a cut of its own.
    pub fn sub(&self, fu0: f32, fu1: f32) -> Crop {
        let frac = |f: f32| if f.is_finite() { f.clamp(0.0, 1.0) } else { 0.0 };
        let (a, b) = (frac(fu0), frac(fu1).max(frac(fu0)));
        let (cx, cy) = self.point((a + b) / 2.0, 0.5);
        let lu = (self.lu * (b - a)).max(1.0);
        let width = ((HEIGHT as f32 * lu / self.lv.max(1.0)).round() as usize).clamp(8, MAX_WIDTH);
        Crop { center: Vec2::from_xy(cx, cy), u: self.u, v: self.v, lu, lv: self.lv, width }
    }

    /// The cut from `fu0` to `fu1` (fractions along it, which may reach past either end, at most
    /// [`BEYOND`] lengths), as a cut of its own.
    pub fn beyond(&self, fu0: f32, fu1: f32) -> Crop {
        let frac = |f: f32| if f.is_finite() { f.clamp(-BEYOND, BEYOND) } else { 0.0 };
        let (a, b) = (frac(fu0), frac(fu1).max(frac(fu0)));
        let (cx, cy) = self.point((a + b) / 2.0, 0.5);
        let lu = (self.lu * (b - a)).max(1.0);
        let width = ((HEIGHT as f32 * lu / self.lv.max(1.0)).round() as usize).clamp(8, MAX_WIDTH);
        Crop { center: Vec2::from_xy(cx, cy), u: self.u, v: self.v, lu, lv: self.lv, width }
    }

    /// How long the cut is along the text and across it (pixels of the image).
    pub fn lengths(&self) -> (f32, f32) {
        (self.lu, self.lv)
    }

    /// Where the image point `(x, y)` is in fractions of the box along and across the text.
    pub fn project(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let d = Vec2::from_xy(x - self.center.x, y - self.center.y);
        let along = (d.x * self.u.x + d.y * self.u.y) / self.lu.max(1.0);
        let across = (d.x * self.v.x + d.y * self.v.y) / self.lv.max(1.0);
        (along + 0.5, across + 0.5)
    }

    /// The image point at fractions (`fu`, `fv`) of the box along and across the text.
    pub fn point(&self, fu: f32, fv: f32) -> (f32, f32) {
        let p = self.center + self.u * ((fu - 0.5) * self.lu) + self.v * ((fv - 0.5) * self.lv);
        (p.x, p.y)
    }

    /// The axis-aligned box `[left, top, right, bottom]` of the part of the line from `fu0` to
    /// `fu1` (fractions along it).
    fn span(&self, fu0: f32, fu1: f32) -> [f32; 4] {
        let pts = [self.point(fu0, 0.0), self.point(fu1, 0.0), self.point(fu0, 1.0), self.point(fu1, 1.0)];
        let xs = pts.map(|p| p.0);
        let ys = pts.map(|p| p.1);
        let min = |a: [f32; 4]| a.into_iter().fold(f32::INFINITY, f32::min);
        let max = |a: [f32; 4]| a.into_iter().fold(f32::NEG_INFINITY, f32::max);
        [min(xs), min(ys), max(xs), max(ys)]
    }
}

/// A character read at time step `step` with probability `prob`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Read {
    pub text: String,
    pub step: usize,
    pub prob: f32,
}

/// Best-path CTC decoding of one line's `steps` × `classes` probabilities: class 0 is the blank,
/// classes 1..=n are `dict`, class n + 1 is a space. Repeats of a class are one character
/// unless a blank separates them. With `allowed` (one flag a class), only the allowed classes
/// are read, each with its probability among them (the model asked to read in its own alphabet).
pub(crate) fn ctc_decode(probs: &[f32], steps: usize, classes: usize, dict: &[String], allowed: Option<&[bool]>) -> Vec<Read> {
    let mut out = Vec::new();
    let mut prev = 0usize;
    let ok = |i: usize| allowed.is_none_or(|a| a.get(i).copied().unwrap_or(false));
    for t in 0..steps {
        let Some(row) = probs.get(t * classes..(t + 1) * classes) else { break };
        let (best, p) =
            row.iter().copied().enumerate().filter(|(i, _)| ok(*i)).fold((0usize, f32::NEG_INFINITY), |a, (i, v)| if v > a.1 { (i, v) } else { a });
        let p = if allowed.is_some() {
            let total: f32 = row.iter().enumerate().filter(|(i, _)| ok(*i)).map(|(_, v)| *v).sum();
            if total > 0.0 { p / total } else { p }
        } else {
            p
        };
        if best != 0 && best != prev {
            let text = if best == dict.len() + 1 { Some(" ".to_string()) } else { dict.get(best - 1).cloned() };
            if let Some(text) = text {
                out.push(Read { text, step: t, prob: p });
            }
        }
        prev = best;
    }
    out
}

/// Characters a right-to-left line keeps in reading order among themselves when it is turned
/// around: Latin letters, digits and the punctuation that goes with numbers ("1,250.75").
fn keeps_order(c: char) -> bool {
    c.is_ascii_alphanumeric() || " :*./%+-,".contains(c)
}

/// A right-to-left word read left to right on the page, in reading order: runs of
/// [`keeps_order`] characters stay as they are, everything else is reversed.
pub(crate) fn visual_to_logical(s: &str) -> String {
    let mut units: Vec<String> = Vec::new();
    // Punctuation at either end of a run belongs to the right-to-left text around it ("45." is
    // shown as ".45"); inside it ("10:30", "3.8.2") it stays with the number.
    let push_run = |units: &mut Vec<String>, run: &mut String| {
        let core = run.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let (lead, rest) = run.split_at(run.find(core).unwrap_or(0).min(run.len()));
        let (mid, trail) = rest.split_at(core.len().min(rest.len()));
        units.extend(lead.chars().map(String::from));
        if !mid.is_empty() {
            units.push(mid.to_string());
        }
        units.extend(trail.chars().map(String::from));
        run.clear();
    };
    let mut run = String::new();
    for c in s.chars() {
        if keeps_order(c) {
            run.push(c);
        } else {
            push_run(&mut units, &mut run);
            units.push(c.to_string());
        }
    }
    push_run(&mut units, &mut run);
    units.into_iter().rev().collect()
}

/// A character read along a line: its text, where it was read (fractions of the cut's length,
/// along the reading direction of the image), and the model's probability for it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Glyph {
    pub text: String,
    pub fu0: f32,
    pub fu1: f32,
    pub prob: f32,
}

impl Glyph {
    fn is_space(&self) -> bool {
        self.text.trim().is_empty()
    }

    fn centre(&self) -> f32 {
        (self.fu0 + self.fu1) / 2.0
    }
}

/// The decoded characters of one line as glyphs: time step `step` covers the cut from
/// `step × padded / steps` pixels on (`width` is the cut's own width, `padded` the batch width the
/// model saw).
pub(crate) fn glyphs(reads: &[Read], width: usize, steps: usize, padded: usize) -> Vec<Glyph> {
    let step_px = padded as f32 / steps.max(1) as f32;
    let w = width.max(1) as f32;
    reads
        .iter()
        .map(|r| Glyph {
            text: r.text.clone(),
            fu0: (r.step as f32 * step_px / w).clamp(0.0, 1.0),
            fu1: ((r.step + 1) as f32 * step_px / w).clamp(0.0, 1.0),
            prob: r.prob,
        })
        .collect()
}

/// The mean probability of the glyphs that aren't spaces (0 when there are none).
pub(crate) fn confidence(glyphs: &[Glyph]) -> f32 {
    let shown: Vec<f32> = glyphs.iter().filter(|g| !g.is_space()).map(|g| g.prob).collect();
    if shown.is_empty() { 0.0 } else { shown.iter().sum::<f32>() / shown.len() as f32 }
}

/// Which way a word reads: right to left (it has Hebrew or Arabic letters), left to right (other
/// letters), or neither (digits and punctuation, which take the direction around them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dir {
    Rtl,
    Ltr,
    Neutral,
}

/// Group glyphs into words (split at spaces), each placed along the cut by where its glyphs were
/// read, in reading order. Glyphs are in order along the cut (left to right in the image), as
/// every model reads. A line reads right to left when most of its letters are Hebrew or Arabic
/// (or, with no letters at all, when `rtl` says so); within it, runs of left-to-right words keep
/// their order, and in a left-to-right line runs of right-to-left words are turned around.
/// Right-to-left words (and digits among them) are turned into logical order. Also returns
/// whether the line reads right to left.
pub(crate) fn words_dir(glyphs: &[Glyph], crop: &Crop, rtl: bool) -> (Vec<Word>, bool) {
    // Words in visual order: text as read, box, confidence, direction.
    let mut raw: Vec<(String, [f32; 4], f32, Dir)> = Vec::new();
    let (mut r_letters, mut l_letters) = (0usize, 0usize);
    let mut flush = |group: &mut Vec<&Glyph>, raw: &mut Vec<(String, [f32; 4], f32, Dir)>| {
        if let (Some(first), Some(last)) = (group.first(), group.last()) {
            let text: String = group.iter().map(|g| g.text.as_str()).collect();
            let confidence = group.iter().map(|g| g.prob).sum::<f32>() / group.len().max(1) as f32;
            let r = text.chars().filter(|c| crate::is_rtl(*c) && c.is_alphabetic()).count();
            let l = text.chars().filter(|c| c.is_alphabetic() && !crate::is_rtl(*c)).count();
            (r_letters, l_letters) = (r_letters + r, l_letters + l);
            let dir = if r > 0 && r >= l {
                Dir::Rtl
            } else if l > 0 {
                Dir::Ltr
            } else {
                Dir::Neutral
            };
            if !text.trim().is_empty() {
                raw.push((text, crop.span(first.fu0, last.fu1.max(first.fu0)), confidence, dir));
            }
        }
        group.clear();
    };
    let mut group: Vec<&Glyph> = Vec::new();
    for g in glyphs {
        if g.is_space() {
            flush(&mut group, &mut raw);
        } else {
            group.push(g);
        }
    }
    flush(&mut group, &mut raw);
    let base_rtl = if r_letters == 0 && l_letters == 0 { rtl } else { r_letters > l_letters };
    let base = if base_rtl { Dir::Rtl } else { Dir::Ltr };
    // Neutral words take the direction of the words either side when they agree, else the line's.
    let strong: Vec<Dir> = raw.iter().map(|w| w.3).collect();
    let resolved: Vec<Dir> = (0..raw.len())
        .map(|i| match strong.get(i) {
            Some(Dir::Neutral) | None => {
                let before = strong.get(..i).unwrap_or(&[]).iter().rev().find(|d| **d != Dir::Neutral);
                let after = strong.get(i + 1..).unwrap_or(&[]).iter().find(|d| **d != Dir::Neutral);
                match (before, after) {
                    (Some(a), Some(b)) if a == b => *a,
                    _ => base,
                }
            }
            Some(d) => *d,
        })
        .collect();
    // Runs of one direction, in visual order.
    let mut runs: Vec<(Dir, Vec<Word>)> = Vec::new();
    for ((text, rect, confidence, _), dir) in raw.into_iter().zip(resolved) {
        let text = if dir == Dir::Rtl { visual_to_logical(&text) } else { text };
        let word = Word { text, rect, confidence };
        match runs.last_mut() {
            Some((d, run)) if *d == dir => run.push(word),
            _ => runs.push((dir, vec![word])),
        }
    }
    if base_rtl {
        runs.reverse();
    }
    let out = runs
        .into_iter()
        .flat_map(|(dir, mut run)| {
            if dir == Dir::Rtl {
                run.reverse();
            }
            run
        })
        .collect();
    (out, base_rtl)
}

/// [`words_dir`] without the direction.
#[cfg(test)]
pub(crate) fn words(glyphs: &[Glyph], crop: &Crop, rtl: bool) -> Vec<Word> {
    words_dir(glyphs, crop, rtl).0
}

/// The luma of each pixel of `crop` cut out of `img` at the recognition models' scale
/// ([`HEIGHT`] rows, `crop.width` columns), column by column (`x * HEIGHT + y`).
pub(crate) fn lumas(img: &Rgb, crop: &Crop) -> Vec<u8> {
    let mut out = vec![255u8; crop.width * HEIGHT];
    for x in 0..crop.width {
        for y in 0..HEIGHT {
            let (px, py) = crop.point((x as f32 + 0.5) / crop.width as f32, (y as f32 + 0.5) / HEIGHT as f32);
            let [r, g, b] = img.sample(px, py);
            if let Some(l) = out.get_mut(x * HEIGHT + y) {
                *l = (0.299 * r + 0.587 * g + 0.114 * b).clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// What one model read in one line.
#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct LineRead {
    /// In order along the cut (left to right in the image), spaces included.
    pub glyphs: Vec<Glyph>,
    pub confidence: f32,
    /// How dark each column of the cut is, 0 (paper) to 1 (the line's darkest ink).
    pub ink: Vec<f32>,
    /// The same over the middle of the cut's height only, where the gaps between words are
    /// clear of the lines above and below (empty when not measured).
    pub core: Vec<f32>,
    /// The topmost and bottommost rows of the cut ([`HEIGHT`] high) where each column has ink
    /// (`(u8::MAX, 0)` for none; empty when not measured).
    pub rows: Vec<(u8, u8)>,
    /// Whether each column's ink is in two parts or more, with paper between them (a colon, the
    /// dot over an "i"; empty when not measured).
    pub holes: Vec<bool>,
}

/// Darkness across a cut, column by column: how far below the paper each column's darkest pixel
/// is, as a fraction of the line's contrast (all 0 when the line has hardly any).
/// `darkest` is the line's darkest ink.
fn column_ink(cols: &[f32], paper: f32, darkest: f32) -> Vec<f32> {
    let contrast = paper - darkest;
    if contrast < 40.0 {
        return vec![0.0; cols.len()];
    }
    cols.iter().map(|&c| ((paper - c) / contrast).clamp(0.0, 1.0)).collect()
}

/// The rows of a cut ([`HEIGHT`] high) whose ink [`LineRead::core`] measures.
const CORE_FROM: usize = HEIGHT / 10;
const CORE_TO: usize = HEIGHT - HEIGHT / 10;

/// A column of [`LineRead::core`] this light is paper…
const PAPER: f32 = 0.2;
/// …and so is one up to this light that has no pixel darker than halfway to the line's darkest
/// ink ([`LineRead::rows`]): grey noise, blurred speckles, JPEG ringing and the soft edges of
/// strokes in the paper between words (a letter's stroke reaches the line's darkest).
const LIGHT_PAPER: f32 = 0.45;

/// Light columns ([`LIGHT_PAPER`]) this many in a row (a fraction of the cut's height) are a faint
/// mark of their own (a thin dash, a hairline), not noise.
const FAINT_MARK: f32 = 0.12;

impl LineRead {
    /// Which columns of the cut are paper: light in [`LineRead::core`] ([`PAPER`]), or only a
    /// little darker without any dark pixel ([`LIGHT_PAPER`]) and not part of a run of such
    /// columns as wide as a faint mark ([`FAINT_MARK`]).
    fn paper_columns(&self) -> Vec<bool> {
        let n = self.core.len();
        let strict: Vec<bool> = self.core.iter().map(|d| *d < PAPER).collect();
        let light = |x: usize| self.core.get(x).is_some_and(|d| *d < LIGHT_PAPER) && self.rows.get(x).is_some_and(|r| r.0 > r.1);
        let faint = (FAINT_MARK * HEIGHT as f32).ceil() as usize;
        let mut out = strict.clone();
        let mut x = 0;
        while x < n {
            if strict.get(x).copied().unwrap_or(true) || !light(x) {
                x += 1;
                continue;
            }
            let start = x;
            while x < n && !strict.get(x).copied().unwrap_or(true) && light(x) {
                x += 1;
            }
            if x - start < faint {
                for p in out.iter_mut().take(x).skip(start) {
                    *p = true;
                }
            }
        }
        out
    }
}
/// The widest run of paper ([`LineRead::paper_columns`]) between `a` and `b` (fractions along the
/// cut), in pixels of the cut.
pub(crate) fn paper_run(line: &LineRead, a: f32, b: f32) -> usize {
    let paper = line.paper_columns();
    let w = paper.len() as f32;
    let (x0, x1) = (((a.min(b) * w).max(0.0) as usize).min(paper.len()), ((a.max(b) * w).max(0.0) as usize).min(paper.len()));
    let (mut best, mut run) = (0usize, 0usize);
    for p in paper.get(x0..x1).unwrap_or(&[]) {
        run = if *p { run + 1 } else { 0 };
        best = best.max(run);
    }
    best
}

/// Paper between two characters is a gap between words when at least this wide (a fraction of the
/// cut's height)…
pub(crate) const WORD_GAP_MIN: f32 = 0.2;
/// …and as wide as this share of the line's typical space (the median paper at the spaces the
/// model read)…
const WORD_GAP_SPACE: f32 = 0.7;
/// …and this many times the paper typically between the letters it read together.
const WORD_GAP_LETTERS: f32 = 1.8;
/// On a line where the model read no space, paper this wide (a fraction of the cut's height) is a
/// gap between words; paper this wide is one too where at least half the places between its
/// characters have as much (a list of single letters: no other measure there).
const NO_SPACE_GAP: f32 = 0.3;
/// Next to a middle dot or a bullet, paper this share of a space is one.
const DOT_SPACE: f32 = 0.75;
const NO_SPACE_LIST_GAP: f32 = 0.22;

/// Put a space where two characters read with none between them have paper between them as wide
/// as the line's gaps between words: blurred, compressed or low-resolution scans close the gaps
/// the model reads as spaces ("Westudy", "English日本語", Arabic words run together), while the
/// paper between the words stays. On lines where the model read no space only much wider paper
/// counts ([`NO_SPACE_GAP`]). Characters of scripts written without spaces (Chinese, Japanese,
/// Thai) and digits next to digits (tabular figures have wide side bearings) are left together,
/// and no space goes before closing or after opening punctuation and currency signs, nor after a
/// full stop or comma before a small letter.
#[cfg(test)]
pub(crate) fn split_at_gaps(line: &mut LineRead) {
    split_at_gaps_on(line, None);
}

/// The paper (pixels of the cut) at the spaces a model read in `line`: the widest run of paper
/// between the characters either side of each.
pub(crate) fn read_spaces(line: &LineRead) -> Vec<usize> {
    let shown: Vec<usize> = (0..line.glyphs.len()).filter(|&i| line.glyphs.get(i).is_some_and(|g| !g.is_space())).collect();
    shown
        .windows(2)
        .filter_map(|p| {
            let (&i, &j) = (p.first()?, p.get(1)?);
            let (a, b) = (line.glyphs.get(i)?, line.glyphs.get(j)?);
            (j > i + 1).then(|| paper_run(line, a.centre(), b.centre()))
        })
        .collect()
}

/// [`split_at_gaps`] with the typical paper at the spaces read on the whole page (`page_space`,
/// pixels of a cut): on a line where the model read no space, paper as wide as the page's spaces
/// (and much wider than between the line's letters) is a gap between words too ("¥∑ 123.").
pub(crate) fn split_at_gaps_on(line: &mut LineRead, page_space: Option<f32>) {
    let width = line.core.len();
    if width == 0 || line.glyphs.len() < 2 {
        return;
    }
    let min_gap = WORD_GAP_MIN * HEIGHT as f32;
    let w = width as f32;
    // The widest run of paper between two points (fractions of the cut): its length and middle.
    let paper = line.paper_columns();
    let blank_run = |a: f32, b: f32| -> (usize, f32) {
        let (x0, x1) = (((a * w).max(0.0) as usize).min(width), ((b * w).max(0.0) as usize).min(width));
        let (mut best, mut mid, mut run) = (0usize, 0.0f32, 0usize);
        for x in x0..x1 {
            if paper.get(x).copied().unwrap_or(false) {
                run += 1;
                if run > best {
                    best = run;
                    mid = (x as f32 + 1.0 - run as f32 / 2.0) / w;
                }
            } else {
                run = 0;
            }
        }
        (best, mid)
    };
    let shown: Vec<usize> = (0..line.glyphs.len()).filter(|&i| line.glyphs.get(i).is_some_and(|g| !g.is_space())).collect();
    // Chinese and Japanese characters and their punctuation (full-width forms included).
    let cjk = |c: char| crate::mixed::writing(c) == Some(crate::mixed::Writing::Cjk) || matches!(c as u32, 0x3000..=0x303F | 0xFF00..=0xFFEF);
    // The paper at the spaces the model read, between the letters it read together, and the
    // places worth a space.
    let mut spaces: Vec<usize> = Vec::new();
    let mut letters: Vec<usize> = Vec::new();
    let mut pairs: Vec<(usize, f32, f32)> = Vec::new();
    for pair in shown.windows(2) {
        let (Some(&i), Some(&j)) = (pair.first(), pair.get(1)) else { continue };
        let (Some(a), Some(b)) = (line.glyphs.get(i), line.glyphs.get(j)) else { continue };
        let (len, mid) = blank_run(a.centre(), b.centre());
        if j > i + 1 {
            spaces.push(len);
            continue;
        }
        letters.push(len);
        let both = |f: &dyn Fn(char) -> bool| a.text.chars().any(f) && b.text.chars().any(f);
        let thai = |c: char| crate::mixed::writing(c) == Some(crate::mixed::Writing::Thai);
        if both(&cjk) || both(&thai) || both(&|c: char| c.is_numeric()) {
            continue;
        }
        // Never before closing punctuation, after opening punctuation, nor after a currency sign
        // before its number (two signs side by side are two words: "€ £").
        let currency = |t: &str| t.ends_with(['$', '£', '€', '¥', '₹', '₩', '₽', '฿', '#']);
        if b.text.starts_with([',', '.', ';', ':', '!', '?', ')', ']', '}', '%', '\'', '’', '»', '、', '。', '，'])
            || a.text.ends_with(['(', '[', '{', '«', '‘', '@'])
            || (currency(&a.text) && !b.text.starts_with(['$', '£', '€', '¥', '₹', '₩', '₽', '฿']))
        {
            continue;
        }
        // A full stop or comma inside a name or a number ("example.com", "3,5") is no end of a
        // word: one is only before a capital letter, a digit or another script.
        if a.text.ends_with(['.', ',']) && b.text.chars().next().is_some_and(char::is_lowercase) {
            continue;
        }
        if len as f32 >= min_gap {
            pairs.push((i, len as f32, mid));
        }
    }
    spaces.sort_unstable();
    letters.sort_unstable();
    let letter = letters.get(letters.len() / 2).copied().unwrap_or(0) as f32;
    // A line without spaces read gives no measure of a space: only paper much wider than between
    // letters counts there.
    let list = 2 * letters.iter().filter(|&&l| l as f32 >= NO_SPACE_LIST_GAP * HEIGHT as f32).count() >= letters.len();
    let (space_min, letters_k) = match spaces.get(spaces.len() / 2) {
        Some(&typical) => (WORD_GAP_SPACE * typical as f32, WORD_GAP_LETTERS),
        // Chinese and Japanese are written without spaces, also next to Latin words.
        None if line.glyphs.iter().any(|g| g.text.chars().any(cjk)) => return,
        None if list => (NO_SPACE_LIST_GAP * HEIGHT as f32, 0.0),
        None => match page_space {
            Some(typical) => ((WORD_GAP_SPACE * typical).clamp(min_gap, NO_SPACE_GAP * HEIGHT as f32), WORD_GAP_LETTERS),
            None => (NO_SPACE_GAP * HEIGHT as f32, 0.0),
        },
    };
    // A middle dot or a bullet between words is narrow: the paper either side of it is a little
    // less than a space ("Taro) · Имя").
    let dot = |i: usize| line.glyphs.get(i).is_some_and(|g| matches!(g.text.as_str(), "·" | "•"));
    let after: Vec<(usize, f32)> = pairs
        .into_iter()
        .filter(|p| p.1 >= if dot(p.0) || shown.iter().find(|&&j| j > p.0).is_some_and(|&j| dot(j)) { DOT_SPACE * space_min } else { space_min })
        .filter(|p| p.1 >= letters_k * letter)
        .map(|p| (p.0, p.2))
        .collect();
    // A dash is set off on both sides or on neither ("2013 – 2017", "73–101", "M-004217", "H−1"):
    // a gap on one side only is the dash's own side bearing. A side is open where the model read
    // a space or a space goes in.
    let dash = |i: usize| line.glyphs.get(i).is_some_and(|g| matches!(g.text.as_str(), "-" | "‐" | "‑" | "–" | "—" | "−"));
    let space = |i: usize| line.glyphs.get(i).is_some_and(Glyph::is_space);
    let goes_in = |i: usize| after.iter().any(|p| p.0 == i);
    let left_open = |d: usize| d.checked_sub(1).is_some_and(|p| space(p) || goes_in(p));
    let right_open = |d: usize| space(d + 1) || goes_in(d);
    let after: Vec<(usize, f32)> =
        after.iter().copied().filter(|&(i, _)| !(dash(i + 1) && !right_open(i + 1)) && !(dash(i) && !left_open(i))).collect();
    if after.is_empty() {
        return;
    }
    let old = std::mem::take(&mut line.glyphs);
    for (i, g) in old.into_iter().enumerate() {
        line.glyphs.push(g);
        if let Some(&(_, mid)) = after.iter().find(|p| p.0 == i) {
            line.glyphs.push(Glyph { text: " ".into(), fu0: mid, fu1: mid, prob: 1.0 });
        }
    }
}

/// Columns at least this dark are a list letter's ink (paper speckled by noise or blur is lighter)…
const LIST_INK: f32 = 0.5;
/// …paper at least this wide (a fraction of the cut's height) sets off the letters of a list…
const LIST_GAP: f32 = 0.16;
/// …each at most this wide (one letter)…
const LIST_ITEM: f32 = 0.65;
/// …at least this many in a row, read with at least this mean probability.
const LIST_RUN: usize = 3;
const LIST_READ: f32 = 0.45;

/// Lists of single letters set off by paper ("ß æ œ ø å", "ą ć ę ł ń"): runs of at least
/// [`LIST_RUN`] blobs of ink at most [`LIST_ITEM`] line heights wide, with at least [`LIST_GAP`] of
/// paper between them. Each blob, with half the paper either side (at most 0.15 line heights), as a
/// span of the cut. Read as a whole line, such a list loses its spaces and its odd letters (the
/// model reads a run of letters as a word: "βææoå"); each letter reads better on its own.
pub(crate) fn letter_list(line: &LineRead) -> Vec<(f32, f32)> {
    use crate::mixed::{Writing, writing};
    // Letters of alphabets only: Chinese and Japanese characters, Korean syllables, short Arabic
    // or Hebrew words and Indic or Thai letters (whose marks stand apart) are left to the line.
    let other = |c: char| writing(c).is_some_and(|w| !matches!(w, Writing::Latin | Writing::Greek | Writing::Cyrillic));
    if line.glyphs.iter().any(|g| g.text.chars().any(other)) {
        return Vec::new();
    }
    let prof = if line.core.is_empty() { &line.ink } else { &line.core };
    let width = prof.len();
    if width == 0 {
        return Vec::new();
    }
    let h = HEIGHT as f32;
    let gap = (LIST_GAP * h).ceil() as usize;
    // Blobs: runs of ink apart by at least `gap` columns of paper.
    let mut blobs: Vec<(usize, usize)> = Vec::new();
    let (mut start, mut last) = (None::<usize>, 0usize);
    for (x, d) in prof.iter().enumerate() {
        if *d < LIST_INK {
            continue;
        }
        if let Some(s) = start
            && x - last > gap
        {
            blobs.push((s, last + 1));
            start = None;
        }
        start.get_or_insert(x);
        last = x;
    }
    if let Some(s) = start {
        blobs.push((s, last + 1));
    }
    let narrow = |b: &(usize, usize)| ((b.1 - b.0) as f32) <= LIST_ITEM * h;
    let mut out: Vec<(f32, f32)> = Vec::new();
    let mut i = 0;
    while i < blobs.len() {
        let mut j = i;
        while blobs.get(j).is_some_and(narrow) {
            j += 1;
        }
        // What was read over the run: a list is read as letters (however unsurely); a word of a
        // script the model can't read (Hebrew read by the main model) comes out as junk far less
        // sure, and is no list.
        let (x0, x1) =
            (blobs.get(i).map_or(0, |b| b.0) as f32 / width as f32, blobs.get(j.saturating_sub(1)).map_or(0, |b| b.1) as f32 / width as f32);
        let read: Vec<f32> = line.glyphs.iter().filter(|g| !g.is_space() && (x0..=x1).contains(&g.centre())).map(|g| g.prob).collect();
        let sure = !read.is_empty() && read.iter().sum::<f32>() / read.len() as f32 >= LIST_READ;
        if j - i >= LIST_RUN && sure {
            for k in i..j {
                let Some(&(a, b)) = blobs.get(k) else { continue };
                let before = if k == 0 { a } else { blobs.get(k - 1).map_or(a, |p| a - p.1) };
                let after = blobs.get(k + 1).map_or(width - b, |n| n.0 - b);
                let pad_l = (before as f32 / 2.0).min(0.15 * h);
                let pad_r = (after as f32 / 2.0).min(0.15 * h);
                out.push((((a as f32 - pad_l) / width as f32).clamp(0.0, 1.0), ((b as f32 + pad_r) / width as f32).clamp(0.0, 1.0)));
            }
        }
        i = j.max(i + 1);
    }
    out
}

/// Dashes set off by spaces, as typesetting writes them: a hyphen after a number ("2013 - 2017",
/// "2021 - present") is the en dash of a range; and a minus sign between words that are neither
/// numbers nor formulas, on a line with no operators ("'single' - − —"), is an en dash (the model
/// reads an en dash as a minus; their length tells them apart from a hyphen no better than it).
pub(crate) fn spaced_dashes(line: &mut LineRead) {
    let words = word_ranges(&line.glyphs);
    let text = |(a, b): (usize, usize)| -> String { line.glyphs.get(a..b).unwrap_or(&[]).iter().map(|g| g.text.as_str()).collect() };
    let formula = |t: &str| {
        t.chars().any(|c| c.is_numeric() || "=+<>≤≥±×÷()[]{}∑√∫∂∇^/".contains(c) || crate::mixed::writing(c) == Some(crate::mixed::Writing::Greek))
    };
    let operators = line.glyphs.iter().any(|g| g.text.chars().any(|c| "=+<>≤≥±×÷".contains(c)));
    let mut en: Vec<usize> = Vec::new();
    for (k, &w) in words.iter().enumerate() {
        let t = text(w);
        let (before, after) = (k.checked_sub(1).and_then(|p| words.get(p)).map(|&p| text(p)), words.get(k + 1).map(|&n| text(n)));
        let (Some(before), Some(after)) = (before, after) else { continue };
        let range = t == "-" && before.chars().last().is_some_and(|c| c.is_ascii_digit()) && after.chars().next().is_some_and(char::is_alphanumeric);
        let dash = t == "−" && !operators && !formula(&before) && !formula(&after);
        if range || dash {
            en.push(w.0);
        }
    }
    for i in en {
        if let Some(g) = line.glyphs.get_mut(i) {
            g.text = "–".into();
        }
    }
}

/// The words of `glyphs` (runs between spaces), as index ranges.
pub(crate) fn word_ranges(glyphs: &[Glyph]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for i in 0..=glyphs.len() {
        let space = glyphs.get(i).is_none_or(Glyph::is_space);
        match (start, space) {
            (None, false) => start = Some(i),
            (Some(s), true) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// Thai digits read as the letters that print like them, between Thai digits ("๑๒ต๔๕" for
/// "๑๒๓๔๕": ต for ๓): a Thai number has no letters in it.
pub(crate) fn thai_digits(line: &mut LineRead) {
    let thai_digit = |g: Option<&Glyph>| g.is_some_and(|g| g.text.chars().count() == 1 && g.text.chars().all(|c| ('๐'..='๙').contains(&c)));
    for i in 1..line.glyphs.len().saturating_sub(1) {
        let digit = match line.glyphs.get(i).map(|g| g.text.as_str()) {
            Some("ต") => "๓",
            Some("ด") => "๙",
            Some("อ") => "๐",
            _ => continue,
        };
        if thai_digit(line.glyphs.get(i - 1))
            && thai_digit(line.glyphs.get(i + 1))
            && let Some(g) = line.glyphs.get_mut(i)
        {
            g.text = digit.into();
        }
    }
}

/// Full-width commas and full stops between Chinese or Japanese characters read as middle dots
/// ("春天來了·花兒開了" for "春天來了，花兒開了"; Traditional Chinese sets them in the middle of the
/// cell, where the middle dot of foreign names is): a mark much taller than wide is a comma, one
/// bigger than a dot both ways is a full stop, a small round one stays a middle dot.
pub(crate) fn cjk_stops(line: &mut LineRead) {
    let width = line.ink.len();
    if width == 0 || line.rows.len() != width {
        return;
    }
    let shown: Vec<usize> = (0..line.glyphs.len()).filter(|&i| line.glyphs.get(i).is_some_and(|g| !g.is_space())).collect();
    let h = HEIGHT as f32;
    let mut set: Vec<(usize, &str)> = Vec::new();
    for (k, &i) in shown.iter().enumerate() {
        let Some(g) = line.glyphs.get(i) else { continue };
        let neighbour = |j: Option<&usize>| j.and_then(|&j| line.glyphs.get(j)).is_some_and(|n| !n.text.is_empty() && n.text.chars().all(square));
        if g.text != "·" || !neighbour(k.checked_sub(1).and_then(|p| shown.get(p))) || !neighbour(shown.get(k + 1)) {
            continue;
        }
        let dark = |x: usize| line.ink.get(x).is_some_and(|d| *d >= 0.5);
        let centre = ((g.centre() * width as f32).max(0.0) as usize).min(width - 1);
        let Some(seed) = (centre.saturating_sub(6)..(centre + 7).min(width)).find(|&x| dark(x)) else { continue };
        let (mut lo, mut hi) = (seed, seed);
        while lo > 0 && dark(lo - 1) {
            lo -= 1;
        }
        while hi + 1 < width && dark(hi + 1) {
            hi += 1;
        }
        if (hi + 1 - lo) as f32 > 0.4 * h {
            continue;
        }
        let cols: Vec<&(u8, u8)> = line.rows.get(lo..=hi).unwrap_or(&[]).iter().filter(|r| r.0 <= r.1).collect();
        let (Some(top), Some(bottom)) = (cols.iter().map(|r| r.0).min(), cols.iter().map(|r| r.1).max()) else { continue };
        let (wide, tall) = ((hi + 1 - lo) as f32, f32::from(bottom - top) + 1.0);
        let stop = if wide >= CJK_STOP * h && tall >= CJK_STOP * h {
            "。"
        } else if tall >= CJK_COMMA * wide {
            "，"
        } else {
            continue;
        };
        set.push((i, stop));
    }
    for (i, t) in set {
        if let Some(g) = line.glyphs.get_mut(i) {
            g.text = t.into();
        }
    }
}

/// A mark at least this wide and tall (a fraction of the line height) is a full stop, a ring
/// bigger than a dot; one this many times as tall as it is wide is a comma, with its tail
/// ([`cjk_stops`]).
const CJK_STOP: f32 = 0.15;
const CJK_COMMA: f32 = 1.4;

/// Tamil digits and the letters (with their vowel signs) that print like them.
const TAMIL_DIGITS: [(&str, &str); 9] =
    [("க", "௧"), ("உ", "௨"), ("ங", "௩"), ("ச", "௪"), ("ரு", "௫"), ("சு", "௬"), ("எ", "௭"), ("அ", "௮"), ("கூ", "௯")];

/// Tamil numbers read as the letters that print like their digits ("கஉஙசரு" for "௧௨௩௪௫": க for
/// ௧, உ for ௨, ரு for ௫): a word made only of such letters is a number when it cannot be a word —
/// it has a vowel letter (உ, எ, அ) after its first letter, which Tamil writes only at the start of
/// a word — or when Tamil digits were read in it. Punctuation after it stays.
pub(crate) fn tamil_digits(line: &mut LineRead) {
    let tamil_digit = |c: char| ('௦'..='௯').contains(&c);
    let vowel_sign = |c: char| ('\u{0BBE}'..='\u{0BCD}').contains(&c) || c == '\u{0BD7}';
    if !line.glyphs.iter().any(|g| g.text.chars().any(|c| ('\u{0B80}'..='\u{0BFF}').contains(&c))) {
        return;
    }
    let mut changes: Vec<(usize, Option<&str>)> = Vec::new();
    for (a, b) in word_ranges(&line.glyphs) {
        // The word's units: a glyph and the vowel signs after it, as glyph ranges.
        let mut units: Vec<(usize, usize, String)> = Vec::new();
        for i in a..b {
            let Some(g) = line.glyphs.get(i) else { continue };
            match units.last_mut() {
                Some(u) if g.text.chars().all(vowel_sign) && !g.text.is_empty() => {
                    u.1 = i + 1;
                    u.2.push_str(&g.text);
                }
                _ => units.push((i, i + 1, g.text.clone())),
            }
        }
        // Punctuation at the end ("௧௨௩௪௫.") is no part of the number.
        while units.last().is_some_and(|u| u.2.chars().all(|c| c.is_ascii_punctuation())) {
            units.pop();
        }
        let digit = |t: &str| TAMIL_DIGITS.iter().find(|(l, _)| *l == t).map(|(_, d)| *d);
        if units.len() < 2 || !units.iter().all(|u| digit(&u.2).is_some() || u.2.chars().all(tamil_digit)) {
            continue;
        }
        let late_vowel = units.iter().skip(1).any(|u| matches!(u.2.as_str(), "உ" | "எ" | "அ"));
        let digits_read = units.iter().any(|u| u.2.chars().all(tamil_digit));
        if !late_vowel && !digits_read {
            continue;
        }
        for (s, e, t) in &units {
            if let Some(d) = digit(t) {
                changes.push((*s, Some(d)));
                changes.extend((s + 1..*e).map(|k| (k, None)));
            }
        }
    }
    if changes.is_empty() {
        return;
    }
    let old = std::mem::take(&mut line.glyphs);
    for (i, mut g) in old.into_iter().enumerate() {
        match changes.iter().find(|c| c.0 == i) {
            Some((_, None)) => continue,
            Some((_, Some(d))) => g.text = (*d).to_string(),
            None => {}
        }
        line.glyphs.push(g);
    }
    line.confidence = confidence(&line.glyphs);
}

/// Katakana and their half-width forms (U+FF66 to U+FF9D, in this order).
const KATAKANA: &str = "ヲァィゥェォャュョッーアイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワン";

/// The half-width form of a katakana (`None` for anything else).
pub(crate) fn half_width_kana(c: char) -> Option<char> {
    KATAKANA.chars().position(|k| k == c).and_then(|p| char::from_u32(0xFF66 + p as u32))
}

/// Whether `c` is a katakana with a half-width form.
pub(crate) fn katakana(c: char) -> bool {
    KATAKANA.contains(c)
}

/// Whether `c` is a character of the scripts written in square cells: Chinese characters, kana,
/// Hangul.
fn square(c: char) -> bool {
    matches!(crate::mixed::writing(c), Some(crate::mixed::Writing::Cjk | crate::mixed::Writing::Hangul))
}

/// The width of a square cell on a page (pixels of a cut): the typical distance between
/// neighbouring Chinese, Japanese or Korean characters read with no space between them; `None`
/// with fewer than [`CELL_SAMPLE`] such pairs.
pub(crate) fn cell_width(lines: &[LineRead]) -> Option<f32> {
    let mut pitches: Vec<f32> = Vec::new();
    for l in lines {
        let w = l.ink.len() as f32;
        for pair in l.glyphs.windows(2) {
            if let [a, b] = pair
                && a.text.chars().all(square)
                && b.text.chars().all(square)
                && !a.text.is_empty()
                && !b.text.is_empty()
            {
                pitches.push((b.centre() - a.centre()) * w);
            }
        }
    }
    if pitches.len() < CELL_SAMPLE {
        return None;
    }
    pitches.sort_by(f32::total_cmp);
    pitches.get(pitches.len() / 2).copied()
}

/// Neighbouring pairs of square characters a page needs before its cell width is measured.
const CELL_SAMPLE: usize = 8;

/// Latin letters and digits set in full-width cells ("全角ＡＢＣ１２３", a cell apart), read as their
/// usual forms, are the full-width forms (U+FF01 to U+FF5E), without spaces between them; and
/// katakana set in half-width cells ("ｱｲｳｴｵ", half a cell apart), read as full-width katakana, are
/// the half-width forms, also where a look-alike was read among them ("7" for "ｱ", "I" for "ｴ").
/// `cell` is the page's cell width ([`cell_width`]); runs of at least three characters, next to a
/// square character for the full-width ones.
pub(crate) fn cell_widths(line: &mut LineRead, cell: f32) {
    let w = line.ink.len() as f32;
    if w <= 0.0 || cell <= 0.0 || !line.glyphs.iter().any(|g| g.text.chars().any(square)) {
        return;
    }
    let shown: Vec<usize> = (0..line.glyphs.len()).filter(|&i| line.glyphs.get(i).is_some_and(|g| !g.is_space())).collect();
    let text = |i: usize| line.glyphs.get(i).map_or("", |g| g.text.as_str());
    let at = |i: usize| line.glyphs.get(i).map_or(0.0, |g| g.centre() * w);
    let one = |i: usize| -> Option<char> {
        let mut c = text(i).chars();
        match (c.next(), c.next()) {
            (Some(x), None) => Some(x),
            _ => None,
        }
    };
    let ascii = |i: usize| one(i).is_some_and(|c| c.is_ascii_alphanumeric());
    let kana = |i: usize| one(i).is_some_and(|c| KATAKANA.contains(c));
    let kana_like = |i: usize| kana(i) || matches!(one(i), Some('7' | 'I' | 'l' | '1'));
    // Runs of neighbours (in `shown`) that `member` accepts, a cell apart (`full`) or half a cell.
    let runs = |member: &dyn Fn(usize) -> bool, full: bool| -> Vec<Vec<usize>> {
        let (lo, hi) = if full { (0.8, 1.3) } else { (0.3, 0.7) };
        let mut out: Vec<Vec<usize>> = Vec::new();
        let mut run: Vec<usize> = Vec::new();
        for k in 0..shown.len() {
            let Some(&i) = shown.get(k) else { continue };
            if !member(i) {
                if run.len() >= 3 {
                    out.push(std::mem::take(&mut run));
                }
                run.clear();
                continue;
            }
            match run.last() {
                Some(&p) if (lo..=hi).contains(&((at(i) - at(p)) / cell)) => run.push(i),
                _ => {
                    if run.len() >= 3 {
                        out.push(std::mem::take(&mut run));
                    }
                    run = vec![i];
                }
            }
        }
        if run.len() >= 3 {
            out.push(run);
        }
        out
    };
    let mut new_text: Vec<(usize, String)> = Vec::new();
    let mut drop: Vec<usize> = Vec::new();
    // A letter with another half a cell or less after it is a half-width one ("１２３ ABC123").
    let next_close = |i: usize| {
        let after = shown.iter().position(|&x| x == i).and_then(|p| shown.get(p + 1)).copied();
        after.is_some_and(|j| ascii(j) && (at(j) - at(i)) / cell < 0.7)
    };
    for mut run in runs(&ascii, true) {
        while run.last().is_some_and(|&i| next_close(i)) {
            run.pop();
        }
        if run.len() < 3 {
            continue;
        }
        let (Some(&first), Some(&last)) = (run.first(), run.last()) else { continue };
        // Next to a square character, a cell away.
        let near = |k: usize, step: isize| {
            let pos = shown.iter().position(|&x| x == k).and_then(|p| p.checked_add_signed(step)).and_then(|p| shown.get(p)).copied();
            pos.is_some_and(|j| text(j).chars().all(square) && !text(j).is_empty() && (at(j) - at(k)).abs() <= 1.3 * cell)
        };
        if !near(first, -1) && !near(last, 1) {
            continue;
        }
        for &i in &run {
            if let Some(c) = one(i).and_then(|c| char::from_u32(c as u32 + 0xFEE0)) {
                new_text.push((i, c.to_string()));
            }
        }
        drop.extend((first..last).filter(|&i| line.glyphs.get(i).is_some_and(Glyph::is_space)));
    }
    for run in runs(&kana_like, false) {
        if run.iter().filter(|&&i| kana(i)).count() < 2 {
            continue;
        }
        for &i in &run {
            let half = match one(i) {
                Some('7') => Some('ｱ'),
                Some('I' | 'l' | '1') => Some('ｴ'),
                Some(c) => half_width_kana(c),
                None => None,
            };
            if let Some(h) = half {
                new_text.push((i, h.to_string()));
            }
        }
    }
    if new_text.is_empty() {
        return;
    }
    for (i, t) in new_text {
        if let Some(g) = line.glyphs.get_mut(i) {
            g.text = t;
        }
    }
    let old = std::mem::take(&mut line.glyphs);
    line.glyphs = old.into_iter().enumerate().filter(|(i, _)| !drop.contains(i)).map(|(_, g)| g).collect();
}

/// Check boxes in front of their labels ("☐ Family", "☐ Other:"): a square read on its own before
/// a word is a ballot box (U+2610), not the white square of mathematics (U+25A1, "lemma. □"); and a
/// lone final-form Hebrew letter on a line with no other Hebrew ("ם Newspaper": the Hebrew pack
/// reading a box nobody else read) is one too (a final form never stands alone); a tick read alone
/// before a label on a line with other boxes is a ticked box (U+2611, "☑ Friend").
pub(crate) fn check_boxes(line: &mut LineRead) {
    use crate::mixed::{Writing, writing};
    let words = word_ranges(&line.glyphs);
    let text = |(a, b): (usize, usize)| -> String { line.glyphs.get(a..b).unwrap_or(&[]).iter().map(|g| g.text.as_str()).collect() };
    let final_form = |t: &str| matches!(t, "ם" | "ן" | "ך" | "ף" | "ץ");
    // Hebrew elsewhere on the line: the letters are Hebrew after all.
    let hebrew = words.iter().any(|&w| {
        let t = text(w);
        !final_form(&t) && t.chars().any(|c| writing(c) == Some(Writing::Hebrew))
    });
    let mut boxes: Vec<(usize, &str)> = Vec::new();
    for (k, &w) in words.iter().enumerate() {
        let t = text(w);
        let lone_final = !hebrew && final_form(&t);
        // Before a word with letters.
        let label = words.get(k + 1).is_some_and(|&n| text(n).chars().any(char::is_alphabetic));
        if (t == "□" || lone_final) && label {
            boxes.push((w.0, "☐"));
        }
    }
    // A tick read alone before a label, on a line with other boxes, is a ticked box ("V Individual
    // ☐ Family": the model reads the tick and not the square around it).
    let other_boxes = !boxes.is_empty() || words.iter().any(|&w| matches!(text(w).as_str(), "☐" | "☑" | "☒"));
    for (k, &w) in words.iter().enumerate() {
        let label = words.get(k + 1).is_some_and(|&n| text(n).chars().any(char::is_alphabetic));
        if other_boxes && label && matches!(text(w).as_str(), "V" | "v" | "✓" | "✔" | "√") && w.1 == w.0 + 1 {
            boxes.push((w.0, "☑"));
        }
    }
    for (i, b) in boxes {
        if let Some(g) = line.glyphs.get_mut(i) {
            g.text = b.into();
        }
    }
}

/// Tamil vowel signs written in two parts, either side of the consonant (ொ is ெ before it and ா
/// after it), as one character in logical order, as Unicode composes them: a model reading the two
/// parts as two characters ("ெ" "ா"), or the whole sign and then its right part again ("தொான்"
/// for "தொன்"), gives one sign; and the vowel letter ஔ, which prints as ஒ followed by ள, read as
/// those two letters on their own ("ஒள" between spaces), is ஔ.
pub(crate) fn join_vowel_signs(line: &mut LineRead) {
    if !line.glyphs.iter().any(|g| g.text.chars().any(|c| ('\u{0B80}'..='\u{0BFF}').contains(&c))) {
        return;
    }
    let old = std::mem::take(&mut line.glyphs);
    let mut out: Vec<Glyph> = Vec::with_capacity(old.len());
    for g in old {
        let joined = match (out.last().map(|p| p.text.as_str()), g.text.as_str()) {
            // The whole sign, then its right part again.
            (Some("\u{0BCA}" | "\u{0BCB}"), "\u{0BBE}") | (Some("\u{0BCC}"), "\u{0BD7}") => Some(None),
            (Some("\u{0BC6}"), "\u{0BBE}") => Some(Some("\u{0BCA}")),
            (Some("\u{0BC7}"), "\u{0BBE}") => Some(Some("\u{0BCB}")),
            (Some("\u{0BC6}"), "\u{0BD7}") => Some(Some("\u{0BCC}")),
            _ => None,
        };
        match joined {
            Some(None) => {}
            Some(Some(sign)) => {
                if let Some(p) = out.last_mut() {
                    p.text = sign.to_string();
                    p.fu1 = p.fu1.max(g.fu1);
                    p.prob = p.prob.min(g.prob);
                }
            }
            None => out.push(g),
        }
    }
    // ஒ ள alone between spaces: ஔ.
    let word_edge = |g: Option<&Glyph>| g.is_none_or(Glyph::is_space);
    let mut i = 0;
    while i + 1 < out.len() {
        let pair = out.get(i).map(|g| g.text.as_str()) == Some("\u{0B92}") && out.get(i + 1).map(|g| g.text.as_str()) == Some("\u{0BB3}");
        if pair && word_edge(i.checked_sub(1).and_then(|k| out.get(k))) && word_edge(out.get(i + 2)) {
            let second = out.remove(i + 1);
            if let Some(p) = out.get_mut(i) {
                p.text = "\u{0B94}".into();
                p.fu1 = p.fu1.max(second.fu1);
                p.prob = p.prob.min(second.prob);
            }
        }
        i += 1;
    }
    line.glyphs = out;
    line.confidence = confidence(&line.glyphs);
}

/// A full stop is at most this wide (a fraction of the cut's height)…
const STOP_WIDE: f32 = 0.2;
/// …and this tall, with its bottom this close to the line's baseline…
const STOP_TALL: f32 = 0.25;
const STOP_BASELINE: f32 = 0.1;
/// …and this close to the word it ends.
const STOP_NEAR: f32 = 0.8;
/// A dot this close to a letter read (a fraction of the line height) may be the letter's own.
const STOP_LETTER: f32 = 0.12;
/// A colon is at most this tall (two dots over each other, as tall as a small letter).
const COLON_TALL: f32 = 0.5;

/// Put back the full stops (and colons: two dots over each other, [`LineRead::holes`]) a model
/// left unread: a small dot of ink on the line's baseline, clear of
/// every character read and close to a word (Arabic models give a full stop too little
/// probability to read it: "بالعالم." read "بالعالم"). Only after Arabic and Hebrew words: the
/// other models read full stops, and on a speckled page a speck by a word would pass for one.
pub(crate) fn add_full_stops(line: &mut LineRead) {
    let width = line.rows.len();
    if width == 0 || !line.glyphs.iter().any(|g| !g.is_space()) {
        return;
    }
    let (h, w) = (HEIGHT as f32, width as f32);
    let inked = |r: &(u8, u8)| r.0 != u8::MAX;
    let mut bottoms: Vec<u8> = line.rows.iter().filter(|r| inked(r)).map(|r| r.1).collect();
    if bottoms.is_empty() {
        return;
    }
    bottoms.sort_unstable();
    // Most columns of ink end on the baseline.
    let base = f32::from(bottoms.get(bottoms.len() / 2).copied().unwrap_or(0));
    // Blobs: runs of columns with ink, apart by at least two columns of paper.
    let mut blobs: Vec<(usize, usize, u8, u8)> = Vec::new();
    let mut x = 0;
    while x < width {
        if !line.rows.get(x).is_some_and(inked) {
            x += 1;
            continue;
        }
        let (start, mut end, mut top, mut bottom) = (x, x, u8::MAX, 0u8);
        let mut gap = 0;
        while x < width && gap < 2 {
            match line.rows.get(x) {
                Some(r) if inked(r) => {
                    (end, top, bottom, gap) = (x, top.min(r.0), bottom.max(r.1), 0);
                }
                _ => gap += 1,
            }
            x += 1;
        }
        blobs.push((start, end + 1, top, bottom));
    }
    let shown: Vec<(usize, f32)> = line.glyphs.iter().enumerate().filter(|(_, g)| !g.is_space()).map(|(i, g)| (i, g.centre() * w)).collect();
    let mut stops: Vec<(usize, bool, f32, &str)> = Vec::new();
    for (x0, x1, top, bottom) in blobs {
        let (bw, bh) = ((x1 - x0) as f32, f32::from(bottom.saturating_sub(top)) + 1.0);
        let centre = (x0 + x1) as f32 / 2.0;
        if bw > STOP_WIDE * h || (f32::from(bottom) - base).abs() > STOP_BASELINE * h {
            continue;
        }
        // A colon: two dots, one over the other, no taller than a small letter.
        let split = (x0..x1).filter(|&x| line.holes.get(x).copied().unwrap_or(false)).count();
        let mark = if bh <= STOP_TALL * h {
            "."
        } else if bh <= COLON_TALL * h && 2 * split >= x1 - x0 {
            ":"
        } else {
            continue;
        };
        // Read already: punctuation read within a quarter of a line height of where it is, or a
        // letter (whose dot it may be) within an eighth.
        let near = |(i, c): &(usize, f32)| {
            let letter = line.glyphs.get(*i).is_some_and(|g| g.text.chars().any(char::is_alphanumeric));
            (c - centre).abs() < if letter { STOP_LETTER } else { 0.25 } * h + bw / 2.0
        };
        if shown.iter().any(near) {
            continue;
        }
        // The word it ends: right to left, the word on its right when one is near (the next word
        // may be nearer, across a narrow space), else the nearest.
        let nearest = |right: bool| {
            shown
                .iter()
                .filter(|(_, c)| !right || *c > centre)
                .filter(|(_, c)| (c - centre).abs() <= STOP_NEAR * h)
                .min_by(|a, b| (a.1 - centre).abs().total_cmp(&(b.1 - centre).abs()))
                .copied()
        };
        let Some((j, c)) = nearest(true).or_else(|| nearest(false)) else { continue };
        let Some(word) = line.glyphs.get(j) else { continue };
        let ends_sentence =
            word.text.chars().all(|ch| matches!(crate::mixed::writing(ch), Some(crate::mixed::Writing::Arabic | crate::mixed::Writing::Hebrew)));
        if ends_sentence {
            stops.push((j, centre > c, centre / w, mark));
        }
    }
    if stops.is_empty() {
        return;
    }
    let old = std::mem::take(&mut line.glyphs);
    for (i, g) in old.into_iter().enumerate() {
        let stop = |fu: f32, mark: &str| Glyph { text: mark.into(), fu0: fu, fu1: fu, prob: 0.9 };
        for &(_, _, fu, mark) in stops.iter().filter(|s| s.0 == i && !s.1) {
            line.glyphs.push(stop(fu, mark));
        }
        line.glyphs.push(g);
        for &(_, _, fu, mark) in stops.iter().filter(|s| s.0 == i && s.1) {
            line.glyphs.push(stop(fu, mark));
        }
    }
}

/// Parts of a line cut out for other models to read ([`crate::mixed`]) are widened to the paper
/// between words, at most this many line heights each way: a cut through a word reads as two
/// halves ("py" + "сский" for "русский").
const SNAP_REACH: f32 = 2.0;

/// `span` (fractions along the cut) widened, each end to the middle of the nearest gap between
/// words ([`WORD_GAP_MIN`] of paper in [`LineRead::core`]) outside it, or to the end of the line,
/// within [`SNAP_REACH`] line heights; an end already in such a gap, or with none in reach, stays.
pub(crate) fn snap_to_gaps(line: &LineRead, span: (f32, f32)) -> (f32, f32) {
    let width = line.core.len();
    if width == 0 {
        return span;
    }
    let w = width as f32;
    let min_gap = (WORD_GAP_MIN * HEIGHT as f32).ceil() as usize;
    // The gaps: runs of paper at least that wide, in pixels.
    let mut gaps: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    for x in 0..=width {
        let paper = line.core.get(x).is_some_and(|d| *d < PAPER);
        match (paper, start) {
            (true, None) => start = Some(x),
            (false, Some(s)) => {
                if x - s >= min_gap {
                    gaps.push((s, x));
                }
                start = None;
            }
            _ => {}
        }
    }
    let reach = SNAP_REACH * HEIGHT as f32;
    let (a, b) = ((span.0.clamp(0.0, 1.0) * w), (span.1.clamp(0.0, 1.0) * w));
    let inside = |x: f32| gaps.iter().any(|&(s, e)| (s as f32..=e as f32).contains(&x));
    let mid = |(s, e): (usize, usize)| (s + e) as f32 / 2.0;
    let left = if inside(a) {
        a
    } else {
        match gaps.iter().rev().find(|g| mid(**g) <= a) {
            Some(&g) if a - mid(g) <= reach => mid(g),
            None if a <= reach => 0.0,
            _ => a,
        }
    };
    let right = if inside(b) {
        b
    } else {
        match gaps.iter().find(|g| mid(**g) >= b) {
            Some(&g) if mid(g) - b <= reach => mid(g),
            None if w - b <= reach => w,
            _ => b,
        }
    };
    (left / w, right / w)
}

/// Unread ink wider than this (a fraction of the line height, about a digit's width) is worth a
/// second look.
const UNREAD: f32 = 0.3;

/// Ink in a line (fractions along its cut, with a little margin) where nothing was read: more
/// than about a digit's width of it (digits or Latin words a script's model skipped, words in a
/// script the model doesn't read).
pub(crate) fn unread_ink(line: &LineRead) -> Vec<(f32, f32)> {
    merge(unread_px(line), line.ink.len())
}

/// [`unread_ink`] in pixels of the cut.
fn unread_px(line: &LineRead) -> Vec<(f32, f32)> {
    let width = line.ink.len();
    let h = HEIGHT as f32;
    // A glyph is read at one time step (8 pixels) somewhere within its character.
    let margin = 0.3 * h;
    let w = width as f32;
    let shown: Vec<(f32, f32)> = line.glyphs.iter().filter(|g| !g.is_space()).map(|g| (g.fu0 * w - margin, g.fu1 * w + margin)).collect();
    let unread = |x: usize| line.ink.get(x).is_some_and(|d| *d > 0.5) && !shown.iter().any(|(a, b)| (*a..=*b).contains(&(x as f32 + 0.5)));
    let mut spans: Vec<(f32, f32)> = Vec::new();
    // Runs of unread ink, allowing the gaps between characters.
    let (mut start, mut last, mut count) = (None::<usize>, 0usize, 0usize);
    for x in 0..=width {
        let on = x < width && unread(x);
        if on {
            if start.is_some_and(|_| x - last > (0.4 * h) as usize) {
                if count as f32 > UNREAD * h {
                    spans.push((start.unwrap_or(0) as f32, last as f32 + 1.0));
                }
                (start, count) = (None, 0);
            }
            start.get_or_insert(x);
            last = x;
            count += 1;
        }
        if x == width && count as f32 > UNREAD * h {
            spans.push((start.unwrap_or(0) as f32, last as f32 + 1.0));
        }
    }
    spans
}

/// Spans in pixels of a cut `width` wide as fractions of it, each with a little margin, joined
/// where they touch.
fn merge(spans: Vec<(f32, f32)>, width: usize) -> Vec<(f32, f32)> {
    if width == 0 {
        return Vec::new();
    }
    let w = width as f32;
    let pad = 0.25 * HEIGHT as f32;
    let mut spans: Vec<(f32, f32)> = spans.into_iter().map(|(a, b)| (((a - pad) / w).clamp(0.0, 1.0), ((b + pad) / w).clamp(0.0, 1.0))).collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f32, f32)> = Vec::new();
    for s in spans {
        match out.last_mut() {
            Some(l) if s.0 <= l.1 => l.1 = l.1.max(s.1),
            _ => out.push(s),
        }
    }
    out
}

/// The parts of a line (fractions along its cut) worth a second look by the main model: ink
/// where nothing was read ([`unread_ink`]), and words in which Latin letters or digits were read.
/// Each part has a little margin, and parts that touch are joined.
pub(crate) fn second_look(line: &LineRead) -> Vec<(f32, f32)> {
    let width = line.ink.len();
    if width == 0 {
        return Vec::new();
    }
    let w = width as f32;
    let mut spans = unread_px(line);
    for r in runs(&line.glyphs) {
        if r.text.chars().any(|c| c.is_ascii_alphanumeric()) {
            spans.push((r.fu0 * w, r.fu1 * w));
        }
    }
    merge(spans, width)
}

/// A part of a line read on its own: its span (fractions of the line's cut) and the reading of
/// the part's own cut.
pub(crate) type Part = ((f32, f32), LineRead);

/// The main model's readings of parts of a line as one reading of the line.
pub(crate) fn join_parts(parts: &[Part]) -> LineRead {
    let mut glyphs = Vec::new();
    for ((a, b), read) in parts {
        let k = b - a;
        let edge = |fu: f32| Glyph { text: " ".into(), fu0: fu, fu1: fu, prob: 1.0 };
        glyphs.push(edge(*a));
        glyphs.extend(read.glyphs.iter().map(|g| Glyph { text: g.text.clone(), fu0: a + g.fu0 * k, fu1: a + g.fu1 * k, prob: g.prob }));
        glyphs.push(edge(*b));
    }
    LineRead { confidence: confidence(&glyphs), glyphs, ink: Vec::new(), core: Vec::new(), rows: Vec::new(), holes: Vec::new() }
}

/// Characters a script's model and the main model both read, in which a second opinion is
/// trusted: digits, the Latin alphabet and the punctuation around numbers.
fn neutral(c: char) -> bool {
    c.is_ascii_alphanumeric() || ".,:;%$€£+-/()#&@'!?*_=".contains(c)
}

/// Whether `c` is a letter of the Latin alphabet, with or without accents.
fn latin(c: char) -> bool {
    c.is_ascii_alphabetic() || (c.is_alphabetic() && matches!(c as u32, 0xC0..=0x24F | 0x1E00..=0x1EFF))
}

/// A run of glyphs between spaces: indices into the glyph list, its extent, text and mean
/// probability.
struct Run {
    range: std::ops::Range<usize>,
    fu0: f32,
    fu1: f32,
    text: String,
    prob: f32,
}

fn runs(glyphs: &[Glyph]) -> Vec<Run> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for i in 0..=glyphs.len() {
        let space = glyphs.get(i).is_none_or(Glyph::is_space);
        match (start, space) {
            (None, false) => start = Some(i),
            (Some(s), true) => {
                let g = glyphs.get(s..i).unwrap_or(&[]);
                if let (Some(first), Some(last)) = (g.first(), g.last()) {
                    out.push(Run {
                        range: s..i,
                        fu0: first.fu0,
                        fu1: last.fu1,
                        text: g.iter().map(|x| x.text.as_str()).collect(),
                        prob: g.iter().map(|x| x.prob).sum::<f32>() / g.len() as f32,
                    });
                }
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// A word of the main model's is merged into a script's reading from this probability.
const SECOND_MIN: f32 = 0.85;
/// A word of Latin letters only, where the script's model read nothing, needs more.
const SECOND_MIN_LETTERS: f32 = 0.93;

/// How a line was settled between a script's model and the main model.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Settled {
    /// The script's reading, with the main model's digits and Latin words merged in.
    Script(LineRead),
    /// The main model's reading, where the script's model read nothing (a line of numbers).
    Main(LineRead),
}

/// Combine a script's model's reading of a line (`primary`) with the main model's reading of its
/// [`second_look`] parts (`second`, joined by [`join_parts`]):
/// - where the script's model read nothing at all, the main model's reading stands;
/// - otherwise the main model's digits and Latin words fill the places the script's model left
///   unread, and replace the script's words that mix Latin letters or digits with its own letters
///   (a Russian model reading "Windows" with a Cyrillic о; "२1" for "21").
pub(crate) fn settle(primary: &LineRead, second: &LineRead) -> Settled {
    let shown = |l: &LineRead| l.glyphs.iter().filter(|g| !g.is_space()).count();
    if shown(primary) == 0 {
        return if shown(second) > 0 { Settled::Main(second.clone()) } else { Settled::Script(primary.clone()) };
    }
    let p_runs = runs(&primary.glyphs);
    let tolerance = if primary.ink.is_empty() { 0.0 } else { 0.3 * HEIGHT as f32 / primary.ink.len() as f32 };
    let mut drop = vec![false; primary.glyphs.len()];
    let mut add: Vec<Glyph> = Vec::new();
    for m in runs(&second.glyphs) {
        if !m.text.chars().all(neutral) || m.prob < SECOND_MIN {
            continue;
        }
        // The script's words with glyphs inside this one (or within a third of a character of
        // it: where a model places a glyph varies), with how much of each lies inside it. A word
        // whose glyphs are all outside, on either side, has a gap the script's model skipped: it
        // ran two words together over the digits.
        let (a, b) = (m.fu0 - tolerance, m.fu1 + tolerance);
        let overlapping: Vec<(&Run, f32)> = p_runs
            .iter()
            .filter_map(|p| {
                let inside = (p.fu1.min(m.fu1) - p.fu0.max(m.fu0)).max(0.0);
                let centres = primary.glyphs.get(p.range.clone()).unwrap_or(&[]).iter().any(|g| (a..=b).contains(&g.centre()));
                centres.then(|| (p, inside / (p.fu1 - p.fu0).max(1e-6)))
            })
            .collect();
        let replace = if overlapping.is_empty() {
            // A gap: what the script's model skipped.
            !m.text.chars().all(|c| c.is_ascii_alphabetic()) || m.prob >= SECOND_MIN_LETTERS
        } else {
            overlapping.iter().all(|(p, inside)| {
                let ascii = p.text.chars().any(|c| c.is_ascii_alphanumeric());
                // Digits or Latin letters run together with the script's own letters or digits
                // (accented Latin letters are not another script).
                let mixed = ascii && p.text.chars().any(|c| (c.is_alphanumeric() && !latin(c)) || (c.is_numeric() && !c.is_ascii_digit()));
                let same_length = m.text.chars().count() + 1 >= p.text.chars().count();
                *inside >= 0.5 && same_length && (mixed || (ascii && p.text.chars().all(neutral) && m.prob > p.prob))
            })
        };
        if !replace {
            continue;
        }
        for (p, _) in &overlapping {
            for i in p.range.clone() {
                if let Some(d) = drop.get_mut(i) {
                    *d = true;
                }
            }
        }
        // As a word of its own: spaces either side.
        let edge = |fu: f32| Glyph { text: " ".into(), fu0: fu, fu1: fu, prob: 1.0 };
        add.push(edge(m.fu0 - 1e-4));
        let mut word: Vec<Glyph> = second.glyphs.get(m.range.clone()).unwrap_or(&[]).to_vec();
        // A danda the script's model read at the end of the word, which the main model (whose list
        // lacks it) read as a look-alike ("12345।" read "123451"), stays.
        let danda = overlapping.iter().filter_map(|(p, _)| p.text.chars().last()).find(|c| matches!(c, '।' | '॥'));
        if let (Some(d), Some(last)) = (danda, word.last_mut())
            && matches!(last.text.as_str(), "1" | "l" | "I" | "|" | "!")
        {
            last.text = d.to_string();
        }
        add.extend(word);
        add.push(edge(m.fu1 + 1e-4));
    }
    let mut glyphs: Vec<Glyph> = primary.glyphs.iter().zip(&drop).filter(|(_, d)| !**d).map(|(g, _)| g.clone()).chain(add).collect();
    glyphs.sort_by(|a, b| a.fu0.total_cmp(&b.fu0));
    let confidence = confidence(&glyphs);
    Settled::Script(LineRead {
        glyphs,
        confidence,
        ink: primary.ink.clone(),
        core: primary.core.clone(),
        rows: primary.rows.clone(),
        holes: primary.holes.clone(),
    })
}

/// Lines read with less mean confidence than [`MIN_CONFIDENCE`] are dropped (noise, pictures,
/// rules).
pub(crate) fn kept(line: &LineRead) -> bool {
    line.confidence >= MIN_CONFIDENCE && line.glyphs.iter().any(|g| !g.is_space())
}

pub(crate) struct Recognizer {
    model: rten::Model,
    dict: Vec<String>,
    /// Which output classes are neither Latin letters nor digits ([`Recognizer::read_without_latin`]).
    latinless: Vec<bool>,
    /// Reads single words, in logical order ([`Recognizer::word_by_word`]).
    words: bool,
}

/// What [`Recognizer::read_cuts`] measures of a cut's ink: [`LineRead::ink`], [`LineRead::core`]
/// and [`LineRead::rows`].
type Profiles = (Vec<f32>, Vec<f32>, Vec<(u8, u8)>, Vec<bool>);

/// A gap in a line wider than this (pixels of the cut, which is [`HEIGHT`] high) separates words.
const WORD_GAP: usize = 10;
/// Most words read in one line by a word-by-word model.
const MAX_WORDS: usize = 256;
/// How wide (pixels of the cut) a character a word-by-word model read is placed: about a step of
/// the line models' output.
const GLYPH_STEP: f32 = 8.0;
/// Words read as parts of a number, at most this far apart (pixels of the cut, padding included),
/// are read again together ([`Recognizer::join_numbers`]).
const NUMBER_GAP: usize = 2 * WORD_GAP;
/// What a number holds besides digits ("12/10/2026", "1,250.75", "10:30", "45%").
const NUMBER_MARKS: &str = ".,:/-%+";
/// A word of a line: the line's number and the word's span (fractions along its cut).
type WordSpan = (usize, (f32, f32));

/// The words of a line, from its ink profile: runs of inked columns between gaps wider than
/// [`WORD_GAP`], with a little paper either side (pixels of the cut).
fn word_spans(ink: &[f32]) -> Vec<(usize, usize)> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let (mut start, mut last) = (None::<usize>, 0usize);
    for (x, d) in ink.iter().enumerate() {
        if *d <= 0.3 {
            continue;
        }
        if let Some(s) = start
            && x - last > WORD_GAP
        {
            spans.push((s, last));
            start = None;
        }
        start.get_or_insert(x);
        last = x;
    }
    if let Some(s) = start {
        spans.push((s, last));
    }
    spans.into_iter().take(MAX_WORDS).map(|(a, b)| (a.saturating_sub(4), (b + 5).min(ink.len()))).collect()
}

/// The letters of a word read on its own (`visual`, in visual order), placed in `line` over the
/// word's ink within `span` (not the paper the cut carries either side): each as narrow as a step
/// of the other models' readings, at the middle of its share, so its words lie and weigh as theirs
/// do where readings of a part are compared ([`crate::mixed`]).
fn place_word(line: &mut LineRead, span: (f32, f32), visual: &[char], prob: f32) {
    let w = line.ink.len().max(1) as f32;
    let px = |f: f32| ((f * w).max(0.0) as usize).min(line.ink.len());
    let inked: Vec<usize> = (px(span.0)..px(span.1)).filter(|&x| line.ink.get(x).is_some_and(|d| *d > 0.3)).collect();
    let (a, b) = match (inked.first(), inked.last()) {
        (Some(&x0), Some(&x1)) => (x0 as f32 / w, (x1 + 1) as f32 / w),
        _ => span,
    };
    let step = (b - a) / visual.len().max(1) as f32;
    let narrow = step.min(GLYPH_STEP / w);
    for (k, c) in visual.iter().enumerate() {
        let centre = a + (k as f32 + 0.5) * step;
        line.glyphs.push(Glyph { text: c.to_string(), fu0: centre - narrow / 2.0, fu1: centre + narrow / 2.0, prob });
    }
}

/// Whether a reading has a word of letters with a digit or two among them, side by side ("py6.",
/// "Bce3"): look-alikes of another alphabet's letters, mostly (not a number with a letter or two
/// in it: "0x80070005").
pub(crate) fn letters_and_digits(read: &LineRead) -> bool {
    runs(&read.glyphs).iter().any(|r| {
        let chars: Vec<char> = r.text.chars().collect();
        let side_by_side =
            chars.windows(2).any(|w| matches!(w, [x, y] if (x.is_alphabetic() && y.is_ascii_digit()) || (x.is_ascii_digit() && y.is_alphabetic())));
        let (letters, digits) = (chars.iter().filter(|c| c.is_alphabetic()).count(), chars.iter().filter(|c| c.is_ascii_digit()).count());
        side_by_side && digits < letters
    })
}

/// Whether a word-by-word model's reading is (part of) a number: digits, with the marks numbers
/// hold ([`NUMBER_MARKS`]).
fn numeric(r: &LineRead) -> bool {
    let t: String = r.glyphs.iter().filter(|g| !g.is_space()).map(|g| g.text.as_str()).collect();
    t.chars().any(|c| c.is_ascii_digit()) && t.chars().all(|c| c.is_ascii_digit() || NUMBER_MARKS.contains(c))
}

/// The words of `words` (each a line and its span, fractions of the line's cut, `widths` pixels
/// wide), in runs to read together: neighbours in one line at most [`NUMBER_GAP`] apart whose
/// `reads` are both [`numeric`]; every other word on its own. Indices into `words`.
fn number_groups(words: &[WordSpan], reads: &[LineRead], widths: &[usize]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for k in 0..words.len() {
        let joins = k.checked_sub(1).is_some_and(|p| {
            let (Some((li, (_, b))), Some((lk, (a, _)))) = (words.get(p), words.get(k)) else { return false };
            let w = widths.get(*lk).copied().unwrap_or(1).max(1) as f32;
            li == lk && (a - b) * w <= NUMBER_GAP as f32 && reads.get(p).is_some_and(numeric) && reads.get(k).is_some_and(numeric)
        });
        match groups.last_mut() {
            Some(g) if joins => g.push(k),
            _ => groups.push(vec![k]),
        }
    }
    groups
}

impl Recognizer {
    pub fn new(model: rten::Model, dict: Vec<String>) -> Recognizer {
        // The blank, the list, the space. Digits go too: in a word of letters they are look-alikes
        // ("6" for "б").
        let latin = |s: &str| crate::mixed::writing_of([s]) == Some(crate::mixed::Writing::Latin) || s.chars().any(|c| c.is_ascii_digit());
        let latinless = std::iter::once(true).chain(dict.iter().map(|s| !latin(s))).chain(std::iter::once(true)).collect();
        Recognizer { model, dict, latinless, words: false }
    }

    /// Which output classes `keep` lets through (the blank always; the space never), for
    /// [`Recognizer::read_allowed`].
    pub fn mask(&self, keep: impl Fn(&str) -> bool) -> Vec<bool> {
        std::iter::once(true).chain(self.dict.iter().map(|s| keep(s))).chain(std::iter::once(false)).collect()
    }

    /// Read each cut of `img` as a whole, with only the classes `allowed` lets through
    /// ([`Recognizer::mask`]; a word-by-word model too).
    pub fn read_allowed(&self, img: &Rgb, crops: &[Crop], allowed: &[bool]) -> Result<Vec<LineRead>, String> {
        self.read_cuts(img, crops, Some(allowed))
    }

    /// Read each cut of `img` with no Latin letters or digits allowed: a Cyrillic or Greek pack
    /// asked for the word in its own alphabet where it read look-alikes ("py6." for "руб."). A
    /// word-by-word model reads as [`Recognizer::read`] does.
    pub fn read_without_latin(&self, img: &Rgb, crops: &[Crop]) -> Result<Vec<LineRead>, String> {
        if self.words {
            return self.read(img, crops);
        }
        self.read_cuts(img, crops, Some(&self.latinless))
    }

    /// The model reads one word at a time and gives it in logical order (the Hebrew pack): each
    /// line is cut into words at the gaps in its ink, each word read on its own, and its letters
    /// spread over the word in visual order, as the other models give them.
    pub fn word_by_word(mut self) -> Recognizer {
        self.words = true;
        self
    }

    /// Read each cut of `img`.
    pub fn read(&self, img: &Rgb, crops: &[Crop]) -> Result<Vec<LineRead>, String> {
        let lines = self.read_cuts(img, crops, None)?;
        if !self.words {
            return Ok(lines);
        }
        // Each line's words, as cuts of their own.
        let mut words: Vec<(usize, (f32, f32))> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let w = l.ink.len().max(1) as f32;
            words.extend(word_spans(&l.ink).into_iter().map(|(a, b)| (i, (a as f32 / w, b as f32 / w))));
        }
        let cuts: Vec<Crop> = words.iter().filter_map(|(i, (a, b))| crops.get(*i).map(|c| c.sub(*a, *b))).collect();
        let reads = self.read_cuts(img, &cuts, None)?;
        let (words, reads) = self.join_numbers(img, crops, &lines, words, reads)?;
        let mut out: Vec<LineRead> = lines
            .into_iter()
            .map(|l| LineRead { glyphs: Vec::new(), confidence: 0.0, ink: l.ink, core: l.core, rows: l.rows, holes: l.holes })
            .collect();
        for ((i, (a, b)), read) in words.into_iter().zip(reads) {
            let shown: Vec<&Glyph> = read.glyphs.iter().filter(|g| !g.is_space()).collect();
            if shown.is_empty() {
                continue;
            }
            let text: String = shown.iter().map(|g| g.text.as_str()).collect();
            let prob = shown.iter().map(|g| g.prob).sum::<f32>() / shown.len() as f32;
            // Logical order to visual (the same turn takes either to the other).
            let visual: Vec<char> = visual_to_logical(&text).chars().collect();
            let Some(line) = out.get_mut(i) else { continue };
            if !line.glyphs.is_empty() {
                line.glyphs.push(Glyph { text: " ".into(), fu0: a, fu1: a, prob: 1.0 });
            }
            place_word(line, (a, b), &visual, prob);
        }
        for l in &mut out {
            l.confidence = confidence(&l.glyphs);
        }
        Ok(out)
    }

    /// Neighbouring words of a line read as parts of one number ("1", "2/1", "0/2026" for
    /// "12/10/2026": a "1" has wide side bearings, so the gaps beside it pass for gaps between
    /// words) are cut out together and read again as one; the joined reading replaces the parts
    /// when it too is a number.
    fn join_numbers(
        &self,
        img: &Rgb,
        crops: &[Crop],
        lines: &[LineRead],
        words: Vec<WordSpan>,
        reads: Vec<LineRead>,
    ) -> Result<(Vec<WordSpan>, Vec<LineRead>), String> {
        let widths: Vec<usize> = lines.iter().map(|l| l.ink.len()).collect();
        let groups = number_groups(&words, &reads, &widths);
        if groups.iter().all(|g| g.len() < 2) {
            return Ok((words, reads));
        }
        // Each run of two or more: the words' joined span and its cut.
        let joined: Vec<Option<(WordSpan, Crop)>> = groups
            .iter()
            .map(|g| {
                if g.len() < 2 {
                    return None;
                }
                let (first, last) = (words.get(*g.first()?)?, words.get(*g.last()?)?);
                let span = (first.0, (first.1.0, last.1.1));
                Some((span, crops.get(span.0)?.sub(span.1.0, span.1.1)))
            })
            .collect();
        let cuts: Vec<Crop> = joined.iter().flatten().map(|(_, c)| *c).collect();
        let mut again = self.read_cuts(img, &cuts, None)?.into_iter();
        let (mut out_words, mut out_reads) = (Vec::with_capacity(words.len()), Vec::with_capacity(reads.len()));
        for (g, j) in groups.iter().zip(joined) {
            let read = j.and_then(|(span, _)| Some((span, again.next()?)));
            match read {
                // One number: no space read inside it.
                Some((w, r)) if numeric(&r) && !r.glyphs.iter().any(Glyph::is_space) => {
                    out_words.push(w);
                    out_reads.push(r);
                }
                _ => {
                    for &k in g {
                        if let (Some(w), Some(r)) = (words.get(k), reads.get(k)) {
                            out_words.push(*w);
                            out_reads.push(r.clone());
                        }
                    }
                }
            }
        }
        Ok((out_words, out_reads))
    }

    /// Read each cut of `img` as a whole.
    fn read_cuts(&self, img: &Rgb, crops: &[Crop], allowed: Option<&[bool]>) -> Result<Vec<LineRead>, String> {
        let mut order: Vec<usize> = (0..crops.len()).collect();
        order.sort_by_key(|&i| crops.get(i).map_or(0, |c| c.width));
        let mut out: Vec<LineRead> = vec![LineRead::default(); crops.len()];
        for chunk in order.chunks(BATCH) {
            let padded = chunk.iter().filter_map(|&i| crops.get(i)).map(|c| c.width).max().unwrap_or(0).max(MIN_WIDTH);
            let n = chunk.len();
            let plane = HEIGHT * padded;
            // Padding is 0 after normalisation (mid grey), as the model was trained.
            let mut data = vec![0f32; n * 3 * plane];
            // Per line: how dark each column is (for the unread-ink test).
            let mut inks: Vec<Profiles> = Vec::with_capacity(n);
            for (b, crop) in chunk.iter().filter_map(|&i| crops.get(i)).enumerate() {
                let mut cols = vec![255f32; crop.width];
                let mut core = vec![255f32; crop.width];
                // Each pixel's luma, column by column, for where the ink is in each column.
                let mut lumas = vec![255u8; crop.width * HEIGHT];
                let mut hist = [0u32; 256];
                for y in 0..HEIGHT {
                    let fv = (y as f32 + 0.5) / HEIGHT as f32;
                    for x in 0..crop.width {
                        let (px, py) = crop.point((x as f32 + 0.5) / crop.width as f32, fv);
                        let [r, g, bl] = img.sample(px, py);
                        let luma = 0.299 * r + 0.587 * g + 0.114 * bl;
                        if let Some(c) = cols.get_mut(x) {
                            *c = c.min(luma);
                        }
                        if let Some(l) = lumas.get_mut(x * HEIGHT + y) {
                            *l = luma.clamp(0.0, 255.0) as u8;
                        }
                        if (CORE_FROM..CORE_TO).contains(&y)
                            && let Some(c) = core.get_mut(x)
                        {
                            *c = c.min(luma);
                        }
                        if let Some(h) = hist.get_mut(luma.clamp(0.0, 255.0) as usize) {
                            *h += 1;
                        }
                        for (c, val) in [bl, g, r].into_iter().enumerate() {
                            if let Some(d) = data.get_mut(b * 3 * plane + c * plane + y * padded + x) {
                                *d = val / 127.5 - 1.0;
                            }
                        }
                    }
                }
                // The paper: the 90th percentile.
                let total: u64 = hist.iter().map(|&h| u64::from(h)).sum();
                let mut seen = 0u64;
                let paper = hist
                    .iter()
                    .position(|&h| {
                        seen += u64::from(h);
                        seen as f64 >= 0.9 * total as f64
                    })
                    .unwrap_or(255) as f32;
                let darkest = cols.iter().copied().fold(paper, f32::min);
                // Ink: darker than halfway from the paper to the line's darkest.
                let dark = ((paper + darkest) / 2.0) as u8;
                let rows: Vec<(u8, u8)> = if paper - darkest < 40.0 {
                    vec![(u8::MAX, 0); crop.width]
                } else {
                    lumas
                        .chunks(HEIGHT)
                        .map(|col| {
                            let top = col.iter().position(|&l| l < dark);
                            let bottom = col.iter().rposition(|&l| l < dark);
                            match (top, bottom) {
                                (Some(t), Some(b)) => (t as u8, b as u8),
                                _ => (u8::MAX, 0),
                            }
                        })
                        .collect()
                };
                // Paper (at least two pixels of it) between the top and the bottom of a column's ink.
                let holes: Vec<bool> = lumas
                    .chunks(HEIGHT)
                    .zip(&rows)
                    .map(|(col, &(top, bottom))| {
                        let (mut run, mut best) = (0usize, 0usize);
                        for &l in col.get(usize::from(top)..=usize::from(bottom)).unwrap_or(&[]) {
                            run = if l < dark { 0 } else { run + 1 };
                            best = best.max(run);
                        }
                        best >= 2
                    })
                    .collect();
                inks.push((column_ink(&cols, paper, darkest), column_ink(&core, paper, darkest), rows, holes));
            }
            let input = NdTensor::try_from_data([n, 3, HEIGHT, padded], data).map_err(|e| format!("{e:?}"))?;
            let output = self.model.run_one(input.view().into(), None).map_err(|e| e.to_string())?;
            let seq: NdTensor<f32, 3> = output.try_into().map_err(|_| "the recognition model gave an unexpected output".to_string())?;
            let [_, steps, classes] = seq.shape();
            if classes != self.dict.len() + 2 {
                return Err(format!("the recognition model reads {} characters but its list has {}", classes.saturating_sub(2), self.dict.len()));
            }
            let all: Vec<f32> = seq.iter().copied().collect();
            for (b, &i) in chunk.iter().enumerate() {
                let Some(crop) = crops.get(i) else { continue };
                let Some(probs) = all.get(b * steps * classes..(b + 1) * steps * classes) else { continue };
                let glyphs = glyphs(&ctc_decode(probs, steps, classes, &self.dict, allowed), crop.width, steps, padded);
                let (ink, core, rows, holes) = inks.get(b).cloned().unwrap_or_default();
                if let Some(slot) = out.get_mut(i) {
                    *slot = LineRead { confidence: confidence(&glyphs), glyphs, ink, core, rows, holes };
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rten_imageproc::PointF;

    #[test]
    fn plain_character_lists_and_word_gaps() {
        assert_eq!(parse_list("א\nב\n'\n").unwrap(), ["א", "ב", "'"]);
        assert_eq!(parse_list("a\r\nb").unwrap(), ["a", "b"]);
        assert!(parse_list("").is_err() && parse_list("\n\n").is_err());
        // Ink: a word of 20 columns, a gap of 15, a word of 6 with a 3-column gap inside.
        let mut ink = vec![0.0f32; 60];
        ink[5..25].iter_mut().for_each(|d| *d = 1.0);
        ink[40..43].iter_mut().for_each(|d| *d = 1.0);
        ink[46..49].iter_mut().for_each(|d| *d = 1.0);
        assert_eq!(word_spans(&ink), [(1, 29), (36, 53)]);
        assert!(word_spans(&[0.0; 10]).is_empty());
        assert_eq!(word_spans(&[1.0; 3]), [(0, 3)]);
    }

    #[test]
    fn parses_plain_and_quoted_items_up_to_the_end_of_the_list() {
        let yml = "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - '!'\n  - ''''\n  - a\n  - é\n  - \\\n  - '0'\nOther: 1\n";
        assert_eq!(parse_dict(yml).unwrap(), ["!", "'", "a", "é", "\\", "0"]);
        assert!(parse_dict("PostProcess:\n  name: x\n").is_err());
        assert!(parse_dict("character_dict:\nnext: 1\n").is_err());
    }

    fn one_hot(seq: &[usize], classes: usize) -> Vec<f32> {
        seq.iter().flat_map(|&c| (0..classes).map(move |i| if i == c { 0.9 } else { 0.1 / classes as f32 })).collect()
    }

    #[test]
    fn ctc_drops_blanks_and_repeats_and_maps_the_last_class_to_a_space() {
        let dict: Vec<String> = ["a", "b"].map(String::from).to_vec();
        // a a _ a b space b
        let probs = one_hot(&[1, 1, 0, 1, 2, 3, 2], 4);
        let text: String = ctc_decode(&probs, 7, 4, &dict, None).iter().map(|r| r.text.clone()).collect();
        assert_eq!(text, "aab b");
        assert_eq!(ctc_decode(&probs, 7, 4, &dict, None)[2].step, 4);
        // Short buffers stop early instead of failing.
        assert_eq!(ctc_decode(&probs[..6], 7, 4, &dict, None).len(), 1);
    }

    #[test]
    fn letters_with_a_digit_among_them_are_look_alikes() {
        let read =
            |t: &str| LineRead { glyphs: t.chars().map(|c| Glyph { text: c.into(), fu0: 0.0, fu1: 0.0, prob: 0.9 }).collect(), ..Default::default() };
        assert!(letters_and_digits(&read("1 250 py6.")));
        assert!(!letters_and_digits(&read("Ох80070005 macOS 14")));
        assert!(!letters_and_digits(&read("PDF 2024")));
    }

    #[test]
    fn decoding_can_keep_to_allowed_characters() {
        // Classes: blank, "p", "р" (Cyrillic), "6", space. One step: "p" 0.6, "р" 0.3, "6" 0.05.
        let dict: Vec<String> = ["p", "р", "6"].iter().map(|s| s.to_string()).collect();
        let probs = [0.05, 0.6, 0.3, 0.05, 0.0];
        assert_eq!(ctc_decode(&probs, 1, 5, &dict, None)[0].text, "p");
        let allowed = [true, false, true, false, true];
        let read = ctc_decode(&probs, 1, 5, &dict, Some(&allowed));
        assert_eq!(read[0].text, "р");
        // Its probability among the allowed classes.
        assert!((read[0].prob - 0.3 / 0.35).abs() < 1e-5, "{read:?}");
    }

    #[test]
    fn right_to_left_words_are_reversed_but_numbers_and_latin_keep_their_order() {
        assert_eq!(visual_to_logical("ابج"), "جبا");
        assert_eq!(visual_to_logical("ب123ا"), "ا123ب");
        assert_eq!(visual_to_logical("PDF"), "PDF");
        // Punctuation at the ends of a number goes with the right-to-left text, inside it stays.
        assert_eq!(visual_to_logical(".45"), "45.");
        assert_eq!(visual_to_logical("%8"), "8%");
        assert_eq!(visual_to_logical("10:30"), "10:30");
        assert_eq!(visual_to_logical("3.8.2"), "3.8.2");
        assert_eq!(visual_to_logical("1,250.75"), "1,250.75");
        assert_eq!(visual_to_logical(",12"), "12,");
        assert_eq!(visual_to_logical(visual_to_logical(".45").as_str()), ".45");
        assert_eq!(visual_to_logical("..."), "...");
    }

    fn upright(cx: f32, cy: f32, w: f32, h: f32) -> RotatedRect {
        RotatedRect::new(PointF::from_yx(cy, cx), Vec2::from_xy(0.0, -1.0), w, h)
    }

    #[test]
    fn a_horizontal_box_reads_left_to_right_and_a_tall_one_top_to_bottom() {
        let c = Crop::new(&upright(100.0, 50.0, 200.0, 20.0));
        assert_eq!(c.width, 480);
        assert_eq!(c.point(0.0, 0.0), (0.0, 40.0));
        assert_eq!(c.point(1.0, 1.0), (200.0, 60.0));
        let v = Crop::new(&upright(100.0, 100.0, 20.0, 200.0));
        // Reading starts at the top and runs down the page.
        let (x0, y0) = v.point(0.0, 0.5);
        let (x1, y1) = v.point(1.0, 0.5);
        assert!((x0 - 100.0).abs() < 1e-3 && (y0 - 0.0).abs() < 1e-3 && (y1 - 200.0).abs() < 1e-3 && (x1 - 100.0).abs() < 1e-3);
    }

    #[test]
    fn words_are_placed_by_the_steps_they_were_read_at() {
        let crop = Crop::new(&upright(240.0, 24.0, 480.0, 48.0));
        let r = |t: &str, step| Read { text: t.into(), step, prob: 0.9 };
        // 60 steps over a 480-pixel cut: 8 pixels a step.
        let reads = [r("H", 0), r("i", 2), r(" ", 5), r("y", 10), r("o", 12)];
        let g = glyphs(&reads, crop.width, 60, 480);
        let w = words(&g, &crop, false);
        assert_eq!(w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hi", "yo"]);
        let near = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3);
        assert!(near(w[0].rect, [0.0, 0.0, 24.0, 48.0]), "{:?}", w[0].rect);
        assert!(near(w[1].rect, [80.0, 0.0, 104.0, 48.0]), "{:?}", w[1].rect);
        // Latin words read left to right whatever the hint; a line of digits only follows it.
        assert_eq!(words(&g, &crop, true)[0].text, "Hi");
        let digits = [r("1", 0), r(" ", 5), r("2", 10)];
        let d = glyphs(&digits, crop.width, 60, 480);
        assert_eq!(words(&d, &crop, true).iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["2", "1"]);
        assert_eq!(words(&d, &crop, false)[0].text, "1");
    }

    /// Glyphs at pixel positions (x, as a fraction of `width`) along a cut.
    fn line(chars: &[(&str, f32, f32)], width: f32) -> Vec<Glyph> {
        chars.iter().map(|&(t, x, p)| Glyph { text: t.into(), fu0: x / width, fu1: (x + 8.0) / width, prob: p }).collect()
    }

    fn read(glyphs: Vec<Glyph>, ink: Vec<f32>) -> LineRead {
        LineRead { confidence: confidence(&glyphs), glyphs, ink, ..Default::default() }
    }

    fn text(l: &LineRead) -> String {
        l.glyphs.iter().map(|g| g.text.as_str()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn unread_ink_and_latin_words_get_a_second_look() {
        // A 600-pixel cut: script glyphs over 0-200 and 400-600, ink everywhere, nothing read
        // over 200-400 (digits the script's model skipped).
        let w = 600.0;
        let mut chars: Vec<(&str, f32, f32)> = (0..10).map(|i| ("ب", i as f32 * 20.0, 0.99)).collect();
        chars.extend((0..10).map(|i| ("ب", 400.0 + i as f32 * 20.0, 0.99)));
        let l = read(line(&chars, w), vec![1.0; 600]);
        let spans = second_look(&l);
        assert_eq!(spans.len(), 1, "{spans:?}");
        let (a, b) = spans[0];
        assert!(a * w < 215.0 && a * w > 180.0 && b * w > 385.0 && b * w < 420.0, "{spans:?}");
        // Paper where nothing was read: nothing to look at.
        let mut ink = vec![1.0; 600];
        ink[200..400].iter_mut().for_each(|d| *d = 0.0);
        assert!(second_look(&read(line(&chars, w), ink)).is_empty());
        // A word with a Latin letter in it is looked at again, wherever it is.
        let l = read(line(&[("П", 0.0, 0.99), ("D", 20.0, 0.99), ("F", 40.0, 0.99), (" ", 60.0, 0.9), ("ы", 80.0, 0.99)], 200.0), vec![0.0; 200]);
        let spans = second_look(&l);
        assert_eq!(spans.len(), 1);
        assert!(spans[0].0 == 0.0 && spans[0].1 * 200.0 > 48.0 && spans[0].1 * 200.0 < 70.0, "{spans:?}");
        // No ink profile (an empty cut): nothing.
        assert!(second_look(&LineRead::default()).is_empty());
    }

    #[test]
    fn the_main_models_digits_fill_gaps_and_fix_mixed_words() {
        let w = 600.0;
        // Script words at 0-80 and 400-480; the main model read "2024" over 200-260.
        let primary = read(line(&[("ب", 0.0, 0.99), ("ا", 40.0, 0.99), ("م", 400.0, 0.98), ("ي", 440.0, 0.98)], w), vec![1.0; 600]);
        let parts =
            [((180.0 / w, 300.0 / w), read(line(&[("2", 20.0, 0.99), ("0", 40.0, 0.99), ("2", 60.0, 0.98), ("4", 80.0, 0.99)], 120.0), Vec::new()))];
        let second = join_parts(&parts);
        let Settled::Script(merged) = settle(&primary, &second) else { panic!("kept the script's reading") };
        assert_eq!(text(&merged), "با 2024 مي");
        // Right to left, the number keeps its own order and sits between the words.
        let crop = Crop::new(&upright(300.0, 24.0, 600.0, 48.0));
        let words: Vec<String> = words(&merged.glyphs, &crop, true).into_iter().map(|w| w.text).collect();
        assert_eq!(words, ["يم", "2024", "اب"]);

        // "Windоws" with a Cyrillic о is replaced by the main model's "Windows"; the Russian word
        // next to it stays.
        let word = |t: &str, x0: f32| -> Vec<(String, f32)> { t.chars().enumerate().map(|(i, c)| (c.to_string(), x0 + i as f32 * 16.0)).collect() };
        let mut g: Vec<Glyph> =
            word("Windоws", 0.0).into_iter().map(|(t, x)| Glyph { text: t, fu0: x / w, fu1: (x + 8.0) / w, prob: 0.97 }).collect();
        g.push(Glyph { text: " ".into(), fu0: 120.0 / w, fu1: 128.0 / w, prob: 0.9 });
        g.extend(word("и", 140.0).into_iter().map(|(t, x)| Glyph { text: t, fu0: x / w, fu1: (x + 8.0) / w, prob: 0.99 }));
        let primary = read(g, vec![0.0; 600]);
        let main: Vec<Glyph> =
            word("Windows", 0.0).into_iter().map(|(t, x)| Glyph { text: t, fu0: x / 120.0, fu1: (x + 8.0) / 120.0, prob: 0.99 }).collect();
        let second = join_parts(&[((0.0, 120.0 / w), read(main, Vec::new()))]);
        let Settled::Script(merged) = settle(&primary, &second) else { panic!() };
        assert_eq!(text(&merged), "Windows и");

        // Punctuation the script's model already read nearby is not read twice.
        let primary = read(line(&[("ب", 0.0, 0.99), (":", 60.0, 0.9), ("ا", 120.0, 0.99)], w), vec![1.0; 600]);
        let colon = join_parts(&[((50.0 / w, 80.0 / w), read(line(&[(":", 14.0, 0.99)], 30.0), Vec::new()))]);
        assert_eq!(settle(&primary, &colon), Settled::Script(primary.clone()));
        // An accented Latin word the script's model read is not "mixed", and a shorter reading
        // never replaces a longer one.
        let mut g = line(&[("T", 0.0, 0.95), ("i", 16.0, 0.95), ("é", 32.0, 0.95), ("n", 48.0, 0.95), ("g", 64.0, 0.95)], w);
        g.push(Glyph { text: " ".into(), fu0: 90.0 / w, fu1: 98.0 / w, prob: 0.9 });
        let primary = read(g, vec![0.0; 600]);
        let shorter = join_parts(&[(
            (0.0, 80.0 / w),
            read(line(&[("T", 0.0, 0.99), ("i", 20.0, 0.99), ("n", 40.0, 0.99), ("g", 60.0, 0.99)], 80.0), Vec::new()),
        )]);
        assert_eq!(settle(&primary, &shorter), Settled::Script(primary.clone()));
        // A Devanagari digit run together with a Western one is replaced ("२1" for "21").
        let primary = read(line(&[("२", 0.0, 0.9), ("1", 16.0, 0.9)], w), vec![0.0; 600]);
        let digits = join_parts(&[((0.0, 40.0 / w), read(line(&[("2", 0.0, 0.99), ("1", 16.0, 0.99)], 40.0), Vec::new()))]);
        let Settled::Script(merged) = settle(&primary, &digits) else { panic!() };
        assert_eq!(text(&merged), "21");
        // A danda at the end of a number keeps its place where the main model read it as a "1"
        // ("12345।", not "123451"); a "1" the script's model read too stays a "1".
        let number = |end: &str| read(line(&[("1", 0.0, 0.99), ("2", 16.0, 0.99), (end, 32.0, 0.92)], w), vec![0.0; 600]);
        let main = join_parts(&[((0.0, 50.0 / w), read(line(&[("1", 0.0, 0.99), ("2", 16.0, 0.99), ("1", 32.0, 0.99)], 50.0), Vec::new()))]);
        let Settled::Script(merged) = settle(&number("।"), &main) else { panic!() };
        assert_eq!(text(&merged), "12।");
        let Settled::Script(merged) = settle(&number("1"), &main) else { panic!() };
        assert_eq!(text(&merged), "121");

        // An unsure reading of the main model's, or one in another script, changes nothing.
        let primary = read(line(&[("ب", 0.0, 0.99), ("ا", 40.0, 0.99)], w), vec![1.0; 600]);
        let unsure = join_parts(&[((0.5, 0.6), read(line(&[("7", 0.0, 0.6)], 60.0), Vec::new()))]);
        assert_eq!(settle(&primary, &unsure), Settled::Script(primary.clone()));
        let junk = join_parts(&[((0.5, 0.6), read(line(&[("ж", 0.0, 0.99)], 60.0), Vec::new()))]);
        assert_eq!(settle(&primary, &junk), Settled::Script(primary.clone()));
        // Latin letters alone fill a gap only when the main model is very sure.
        let letters = |p: f32| join_parts(&[((0.5, 0.6), read(line(&[("P", 0.0, p), ("D", 10.0, p), ("F", 20.0, p)], 60.0), Vec::new()))]);
        assert_eq!(settle(&primary, &letters(0.88)), Settled::Script(primary.clone()));
        let Settled::Script(merged) = settle(&primary, &letters(0.97)) else { panic!() };
        assert_eq!(text(&merged), "با PDF");

        // A line the script's model read nothing of is the main model's.
        let empty = read(Vec::new(), vec![1.0; 600]);
        let digits = join_parts(&[((0.0, 1.0), read(line(&[("4", 0.0, 0.99), ("5", 10.0, 0.99)], 600.0), Vec::new()))]);
        assert!(matches!(settle(&empty, &digits), Settled::Main(l) if text(&l) == "45"));
        assert_eq!(settle(&empty, &join_parts(&[])), Settled::Script(empty.clone()));
    }

    /// A line of characters at pixel positions over a 400-pixel cut whose ink (`core`) is dark
    /// under each character (12 pixels from its position) and paper elsewhere.
    fn inked(chars: &[(&str, usize)]) -> LineRead {
        let w = 400usize;
        let mut core = vec![0.0f32; w];
        let glyphs: Vec<Glyph> = chars
            .iter()
            .map(|&(t, x)| {
                if t != " " {
                    core[x..x + 12].iter_mut().for_each(|d| *d = 1.0);
                }
                Glyph { text: t.into(), fu0: x as f32 / w as f32, fu1: (x + 12) as f32 / w as f32, prob: 0.95 }
            })
            .collect();
        LineRead { confidence: confidence(&glyphs), glyphs, ink: core.clone(), core, ..Default::default() }
    }

    #[test]
    fn tamil_two_part_vowel_signs_come_out_as_one() {
        let tamil = |parts: &[&str]| {
            let glyphs: Vec<Glyph> = parts
                .iter()
                .enumerate()
                .map(|(i, t)| Glyph { text: (*t).into(), fu0: i as f32 * 0.05, fu1: (i + 1) as f32 * 0.05, prob: 0.9 })
                .collect();
            let mut l = LineRead { confidence: confidence(&glyphs), glyphs, ..Default::default() };
            join_vowel_signs(&mut l);
            text(&l)
        };
        // மொழி read as ம, the left part, the right part; தொன் read with the right part twice.
        assert_eq!(tamil(&["ம", "\u{0BC6}", "\u{0BBE}", "ழ", "ி"]), "மொழி");
        assert_eq!(tamil(&["த", "\u{0BCA}", "\u{0BBE}", "ன", "்"]), "தொன்");
        assert_eq!(tamil(&["ப", "\u{0BC7}", "\u{0BBE}"]), "போ");
        assert_eq!(tamil(&["க", "\u{0BC6}", "\u{0BD7}"]), "கௌ");
        // ஒ and ள alone between spaces are the letter ஔ; in a word (ஒளி) they stay.
        assert_eq!(tamil(&["ஓ", " ", "ஒ", "ள", " ", "க"]), "ஓ ஔ க");
        assert_eq!(tamil(&["ஒ", "ள", "ி"]), "ஒளி");
        // Other scripts are untouched.
        assert_eq!(tamil(&["a", "\u{0BBE}"]), "a\u{0BBE}");
        assert_eq!(tamil(&[]), "");
    }

    #[test]
    fn lists_of_single_letters_are_found_letter_by_letter() {
        // "ß æ œ ø å" read as one word: five narrow blobs of ink with word gaps between them.
        let list = inked(&[("β", 20), ("æ", 60), ("æ", 100), ("o", 140), ("å", 180)]);
        let spans = letter_list(&list);
        assert_eq!(spans.len(), 5, "{spans:?}");
        // Each letter's span holds its ink and none of its neighbours'.
        for (k, (a, b)) in spans.iter().enumerate() {
            let x = (20 + 40 * k) as f32 / 400.0;
            assert!(*a < x && *b > x + 12.0 / 400.0 && *b < x + 40.0 / 400.0, "{k}: {a} {b}");
        }
        // Two letters are no list; nor are wide words.
        assert!(letter_list(&inked(&[("a", 20), ("b", 60)])).is_empty());
        let mut words = LineRead { core: vec![0.0; 400], ..Default::default() };
        for x in (0..400).filter(|x| x % 80 < 60) {
            words.core[x] = 1.0;
        }
        words.glyphs = vec![Glyph { text: "word".into(), fu0: 0.0, fu1: 0.1, prob: 0.99 }];
        assert!(letter_list(&words).is_empty());
        // Letters of scripts whose marks stand apart, and junk read over a script no model read
        // (very unsure), are left to the line.
        let mut thai = inked(&[("ก", 20), ("ข", 60), ("ค", 100)]);
        assert!(letter_list(&thai).is_empty());
        for g in &mut thai.glyphs {
            g.text = "n".into();
            g.prob = 0.2;
        }
        assert!(letter_list(&thai).is_empty());
        // No ink, or an empty line: nothing, and no panic.
        assert!(letter_list(&LineRead::default()).is_empty());
    }

    #[test]
    fn closed_up_spaces_come_back_where_the_paper_between_words_is() {
        // "We study the": the model read the space before "the" (16 px of paper) but not the
        // one in "Westudy" (17 px of paper); letters 2 px apart.
        let mut chars: Vec<(&str, usize)> = vec![("W", 0), ("e", 14)];
        let x = 14 + 12 + 17;
        chars.extend(["s", "t", "u", "d", "y"].into_iter().enumerate().map(|(i, t)| (t, x + i * 14)));
        let x = x + 5 * 14 - 2 + 16;
        chars.push((" ", x - 8));
        chars.extend([("t", x), ("h", x + 14), ("e", x + 28)]);
        let mut line = inked(&chars);
        split_at_gaps(&mut line);
        assert_eq!(text(&line), "We study the");
        // Digits next to digits stay together (tabular figures), and so do Chinese characters.
        for (a, b) in [("1", "2"), ("研", "修")] {
            let mut line = inked(&[(a, 0), (b, 30), (" ", 50), ("x", 60)]);
            split_at_gaps(&mut line);
            assert_eq!(text(&line), format!("{a}{b} x"));
        }
        // No space before a full stop, and none for narrow paper on a line where the model read no
        // space.
        let mut line = inked(&[("a", 0), (".", 30), (" ", 50), ("x", 60)]);
        split_at_gaps(&mut line);
        assert_eq!(text(&line), "a. x");
        let mut line = inked(&[("a", 0), ("b", 20)]);
        split_at_gaps(&mut line);
        assert_eq!(text(&line), "ab");
        // Paper narrower than the line's spaces is no space.
        let mut line = inked(&[("a", 0), ("b", 22), (" ", 40), ("x", 70)]);
        split_at_gaps(&mut line);
        assert_eq!(text(&line), "ab x");
        // A list of single letters read without spaces gets them back; a name with a full stop
        // in it ("a.com") and a Japanese line read without spaces stay as they are.
        let mut list = inked(&[("ü", 0), ("ş", 24), ("ö", 48), ("ç", 72)]);
        split_at_gaps(&mut list);
        assert_eq!(text(&list), "ü ş ö ç");
        let mut name = inked(&[("a", 0), (".", 30), ("c", 60), (" ", 80), ("x", 90)]);
        split_at_gaps(&mut name);
        assert_eq!(text(&name), "a.c x");
        let mut ja = inked(&[("研", 0), ("。", 30), ("P", 60), ("D", 74)]);
        split_at_gaps(&mut ja);
        assert_eq!(text(&ja), "研。PD");
        // Nothing measured: nothing changes.
        let mut empty = LineRead::default();
        split_at_gaps(&mut empty);
        assert_eq!(empty, LineRead::default());
    }

    #[test]
    fn the_pages_spaces_measure_a_line_read_without_any_and_dots_take_a_little_less() {
        // "¥∑ 123" read as one word: 14 pixels of paper after "∑", as wide as the page's spaces.
        let sum = || inked(&[("¥", 0), ("∑", 14), ("1", 40), ("2", 54), ("3", 68)]);
        let mut alone = sum();
        split_at_gaps_on(&mut alone, None);
        assert_eq!(text(&alone), "¥∑123");
        let mut paged = sum();
        split_at_gaps_on(&mut paged, Some(15.0));
        assert_eq!(text(&paged), "¥∑ 123");
        // "word x·T": spaces of 16 pixels, 10 either side of the middle dot.
        let mut dots = inked(&[("w", 0), ("o", 14), ("r", 28), ("d", 42), (" ", 60), ("x", 70), ("·", 92), ("T", 114)]);
        assert_eq!(read_spaces(&dots), [16]);
        split_at_gaps_on(&mut dots, None);
        assert_eq!(text(&dots), "word x · T");
        // Two currency signs side by side are two words; a sign before its number is not.
        let mut signs = inked(&[("©", 0), (" ", 16), ("€", 30), ("£", 60), (" ", 76), ("$", 90), ("4", 104), ("5", 118)]);
        split_at_gaps_on(&mut signs, None);
        assert_eq!(text(&signs), "© € £ $45");
    }

    #[test]
    fn letters_of_a_word_read_alone_are_placed_over_its_ink() {
        // A 200-px cut; the word's ink over 54-96 inside its cut 50-101 (paper either side).
        let mut ink = vec![0.0f32; 200];
        ink[54..96].iter_mut().for_each(|d| *d = 1.0);
        let mut line = LineRead { ink, ..Default::default() };
        place_word(&mut line, (0.25, 0.505), &['a', 'b', 'c'], 0.9);
        let at: Vec<(f32, f32)> = line.glyphs.iter().map(|g| (g.fu0 * 200.0, g.fu1 * 200.0)).collect();
        // Shares of 14 px from 54: centres 61, 75, 89; each 8 px wide.
        for ((x0, x1), c) in at.iter().zip([61.0, 75.0, 89.0]) {
            assert!((x0 - (c - 4.0)).abs() < 0.01 && (x1 - (c + 4.0)).abs() < 0.01, "{at:?}");
        }
    }

    #[test]
    fn parts_of_a_number_read_word_by_word_are_read_together() {
        let read =
            |t: &str| LineRead { glyphs: t.chars().map(|c| Glyph { text: c.into(), fu0: 0.0, fu1: 0.0, prob: 0.9 }).collect(), ..Default::default() };
        // "1", "2/1", "0/2026", a Hebrew word: in a cut 480 px wide, 2 to 16 px apart.
        let words = vec![(0, (0.0, 0.065)), (0, (0.069, 0.2)), (0, (0.206, 0.5)), (0, (0.52, 0.78)), (1, (0.0, 0.1))];
        let reads = vec![read("1"), read("2/1"), read("0/2026"), read("ךיראת"), read("5")];
        assert_eq!(number_groups(&words, &reads, &[480, 480]), vec![vec![0, 1, 2], vec![3], vec![4]]);
        // Numbers far apart, or in another line, stay apart.
        let far = vec![(0, (0.0, 0.1)), (0, (0.2, 0.3)), (1, (0.0, 0.1))];
        assert_eq!(number_groups(&far, &[read("12"), read("34"), read("5")], &[480, 480]), vec![vec![0], vec![1], vec![2]]);
        assert!(numeric(&read("1,250.75")) && !numeric(&read(".")) && !numeric(&read("12א")));
    }

    #[test]
    fn spaced_dashes_after_numbers_and_between_words_are_en_dashes() {
        let line = |t: &str| {
            let glyphs: Vec<Glyph> =
                t.chars().enumerate().map(|(i, c)| Glyph { text: c.into(), fu0: i as f32 * 0.01, fu1: i as f32 * 0.01 + 0.005, prob: 0.9 }).collect();
            LineRead { confidence: 0.9, glyphs, ..Default::default() }
        };
        for (read, want) in [
            ("2013 - 2017", "2013 – 2017"),
            ("2021 - present", "2021 – present"),
            ("'single' - − — x", "'single' - – — x"),
            // Hyphens between words, minus signs in formulas and hyphens inside words stay.
            ("word - word", "word - word"),
            ("√n(θn − θ0) → N", "√n(θn − θ0) → N"),
            ("a − b = c", "a − b = c"),
            ("INV-2026-0417", "INV-2026-0417"),
        ] {
            let mut l = line(read);
            spaced_dashes(&mut l);
            assert_eq!(text(&l), want);
        }
    }

    #[test]
    fn thai_letters_between_thai_digits_are_digits() {
        let line = |t: &str| {
            let glyphs: Vec<Glyph> = t.chars().map(|c| Glyph { text: c.into(), fu0: 0.0, fu1: 0.0, prob: 0.9 }).collect();
            LineRead { confidence: 0.9, glyphs, ..Default::default() }
        };
        for (read, want) in [("๑๒ต๔๕", "๑๒๓๔๕"), ("ตัว ๑ต", "ตัว ๑ต"), ("ตต", "ตต")] {
            let mut l = line(read);
            thai_digits(&mut l);
            assert_eq!(text(&l), want);
        }
    }

    #[test]
    fn letters_set_in_full_or_half_cells_are_the_full_and_half_width_forms() {
        // Characters at pixel positions over a 1000-pixel cut; a cell is 40 pixels.
        let line = |chars: &[(&str, f32)]| {
            let glyphs: Vec<Glyph> =
                chars.iter().map(|&(t, x)| Glyph { text: t.into(), fu0: (x - 2.0) / 1000.0, fu1: (x + 2.0) / 1000.0, prob: 0.9 }).collect();
            LineRead { confidence: 0.9, glyphs, ink: vec![0.0; 1000], ..Default::default() }
        };
        // "全角ＡＢＣ１２３ ABC123" read "全角 A B C 1 2 3 ABC123", and "ｱｲｳｴｵ" read "7イウIオ".
        let mut l = line(&[
            ("7", 20.0),
            ("イ", 40.0),
            ("ウ", 60.0),
            ("I", 80.0),
            ("オ", 100.0),
            (" ", 115.0),
            ("全", 140.0),
            ("角", 180.0),
            (" ", 200.0),
            ("A", 220.0),
            (" ", 240.0),
            ("B", 260.0),
            (" ", 280.0),
            ("C", 300.0),
            ("1", 340.0),
            ("2", 380.0),
            ("3", 420.0),
            (" ", 445.0),
            ("A", 470.0),
            ("B", 490.0),
            ("C", 510.0),
            ("1", 530.0),
        ]);
        let cells = [l.clone()];
        assert_eq!(cell_width(&cells), None, "too few pairs");
        assert_eq!((half_width_kana('ア'), half_width_kana('ン'), half_width_kana('a')), (Some('ｱ'), Some('ﾝ'), None));
        assert!(katakana('ヲ') && !katakana('ガ') && !katakana('ｱ'));
        cell_widths(&mut l, 40.0);
        assert_eq!(text(&l), "ｱｲｳｴｵ 全角 ＡＢＣ１２３ ABC1");
        // Without square characters on the line, nothing changes.
        let mut latin = line(&[("A", 20.0), ("B", 60.0), ("C", 100.0), ("D", 140.0)]);
        cell_widths(&mut latin, 40.0);
        assert_eq!(text(&latin), "ABCD");
        // The cell: the distance between neighbouring square characters.
        let row = line(&[
            ("春", 40.0),
            ("天", 80.0),
            ("来", 120.0),
            ("了", 160.0),
            ("花", 200.0),
            ("儿", 240.0),
            ("开", 280.0),
            ("了", 320.0),
            ("小", 360.0),
        ]);
        assert!(cell_width(&[row]).is_some_and(|c| (c - 40.0).abs() < 0.01));
    }

    #[test]
    fn middle_dots_between_chinese_characters_shaped_like_commas_or_full_stops_are_those() {
        // "了·花" over a 200-pixel cut: the characters' ink at 20-60 and 140-180, the mark at 98-…
        let line = |mark_wide: usize, top: u8, bottom: u8| {
            let mut ink = vec![0.0f32; 200];
            let mut rows = vec![(u8::MAX, 0u8); 200];
            for x in (20..60).chain(140..180) {
                ink[x] = 1.0;
                rows[x] = (4, 44);
            }
            for x in 98..98 + mark_wide {
                ink[x] = 1.0;
                rows[x] = (top, bottom);
            }
            let g = |t: &str, x: f32| Glyph { text: t.into(), fu0: x / 200.0, fu1: (x + 4.0) / 200.0, prob: 0.9 };
            let glyphs = vec![g("了", 38.0), g("·", 98.0), g("花", 158.0)];
            LineRead { confidence: 0.9, glyphs, ink, rows, holes: vec![false; 200], ..Default::default() }
        };
        for (wide, top, bottom, want) in [(4, 25, 31, "了，花"), (8, 21, 29, "了。花"), (3, 26, 28, "了·花")] {
            let mut l = line(wide, top, bottom);
            cjk_stops(&mut l);
            assert_eq!(text(&l), want);
        }
    }

    #[test]
    fn tamil_letters_that_cannot_be_a_word_are_the_digits_that_print_like_them() {
        let line = |t: &str| {
            let glyphs: Vec<Glyph> = t.chars().map(|c| Glyph { text: c.into(), fu0: 0.0, fu1: 0.0, prob: 0.9 }).collect();
            LineRead { confidence: 0.9, glyphs, ..Default::default() }
        };
        for (read, want) in [
            // A vowel letter inside a word: a number (ரு is one digit, the full stop stays).
            ("எண்கள் கஉஙசரு.", "எண்கள் ௧௨௩௪௫."),
            // Next to Tamil digits.
            ("௧௨ங", "௧௨௩"),
            // Words that can be words, or with other letters, stay.
            ("அக சக கடல் உஙகள்", "அக சக கடல் உஙகள்"),
            ("க", "க"),
        ] {
            let mut l = line(read);
            tamil_digits(&mut l);
            assert_eq!(text(&l), want);
        }
    }

    #[test]
    fn squares_before_labels_are_check_boxes() {
        let line = |t: &str| {
            let glyphs: Vec<Glyph> =
                t.chars().enumerate().map(|(i, c)| Glyph { text: c.into(), fu0: i as f32 * 0.02, fu1: i as f32 * 0.02 + 0.01, prob: 0.9 }).collect();
            LineRead { confidence: 0.9, glyphs, ..Default::default() }
        };
        for (read, want) in [
            ("V Individual □ Family", "☑ Individual ☐ Family"),
            ("V Individual", "V Individual"),
            ("□ Family □ Student", "☐ Family ☐ Student"),
            ("ם Newspaper ☑ Friend ם Internet", "☐ Newspaper ☑ Friend ☐ Internet"),
            // The end of a proof, and Hebrew words, stay as they are.
            ("lemma. □", "lemma. □"),
            ("ם שלום", "ם שלום"),
        ] {
            let mut l = line(read);
            check_boxes(&mut l);
            assert_eq!(text(&l), want);
        }
    }

    #[test]
    fn grey_noise_between_words_is_paper_but_a_faint_dash_is_not() {
        // "We study": the 17 px of paper between "We" and "study" are speckled with light grey
        // (JPEG ringing, blurred noise: no pixel darker than halfway), which used to hide the gap.
        let mut chars: Vec<(&str, usize)> = vec![("W", 0), ("e", 14)];
        let x = 14 + 12 + 17;
        chars.extend(["s", "t", "u", "d", "y"].into_iter().enumerate().map(|(i, t)| (t, x + i * 14)));
        let x = x + 5 * 14 - 2 + 16;
        chars.push((" ", x - 8));
        chars.extend([("t", x), ("h", x + 14), ("e", x + 28)]);
        let mut line = inked(&chars);
        line.rows = line.core.iter().map(|d| if *d > 0.5 { (10, 36) } else { (u8::MAX, 0) }).collect();
        for g in [27, 30, 31, 36, 40] {
            if let Some(d) = line.core.get_mut(g) {
                *d = 0.35;
            }
        }
        let mut noisy = line.clone();
        split_at_gaps(&mut noisy);
        assert_eq!(text(&noisy), "We study the");
        // Before, any column darker than PAPER broke the gap.
        let mut strict = line.clone();
        strict.rows.clear();
        split_at_gaps(&mut strict);
        assert_eq!(text(&strict), "Westudy the");
        // A faint dash (light columns in a row, wider than noise) is a mark of its own: "73–101"
        // stays together, with the dash's side bearings no gap.
        let mut range = inked(&[("7", 0), ("3", 14), ("–", 33), ("1", 52), ("0", 66), ("1", 80), (" ", 100), ("x", 110)]);
        range.rows = range.core.iter().map(|d| if *d > 0.5 { (10, 36) } else { (u8::MAX, 0) }).collect();
        for x in 29..48 {
            if let (Some(d), Some(r)) = (range.core.get_mut(x), range.rows.get_mut(x)) {
                *d = 0.35;
                *r = (u8::MAX, 0);
            }
        }
        split_at_gaps(&mut range);
        assert_eq!(text(&range), "73–101 x");
        // A dash with a gap on one side only stays with both neighbours ("M-004217" in a fixed-pitch
        // face); one with gaps on both sides is set off on both ("2013 – 2017").
        let mut code = inked(&[("M", 0), ("-", 14), ("0", 40), ("0", 54), (" ", 75), ("x", 85)]);
        split_at_gaps(&mut code);
        assert_eq!(text(&code), "M-00 x");
        let mut years = inked(&[("a", 0), ("b", 14), ("c", 28), ("–", 58), ("d", 88), ("e", 102), ("f", 116), (" ", 136), ("x", 146)]);
        split_at_gaps(&mut years);
        assert_eq!(text(&years), "abc – def x");
    }

    /// Ink rows for a cut `w` wide: letters (rows 10-36, the baseline at 36) over `letters`, and a
    /// dot (rows 33-36) over `dot`.
    fn rows_with(w: usize, letters: &[(usize, usize)], dot: (usize, usize), dot_rows: (u8, u8)) -> Vec<(u8, u8)> {
        let mut rows = vec![(u8::MAX, 0u8); w];
        for &(a, b) in letters {
            rows[a..b].iter_mut().for_each(|r| *r = (10, 36));
        }
        rows[dot.0..dot.1].iter_mut().for_each(|r| *r = dot_rows);
        rows
    }

    #[test]
    fn full_stops_an_arabic_model_left_unread_come_back() {
        let w = 400usize;
        let g = |t: &str, x: usize| Glyph { text: t.into(), fu0: x as f32 / w as f32, fu1: (x + 8) as f32 / w as f32, prob: 0.95 };
        let space = |x: usize| Glyph { text: " ".into(), fu0: x as f32 / w as f32, fu1: x as f32 / w as f32, prob: 1.0 };
        // Visual order, right to left: "مب" (180-260, read first), then a dot at 165-170 to its left,
        // a space, and "اب" (60-140).
        let glyphs = vec![g("ب", 70), g("ا", 110), space(150), g("ب", 190), g("م", 230)];
        let line = |rows: Vec<(u8, u8)>| LineRead { confidence: 0.95, glyphs: glyphs.clone(), rows, ..Default::default() };
        let mut l = line(rows_with(w, &[(60, 140), (180, 260)], (165, 170), (32, 36)));
        add_full_stops(&mut l);
        assert_eq!(text(&l), "با .بم");
        let crop = Crop::new(&upright(200.0, 24.0, 400.0, 48.0));
        assert_eq!(words(&l.glyphs, &crop, true).iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["مب.", "اب"]);
        // A mark above the baseline (a hyphen), a tall one, or one far from any word is no full stop.
        for (dot, rows) in [((165, 170), (20u8, 24u8)), ((165, 170), (10, 36)), ((330, 335), (32, 36))] {
            let mut l = line(rows_with(w, &[(60, 140), (180, 260)], dot, rows));
            add_full_stops(&mut l);
            assert_eq!(text(&l), "با بم", "{dot:?} {rows:?}");
        }
        // The word's last letter read close to the dot (the model ran the next word on over it,
        // "اذهملاعلاب" for "بالعالم. هذا") doesn't make it read; a full stop read there does.
        let close = vec![g("ب", 70), g("ا", 110), space(150), g("ب", 175), g("م", 230)];
        let mut l = LineRead { glyphs: close.clone(), ..line(rows_with(w, &[(60, 140), (180, 260)], (165, 170), (32, 36))) };
        add_full_stops(&mut l);
        assert_eq!(text(&l), "با .بم");
        let mut read = close;
        read.insert(3, g(".", 160));
        let mut l = LineRead { glyphs: read, ..line(rows_with(w, &[(60, 140), (180, 260)], (165, 170), (32, 36))) };
        add_full_stops(&mut l);
        assert_eq!(text(&l), "با .بم");
        // Right to left, the mark ends the word on its right, also when the next word is nearer.
        let near_left = vec![g("ب", 70), g("ا", 130), space(150), g("ب", 185), g("م", 230)];
        let mut l = LineRead { glyphs: near_left, ..line(rows_with(w, &[(60, 140), (180, 260)], (150, 155), (32, 36))) };
        add_full_stops(&mut l);
        assert_eq!(text(&l), "با .بم");
        // Two dots over each other, as tall as a small letter, are a colon; a stroke as tall
        // without paper in it is no mark.
        let mut l = line(rows_with(w, &[(60, 140), (180, 260)], (165, 170), (22, 36)));
        l.holes = (0..w).map(|x| (165..170).contains(&x)).collect();
        add_full_stops(&mut l);
        assert_eq!(text(&l), "با :بم");
        let mut l = line(rows_with(w, &[(60, 140), (180, 260)], (165, 170), (22, 36)));
        add_full_stops(&mut l);
        assert_eq!(text(&l), "با بم");
        // Latin words keep what their model read.
        let mut latin =
            LineRead { glyphs: vec![g("a", 190), g("b", 230)], rows: rows_with(w, &[(180, 260)], (165, 170), (32, 36)), ..LineRead::default() };
        add_full_stops(&mut latin);
        assert_eq!(text(&latin), "ab");
        let mut empty = LineRead::default();
        add_full_stops(&mut empty);
        assert_eq!(empty, LineRead::default());
    }

    #[test]
    fn parts_for_other_models_widen_to_the_paper_between_words() {
        // A 480-pixel cut (ten line heights): words over 0-100, 120-300 and 320-480.
        let mut core = vec![0.0f32; 480];
        for (a, b) in [(0, 100), (120, 300), (320, 480)] {
            core[a..b].iter_mut().for_each(|d| *d = 1.0);
        }
        let line = LineRead { core, ..LineRead::default() };
        let w = 480.0;
        // A part in the middle of the second word reaches out to the gaps around it.
        let (a, b) = snap_to_gaps(&line, (150.0 / w, 250.0 / w));
        assert!(((a * w) - 110.0).abs() < 1.0 && ((b * w) - 310.0).abs() < 1.0, "{} {}", a * w, b * w);
        // An end already in a gap stays; one near the start of the line goes to it.
        assert_eq!(snap_to_gaps(&line, (105.0 / w, 250.0 / w)).0, 105.0 / w);
        assert_eq!(snap_to_gaps(&line, (50.0 / w, 90.0 / w)).0, 0.0);
        // No gap within reach (two line heights): the end stays.
        let long = LineRead { core: vec![1.0; 1000], ..LineRead::default() };
        assert_eq!(snap_to_gaps(&long, (0.5, 0.6)), (0.5, 0.6));
        // Nothing measured: unchanged.
        assert_eq!(snap_to_gaps(&LineRead::default(), (0.2, 0.3)), (0.2, 0.3));
    }

    #[test]
    fn a_turned_cut_reads_along_the_turned_direction() {
        // A tall box: a line on a page turned a quarter turn.
        let r = upright(100.0, 100.0, 20.0, 200.0);
        let up = Crop::turned(&r, 1);
        assert!(up.along_text() && up.width == 480, "{up:?}");
        // Bottom to top: the cut starts at the bottom.
        let (x0, y0) = up.point(0.0, 0.5);
        assert!((x0 - 100.0).abs() < 1e-3 && (y0 - 200.0).abs() < 1e-3, "{x0} {y0}");
        let down = Crop::turned(&r, 3);
        assert!((down.point(0.0, 0.5).1 - 0.0).abs() < 1e-3);
        // Its middle, at most four heights of it.
        let mid = up.middle(4.0);
        assert!((mid.point(0.0, 0.5).1 - 140.0).abs() < 1e-3 && mid.width == 192, "{mid:?}");
        assert_eq!(up.middle(20.0), up);
        // Read across the line it is shorter than high.
        assert!(!Crop::turned(&r, 0).along_text());
        // A crooked line is cut along its own slope, either way round.
        let (sn, cs) = 8f32.to_radians().sin_cos();
        let crooked = RotatedRect::new(PointF::from_yx(50.0, 100.0), Vec2::from_xy(sn, -cs), 200.0, 20.0);
        for k in [0, 2] {
            let c = Crop::turned(&crooked, k);
            let (x0, y0) = c.point(0.0, 0.5);
            let (x1, y1) = c.point(1.0, 0.5);
            assert!(c.along_text() && ((y1 - y0) / (x1 - x0) - 8f32.to_radians().tan()).abs() < 1e-3, "{k}: {c:?}");
        }
        let flipped = Crop::turned(&upright(100.0, 50.0, 200.0, 20.0), 2);
        assert_eq!(flipped.point(0.0, 0.0), (200.0, 60.0));
    }

    #[test]
    fn part_of_a_cut_is_a_cut_of_its_own() {
        let c = Crop::new(&upright(300.0, 24.0, 600.0, 48.0));
        let s = c.sub(0.25, 0.5);
        assert_eq!(s.width, 150);
        assert_eq!(s.point(0.0, 0.0), (150.0, 0.0));
        assert_eq!(s.point(1.0, 1.0), (300.0, 48.0));
        // Out-of-range or reversed fractions stay inside the cut and never go negative.
        let s = c.sub(0.9, 0.1);
        assert!(s.width >= 8);
        let s = c.sub(f32::NAN, 2.0);
        assert!(s.width >= 8 && s.width <= MAX_WIDTH);
        assert_eq!(s.point(0.0, 0.5), (0.0, 24.0));
    }
}
