//! Edit text on a scanned page, as Acrobat Pro does after Recognize Text: the recognised words
//! are invisible text over a picture of the page, so changing them alone would change nothing
//! anyone sees. Editing a word, a line or a paragraph of a scan instead
//!
//! 1. measures how the old text looks in the page image ([`look::measure`]): the paper and ink
//!    colours, the baseline, the height of the letters (hence the size in points), the stroke
//!    weight (regular or bold) and whether the face has serifs;
//! 2. erases the old words from the image ([`look::erase`]: only the pixels that aren't paper are
//!    repainted, from the paper around them with its grain) and writes the image back as a new
//!    XObject (a JPEG stays a JPEG; other images become Flate with a PNG predictor; the colour
//!    space, `/Decode`, `/SMask` and every other entry are kept);
//! 3. draws the new text as real, visible page text at the measured size, colour and baseline, in
//!    a matching face from [`pdfcraft_fonts::faces`] (installed, else an open look-alike; sans
//!    unless serifs were seen, bold when the strokes are heavy) as a Type 3 font with a ToUnicode
//!    map, so search and copy find it; and
//! 4. removes the old words' invisible text, so search doesn't find them any more.
//!
//! A *scanned line* ([`TextLine::scanned`]) is invisible text (rendering mode 3 or 7) whose box
//! lies on an image drawn by the page: PdfCraft's own text layer (`/OCR` marked content, fonts
//! `/PCHelv` and `/PCOcr…`) and the layers other OCR tools write alike.

mod look;
mod raster;

use std::collections::HashSet;

use pdfcraft_content::{Matrix, Pieces};
use pdfcraft_cos::{Dict, Document, Object};
use pdfcraft_fonts::faces::Face;

use crate::EditError;
use crate::added::{Align, Family};
use crate::images::PageImage;
use crate::text::{BlockStyle, LineEdit, TextLine};
use look::{Frame, Measure, Rng};
use raster::Raster;

/// How heavy a scan's strokes are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    Light,
    Regular,
    Bold,
}

/// How a line of scanned text looks, as measured in the page image.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanLook {
    /// The paper's and the ink's colours (RGB 0–1).
    pub background: [f64; 3],
    pub ink: [f64; 3],
    /// The text's size in points (user space), from the height of its letters.
    pub size: f64,
    pub weight: Weight,
    /// Stroke thickness as a fraction of the size.
    pub stroke: f64,
    pub serif: bool,
    /// Where the baseline starts (user space) and its angle (degrees counter-clockwise from the
    /// word boxes' direction; non-zero on a crooked scan).
    pub baseline: [f64; 2],
    pub angle: f64,
    /// The paper's grain (standard deviation of its lightness, 0–255).
    pub grain: f64,
}

/// Mark the lines that are recognised text over a scan: invisible, with their centre on an
/// image the page draws.
pub(crate) fn mark_scanned(doc: &Document, page: usize, lines: &mut [TextLine]) {
    if !lines.iter().any(|l| l.invisible) {
        return;
    }
    let Ok(images) = crate::images::page_images(doc, page) else { return };
    let rects: Vec<[f64; 4]> = images.iter().filter(|i| !i.is_form && i.width > 1 && i.height > 1).map(|i| i.rect).collect();
    for l in lines.iter_mut() {
        let c = centre(l.rect);
        l.scanned = l.invisible && !l.vertical && !l.rtl && !l.words.is_empty() && rects.iter().any(|r| inside(r, c));
    }
}

fn centre(r: [f64; 4]) -> [f64; 2] {
    [(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0]
}

fn inside(r: &[f64; 4], p: [f64; 2]) -> bool {
    (r[0]..=r[2]).contains(&p[0]) && (r[1]..=r[3]).contains(&p[1])
}

fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn len(a: [f64; 2]) -> f64 {
    a[0].hypot(a[1])
}

fn unit(a: [f64; 2]) -> Option<[f64; 2]> {
    let l = len(a);
    (l.is_finite() && l > 1e-12).then(|| [a[0] / l, a[1] / l])
}

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

/// The page image under a line, decoded.
struct Scan {
    image: PageImage,
    dict: Dict,
    raster: Raster,
    /// User space → image unit square.
    inverse: Matrix,
}

impl Scan {
    /// The topmost image the page draws under `at` (user space).
    fn under(doc: &Document, page: usize, at: [f64; 2]) -> Result<Scan, EditError> {
        let images = crate::images::page_images(doc, page)?;
        let image =
            images.into_iter().rev().find(|i| !i.is_form && i.width > 1 && i.height > 1 && i.object.is_some() && inside(&i.rect, at)).ok_or_else(
                || EditError::Invalid("this text is not over an image the page draws itself (the scan may be inside a form XObject)".into()),
            )?;
        let obj = doc.get(image.object.ok_or_else(|| EditError::Invalid("the scan image has no object".into()))?);
        let Object::Stream(s) = &*obj else { return Err(EditError::Invalid("the scan image is not a stream".into())) };
        let raster = Raster::load(doc, s)?;
        let inverse = Matrix(image.matrix).invert().ok_or_else(|| EditError::Invalid("the scan image has no area".into()))?;
        Ok(Scan { dict: s.dict.clone(), image, raster, inverse })
    }

    /// User space → image pixels (x right, y down).
    fn to_px(&self, p: [f64; 2]) -> [f64; 2] {
        let (u, v) = self.inverse.apply(p[0], p[1]);
        [u * self.raster.w as f64, (1.0 - v) * self.raster.h as f64]
    }

    fn to_user(&self, p: [f64; 2]) -> [f64; 2] {
        let (x, y) = Matrix(self.image.matrix).apply(p[0] / self.raster.w as f64, 1.0 - p[1] / self.raster.h as f64);
        [x, y]
    }
}

/// One line of a scan, measured.
struct Measured {
    line: TextLine,
    frame: Frame,
    m: Measure,
    /// The line's text, for which letters were measured.
    text: String,
}

/// Measure scanned line `line` in `scan`.
fn measure_line(scan: &Scan, line: &TextLine) -> Result<Measured, EditError> {
    let first = line.words.first().ok_or_else(|| EditError::Invalid("the line has no words".into()))?;
    let last = line.words.last().unwrap_or(first);
    let px = |p: [f64; 2]| scan.to_px(p);
    let [bl, _, tl] = first.quad.map(px);
    let br = px(last.quad[1]);
    let mut frame = Frame::of(bl, br, tl).ok_or_else(|| EditError::Invalid("the line has no size in the scan".into()))?;
    let mut spans = Vec::with_capacity(line.words.len());
    let mut height = frame.height;
    for w in &line.words {
        let [a, b, t] = w.quad.map(px);
        let (Some((s0, t0)), Some((s1, _)), Some((_, t1))) = (frame.local(a), frame.local(b), frame.local(t)) else { continue };
        spans.push((s0.min(s1), s0.max(s1)));
        height = height.max(t1 - t0.min(0.0));
    }
    frame.height = height;
    frame.len = spans.iter().map(|s| s.1).fold(frame.len, f64::max);
    if frame.len * frame.height > look_limit() {
        return Err(EditError::Invalid("the line is too large in the scan to edit".into()));
    }
    let m = look::measure(&scan.raster, &frame, &spans)
        .ok_or_else(|| EditError::Invalid(format!("no text could be seen in the scan under \"{}\"", line.text)))?;
    Ok(Measured { line: line.clone(), frame, m, text: line.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ") })
}

/// Pixels a measured line may cover (its frame), a little over a 600 dpi A3 width × 1 inch.
fn look_limit() -> f64 {
    4.0e7
}

/// Glyph metrics of the face text is drawn in (or of the standard font standing in for it):
/// the top of a character's ink (em), its left side bearing (em) and its advance (em).
struct Metrics {
    face: Option<Face>,
    family: Family,
    bold: bool,
    cache: std::cell::RefCell<std::collections::HashMap<char, (f64, f64, f64)>>,
}

impl Metrics {
    fn new(face: Option<Face>, family: Family, bold: bool) -> Metrics {
        Metrics { face, family, bold, cache: Default::default() }
    }

    fn glyph(&self, c: char) -> (f64, f64, f64) {
        if let Some(v) = self.cache.borrow().get(&c) {
            return *v;
        }
        let v = match self.face.as_ref().and_then(|f| f.glyph(c)) {
            Some(g) if g.bbox[3] > g.bbox[1] => (g.bbox[3] / 1000.0, g.bbox[0] / 1000.0, g.advance),
            Some(g) => (0.0, 0.0, g.advance),
            None => {
                // Standard-font proportions.
                let serif = self.family == Family::Times;
                let top = if c.is_whitespace() {
                    0.0
                } else if c.is_ascii_uppercase() || c.is_ascii_digit() || "bdfhklt".contains(c) {
                    if serif { 0.67 } else { 0.72 }
                } else if c.is_alphabetic() && !c.is_ascii() {
                    if serif { 0.8 } else { 0.85 }
                } else if ".,_-~=+:;'\"^`".contains(c) {
                    0.3
                } else {
                    if serif { 0.46 } else { 0.53 }
                };
                let adv = crate::text::standard_width(self.family, self.bold, &c.to_string(), 1.0);
                (top, 0.05, adv)
            }
        };
        self.cache.borrow_mut().insert(c, v);
        v
    }

    /// The tallest ink top among `text`'s letters (em).
    fn top(&self, text: &str) -> f64 {
        text.chars().filter(|c| !c.is_whitespace()).map(|c| self.glyph(c).0).fold(0.0, f64::max)
    }

    /// The width of `text` (em).
    fn advance(&self, text: &str) -> f64 {
        match self.face {
            Some(_) => text.chars().map(|c| self.glyph(c).2).sum(),
            None => crate::text::standard_width(self.family, self.bold, text, 1.0),
        }
    }

    fn lsb(&self, text: &str) -> f64 {
        text.chars().next().map_or(0.0, |c| self.glyph(c).1)
    }
}

/// The base font name whose installed face or look-alike draws `family`.
fn face_name(family: Family) -> &'static str {
    match family {
        Family::Helvetica => "Arial",
        Family::Times => "Times New Roman",
        Family::Courier => "Courier New",
    }
}

fn weight_of(ratio: f64) -> Weight {
    if ratio > 0.118 {
        Weight::Bold
    } else if ratio < 0.06 {
        Weight::Light
    } else {
        Weight::Regular
    }
}

/// The size in pixels of a measured line in a face: from the baseline to the top of its ink,
/// over the tallest letter's height; kept within reason of its box.
fn size_px(ml: &Measured, metrics: &Metrics) -> f64 {
    let top = metrics.top(&ml.text);
    let ink = ml.m.top_t - ml.m.base_t;
    let by_box = ml.frame.height / 0.93;
    let size = if top > 0.2 && ink > 0.0 { ink / top } else { by_box * 0.9 };
    size.clamp(by_box * 0.35, by_box * 1.4)
}

/// User-space units per pixel along `dir` (a unit vector in pixels) at `at`.
fn scale_along(scan: &Scan, at: [f64; 2], dir: [f64; 2]) -> f64 {
    len(sub(scan.to_user([at[0] + dir[0], at[1] + dir[1]]), scan.to_user(at)))
}

/// What a line looks like, with its measured style resolved.
struct Style {
    family: Family,
    bold: bool,
    italic: bool,
    weight: Weight,
    serif: bool,
    /// Size in pixels and in points.
    px: f64,
    pt: f64,
    ink: [f64; 3],
}

fn resolve_style(scan: &Scan, ml: &Measured, style: &BlockStyle) -> Style {
    let serif = ml.m.serif();
    let provisional = Metrics::new(None, if serif { Family::Times } else { Family::Helvetica }, false);
    let weight = weight_of(ml.m.stroke / size_px(ml, &provisional).max(1e-6));
    let (family, bold, italic) = style.family.unwrap_or((if serif { Family::Times } else { Family::Helvetica }, weight == Weight::Bold, false));
    let bold = style.bold.unwrap_or(bold);
    let metrics = Metrics::new(pdfcraft_fonts::faces::face_for(face_name(family), bold, italic), family, bold);
    let px = size_px(ml, &metrics);
    let pt = px * scale_along(scan, ml.frame.o, ml.frame.ay);
    let ink = ml.m.ink.map(|v| f64::from(v / 255.0).clamp(0.0, 1.0));
    Style { family, bold, italic, weight, serif, px, pt, ink }
}

/// Measure scanned line `line` (an index into [`crate::text_lines`]) on `page`: how its text
/// looks in the scan.
pub fn scan_look(doc: &Document, page: usize, line: usize) -> Result<ScanLook, EditError> {
    let lines = crate::text::text_lines(doc, page)?;
    let l = lines.get(line).ok_or_else(|| EditError::Invalid(format!("page {} has no line {}", page + 1, line + 1)))?;
    if !l.scanned {
        return Err(EditError::Invalid(format!("line {} is not recognised text over a scan", line + 1)));
    }
    let scan = Scan::under(doc, page, centre(l.rect))?;
    let ml = measure_line(&scan, l)?;
    let st = resolve_style(&scan, &ml, &BlockStyle::default());
    let (a, b) = baseline_fit(&ml.m);
    let s0 = ml.m.words.first().and_then(|w| w.ink_s).map_or(0.0, |s| s.0);
    let origin = scan.to_user(ml.frame.at(s0, a + b * s0));
    Ok(ScanLook {
        background: ml.m.bg.map(|v| f64::from(v / 255.0)),
        ink: st.ink,
        size: st.pt,
        weight: st.weight,
        stroke: ml.m.stroke / st.px.max(1e-6),
        serif: st.serif,
        baseline: origin,
        angle: b.atan().to_degrees() * if is_mirrored(&scan, &ml.frame) { -1.0 } else { 1.0 },
        grain: f64::from(ml.m.noise),
    })
}

/// Whether the frame is mirrored in user space (up is clockwise from along).
fn is_mirrored(scan: &Scan, f: &Frame) -> bool {
    let o = scan.to_user(f.o);
    let a = sub(scan.to_user(f.at(1.0, 0.0)), o);
    let u = sub(scan.to_user(f.at(0.0, 1.0)), o);
    a[0] * u[1] - a[1] * u[0] < 0.0
}

/// The line's baseline as `t = a + b·s`: the words' baselines fitted, or the line's when they
/// don't agree on a slope.
fn baseline_fit(m: &Measure) -> (f64, f64) {
    let b = m.slope();
    if b == 0.0 {
        return (m.base_t, 0.0);
    }
    let pts: Vec<(f64, f64)> =
        m.words.iter().filter_map(|w| Some((w.ink_s.map_or((w.box_s.0 + w.box_s.1) / 2.0, |(x, y)| (x + y) / 2.0), w.base_t?))).collect();
    let n = pts.len().max(1) as f64;
    let (ms, mt) = (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
    (mt - b * ms, b)
}

/// What to edit.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Target {
    /// A word of line `line`: the range of its drawn words ([`TextLine::words`]) it is.
    Word {
        line: usize,
        words: std::ops::Range<usize>,
    },
    Line(usize),
    /// A paragraph: its lines, rewrapped.
    Paragraph(Vec<usize>),
}

/// One run of new text: where its baseline starts (user space), its direction and up vectors,
/// and its horizontal scaling.
struct Run {
    text: String,
    origin: [f64; 2],
    u: [f64; 2],
    v: [f64; 2],
    scale: f64,
}

/// The text direction (user space) of a measured line at `s`: along its fitted baseline, and up.
fn direction(scan: &Scan, ml: &Measured, s: f64) -> Option<([f64; 2], [f64; 2], [f64; 2])> {
    let (a, b) = baseline_fit(&ml.m);
    let p0 = ml.frame.at(s, a + b * s);
    let p1 = ml.frame.at(s + 100.0, a + b * (s + 100.0));
    let (o, e) = (scan.to_user(p0), scan.to_user(p1));
    let u = unit(sub(e, o))?;
    let up = sub(scan.to_user(ml.frame.at(s, a + b * s + 1.0)), o);
    let mut v = [-u[1], u[0]];
    if dot(v, up) < 0.0 {
        v = [u[1], -u[0]];
    }
    Some((o, u, v))
}

/// Edit scanned text: erase `target`'s words from the scan and draw `text` in their place.
pub(crate) fn edit(
    doc: &mut Document,
    page: usize,
    lines: &[TextLine],
    target: Target,
    text: &str,
    style: &BlockStyle,
) -> Result<LineEdit, EditError> {
    let members: Vec<usize> = match &target {
        Target::Word { line, .. } | Target::Line(line) => vec![*line],
        Target::Paragraph(l) => l.clone(),
    };
    let first = members.first().and_then(|i| lines.get(*i)).ok_or_else(|| EditError::Invalid("there is no such line".into()))?;
    if let Some(l) = members.iter().filter_map(|i| lines.get(*i)).find(|l| !l.scanned) {
        return Err(EditError::Invalid(format!("\"{}\" is not recognised text over a scan", l.text)));
    }
    let mut scan = Scan::under(doc, page, centre(first.rect))?;
    let measured: Vec<Measured> = members.iter().filter_map(|i| lines.get(*i)).map(|l| measure_line(&scan, l)).collect::<Result<_, _>>()?;
    let ml0 = measured.first().ok_or_else(|| EditError::Invalid("there is no such line".into()))?;
    let mut st = resolve_style(&scan, ml0, style);
    if measured.len() > 1 {
        // A paragraph's size is its lines' median; it is bold when most of its lines are.
        let styles: Vec<Style> = measured.iter().map(|m| resolve_style(&scan, m, style)).collect();
        let mut pts: Vec<f64> = styles.iter().map(|s| s.pt).collect();
        pts.sort_by(f64::total_cmp);
        st.pt = pts.get(pts.len() / 2).copied().unwrap_or(st.pt);
        if style.bold.is_none() && style.family.is_none() {
            st.bold = styles.iter().filter(|s| s.bold).count() * 2 > styles.len();
        }
    }
    if let Some(pt) = style.size {
        if !(pt.is_finite() && pt > 0.0 && pt < 2000.0) {
            return Err(EditError::Invalid("invalid font size".into()));
        }
        st.pt = pt;
    }
    if let Some(c) = style.color {
        st.ink = c.map(|v| v.clamp(0.0, 1.0));
    }
    let text = text.replace(['\r', '\n', '\t'], " ");
    let words_text: Vec<&str> = text.split_whitespace().collect();
    let joined = words_text.join(" ");
    // What gets erased (per measured line: the indexes of its words) and what gets drawn.
    let mut erase_words: Vec<Vec<usize>> = measured.iter().map(|_| Vec::new()).collect();
    let mut drawn: Vec<String> = Vec::new();
    let mut runs: Vec<Run> = Vec::new();
    // The face, chosen for everything that will be drawn (known once the text is laid out; the
    // candidates are the new text and, for a word that doesn't fit, the rest of its line).
    let rest_of_line = |ml: &Measured, from: usize| ml.line.words.iter().skip(from).map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    let pick = |all: &str| {
        let face = pdfcraft_fonts::faces::face_covering(face_name(st.family), st.bold, st.italic, all);
        Metrics::new(face, st.family, st.bold)
    };
    match &target {
        Target::Word { words, .. } => {
            let ml = ml0;
            let none = || EditError::Invalid("the line has no such word".into());
            let wi = ml.m.words.get(words.start).ok_or_else(none)?;
            let last = ml.m.words.get(words.end.saturating_sub(1)).ok_or_else(none)?;
            let all = format!("{joined} {}", rest_of_line(ml, words.end));
            let metrics = pick(&all);
            let start = wi.ink_s.map_or(wi.box_s.0, |s| s.0) - metrics.lsb(&joined) * st.px;
            let width = metrics.advance(&joined) * st.px;
            let next = ml.m.words.get(words.end).map(|n| n.ink_s.map_or(n.box_s.0, |s| s.0));
            let old_end = last.ink_s.map_or(last.box_s.1, |s| s.1);
            let mut scale = 1.0;
            let mut upto = words.end;
            let mut text = joined.clone();
            if let Some(next) = next {
                let gap = (next - old_end).clamp(0.15 * st.px, 0.35 * st.px);
                let room = next - gap - start;
                if width > room {
                    if width * 0.85 <= room {
                        scale = room / width.max(1e-6);
                    } else {
                        // It doesn't fit: the rest of the line moves along with it.
                        upto = ml.line.words.len();
                        text = all.trim().to_string();
                    }
                }
            }
            erase_words[0] = (words.start..upto).collect();
            let (o, u, v) = direction(&scan, ml, start).ok_or_else(|| EditError::Invalid("the line has no direction".into()))?;
            drawn.push(text.clone());
            runs.push(Run { text, origin: o, u, v, scale });
            return finish(doc, page, &mut scan, &measured, &erase_words, runs, &st, metrics, style, &drawn);
        }
        Target::Line(_) => {
            let ml = ml0;
            let metrics = pick(&joined);
            let w0 = ml.m.words.first();
            let start = w0.map_or(0.0, |w| w.ink_s.map_or(w.box_s.0, |s| s.0)) - metrics.lsb(&joined) * st.px;
            erase_words[0] = (0..ml.line.words.len()).collect();
            let (o, u, v) = direction(&scan, ml, start).ok_or_else(|| EditError::Invalid("the line has no direction".into()))?;
            drawn.push(joined.clone());
            runs.push(Run { text: joined.clone(), origin: o, u, v, scale: 1.0 });
            return finish(doc, page, &mut scan, &measured, &erase_words, runs, &st, metrics, style, &drawn);
        }
        Target::Paragraph(_) => {}
    }
    // A paragraph: rewrapped to its width at its line spacing, from its first line's start.
    let metrics = pick(&joined);
    let w0 = ml0.m.words.first();
    let start = w0.map_or(0.0, |w| w.ink_s.map_or(w.box_s.0, |s| s.0)) - metrics.lsb(&joined) * st.px;
    let (origin, u, v) = direction(&scan, ml0, start).ok_or_else(|| EditError::Invalid("the paragraph has no direction".into()))?;
    let mut baselines = Vec::new();
    let mut width: f64 = 0.0;
    for (i, ml) in measured.iter().enumerate() {
        erase_words[i] = (0..ml.line.words.len()).collect();
        let (a, b) = baseline_fit(&ml.m);
        let s0 = ml.m.words.first().map_or(0.0, |w| w.ink_s.map_or(w.box_s.0, |s| s.0));
        let s1 = ml.m.words.last().map_or(ml.frame.len, |w| w.ink_s.map_or(w.box_s.1, |s| s.1));
        baselines.push(scan.to_user(ml.frame.at(s0, a + b * s0)));
        let end = scan.to_user(ml.frame.at(s1, a + b * s1));
        width = width.max(dot(sub(end, origin), u));
    }
    let mut gaps: Vec<f64> = baselines.windows(2).map(|w| dot(sub(w[0], w[1]), v)).filter(|g| *g > 0.0).collect();
    gaps.sort_by(f64::total_cmp);
    let pitch = match style.line_spacing {
        Some(ls) if ls.is_finite() && ls > 0.0 => ls * st.pt,
        _ => gaps.get(gaps.len() / 2).copied().unwrap_or(st.pt * 1.2),
    };
    let width = match style.width {
        Some(w) if w.is_finite() && w > 0.0 => w,
        _ => width.max(st.pt),
    };
    let advance = |s: &str| metrics.advance(s) * st.pt;
    let wrapped = crate::text::wrap(&joined, width, advance);
    for (j, line) in wrapped.iter().enumerate() {
        let shift = match style.align {
            Some(Align::Center) => (width - advance(line)) / 2.0,
            Some(Align::Right) => width - advance(line),
            _ => 0.0,
        };
        let down = j as f64 * pitch;
        let o = [origin[0] + u[0] * shift - v[0] * down, origin[1] + u[1] * shift - v[1] * down];
        drawn.push(line.clone());
        runs.push(Run { text: line.clone(), origin: o, u, v, scale: 1.0 });
    }
    finish(doc, page, &mut scan, &measured, &erase_words, runs, &st, metrics, style, &drawn)
}

/// Turns text into the codes of the font it is drawn in.
type Encoder = Box<dyn Fn(&str) -> Option<Vec<u8>>>;

/// Erase the words, write the image back, take the old words' invisible text away and draw the
/// new runs.
#[allow(clippy::too_many_arguments)]
fn finish(
    doc: &mut Document,
    page: usize,
    scan: &mut Scan,
    measured: &[Measured],
    erase_words: &[Vec<usize>],
    runs: Vec<Run>,
    st: &Style,
    metrics: Metrics,
    style: &BlockStyle,
    drawn: &[String],
) -> Result<LineEdit, EditError> {
    // 1. Erase: one region per run of consecutive words, between the neighbours left standing.
    let mut rng = Rng::new(0x5ca7_ed17 ^ page as u64);
    let mut dropped: HashSet<usize> = HashSet::new();
    for (ml, words) in measured.iter().zip(erase_words) {
        let Some((&lo, &hi)) = words.first().zip(words.last()) else { continue };
        let ink = |i: usize| ml.m.words.get(i).map(|w| w.ink_s.unwrap_or(w.box_s));
        let (Some(a), Some(b)) = (ink(lo), ink(hi)) else { continue };
        // Up to the neighbours' ink (their pieces aren't the word's; `erase` keeps them), or half
        // an em past the ends of the line (a T's bar overhangs its stem).
        let left = lo.checked_sub(1).and_then(ink).map_or(a.0 - 0.6 * st.px, |p| p.1 + 0.5);
        let right = ink(hi + 1).map_or(b.1 + 0.6 * st.px, |n| n.0 - 0.5);
        let lim = (left.min(a.0), right.max(b.1));
        // From below the descenders to above the accents; pieces of the lines above and below
        // reaching in are told apart by `erase`.
        let h = ml.frame.height;
        let below = (ml.m.base_t - 0.45 * st.px).max(-0.35 * h).min(ml.m.bottom_t - 2.0);
        let above = (ml.m.base_t + 1.05 * st.px).min(1.35 * h).max(ml.m.top_t + 2.0);
        let t = (below, above);
        look::erase(&mut scan.raster, &ml.frame, (a.0, b.1), lim, t, &ml.m, &mut rng);
        dropped.extend(words.iter().filter_map(|i| ml.line.words.get(*i)).map(|w| w.op));
    }
    // 2. The image, written back as a new object under the same resource name.
    let image = doc.add(Object::Stream(scan.raster.encode(&scan.dict)?));
    // 3. The old words' invisible text goes.
    let p = crate::text::page_dict(doc, page)?;
    let streams = crate::text::content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let new_data = crate::text::splice(&pieces, &ops, |i| (Vec::new(), !dropped.contains(&i)));
    let contents = crate::text::rewritten_contents(doc, &streams, new_data);
    let mut res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let mut xo = res.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
    xo.set(scan.image.name.clone().into_bytes(), Object::Ref(image));
    res.set(b"XObject".to_vec(), Object::Dict(xo));
    let mut fonts = res.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    // 4. The font: the face's outlines as a Type 3 font, or a standard font.
    let all: String = drawn.join(" ");
    let (font, label, encode): (String, String, Encoder) = match &metrics.face {
        Some(face) if !all.trim().is_empty() => {
            let t3 = crate::text::outline_type3(doc, &mut fonts, face, &all, None)?;
            // An outline font is one font (at most 240 glyphs): its runs are all in `name`.
            let name = t3.names.first().cloned().ok_or_else(|| EditError::Invalid("the scan's face drew no glyphs".into()))?;
            let label = t3.label.clone();
            (
                name,
                label,
                Box::new(move |s: &str| crate::text::type3_encode(&t3, s).map(|runs| runs.into_iter().flat_map(|(_, bytes)| bytes).collect())),
            )
        }
        _ => {
            crate::drawable([all.as_str()])?;
            let base = st.family.base_font(st.bold, st.italic);
            let name = format!("PCScan{}", base.replace('-', ""));
            let mut f = Dict::new();
            f.set(b"Type".to_vec(), Object::name("Font"));
            f.set(b"Subtype".to_vec(), Object::name("Type1"));
            f.set(b"BaseFont".to_vec(), Object::name(base));
            f.set(b"Encoding".to_vec(), Object::name("WinAnsiEncoding"));
            fonts.set(name.clone().into_bytes(), Object::Dict(f));
            (name, base.to_string(), Box::new(|s: &str| Some(pdfcraft_fonts::win_ansi(s))))
        }
    };
    res.set(b"Font".to_vec(), Object::Dict(fonts));
    doc.update_dict(p.obj, |d| {
        d.set(b"Contents".to_vec(), contents);
        d.set(b"Resources".to_vec(), Object::Dict(res));
    })?;
    // 5. The new text, on top.
    let n = |v: f64| pdfcraft_content::num(v);
    let fmt = |v: f64| match n(v) {
        Object::Int(i) => i.to_string(),
        Object::Real(r) => format!("{r}"),
        _ => "0".into(),
    };
    let [r, g, b] = st.ink;
    let fill = if (r - g).abs() < 0.03 && (g - b).abs() < 0.03 {
        format!("{} g", fmt((r + g + b) / 3.0))
    } else {
        format!("{} {} {} rg", fmt(r), fmt(g), fmt(b))
    };
    // The text state is reset: an OCR layer drawn before (outside q … Q) leaves rendering mode
    // 3 (invisible) behind.
    let mut content = format!("q\nBT\n0 Tr 0 Tc 0 Tw 0 Ts\n{fill}\n/{font} 1 Tf\n").into_bytes();
    let offset = style.offset.filter(|o| o.iter().all(|v| v.is_finite())).unwrap_or([0.0; 2]);
    for run in &runs {
        if run.text.is_empty() {
            continue;
        }
        let bytes = encode(&run.text).ok_or_else(|| EditError::Invalid(format!("\"{}\" can't be drawn in {label}", run.text)))?;
        let s = st.pt;
        let m = [run.u[0] * s, run.u[1] * s, run.v[0] * s, run.v[1] * s, run.origin[0] + offset[0], run.origin[1] + offset[1]];
        if !m.iter().all(|v| v.is_finite()) {
            return Err(EditError::Invalid("the new text's position is not a number".into()));
        }
        content.extend_from_slice(format!("{} Tz\n", fmt(run.scale * 100.0)).as_bytes());
        content.extend_from_slice(format!("{} Tm\n", m.map(fmt).join(" ")).as_bytes());
        content.extend(pdfcraft_fonts::literal(&bytes));
        content.extend_from_slice(b" Tj\n");
    }
    content.extend_from_slice(b"ET\nQ\n");
    let page_obj = crate::text::page_dict(doc, page)?;
    crate::place_tagged(doc, &page_obj, "ScanText", content, false)?;
    Ok(LineEdit { substituted: Some(label) })
}

#[cfg(test)]
mod tests;
