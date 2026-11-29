//! Edit text on a scanned page, as Acrobat Pro does after Recognize Text: the recognised words
//! are invisible text over a picture of the page, so changing them alone would change nothing
//! anyone sees. Editing a word, a line or a paragraph of a scan instead
//!
//! 1. measures how the old text looks in the page image ([`look::measure`]): the paper and ink
//!    colours, the baseline and its slope, the height of the letters (hence the size in points),
//!    the stroke weight (regular or bold), whether the face has serifs, how soft the edges are;
//! 2. erases the old words from the image ([`look::erase`]: only the pixels that aren't paper are
//!    repainted, from the paper around them with its grain);
//! 3. draws the new letters in a matching face from [`pdfcraft_fonts::faces`] (installed, else an
//!    open look-alike; sans unless serifs were seen, bold when the strokes are heavy), either
//!    *into the scan* ([`ScanInk::Raster`], [`ink`]: at the image's resolution, as heavy and as
//!    soft as the letters around them, in the ink's colour and grain, thresholded on a bi-level
//!    image), or as crisp vector outlines over it ([`ScanInk::Vector`]); [`ScanInk::Auto`] draws
//!    into degraded scans (below 250 dpi, soft, grainy, bi-level or palette images);
//! 4. writes the image back as a new XObject (a JPEG stays a JPEG; other images become Flate with
//!    a PNG predictor; the colour space, `/Decode`, `/SMask` and every other entry are kept); and
//! 5. writes the edited lines' invisible text again ([`layer`]): untouched words where they were,
//!    the new words over the new letters, each line one line along its measured baseline, so
//!    search and copy find the new text (and not the old), a crooked line still reads as one
//!    line, and the line can be edited again like any recognised line.
//!
//! Without any face to draw with (no installed font and no look-alikes), the new text is drawn
//! as visible text in a standard font instead, outside the recognised layer.
//!
//! A *scanned line* ([`TextLine::scanned`]) is invisible text (rendering mode 3 or 7), or text a
//! later opaque picture paints over ([`covered`]), whose box lies on an image drawn by the page:
//! PdfCraft's own text layer (`/OCR` marked content, fonts `/PCHelv` and `/PCOcr…`), the layers
//! other OCR tools write alike (Adobe Scan, iOS: mode 3), and Microsoft Lens's (visible Courier
//! words drawn first, the photo over them). The rewritten layer stays where the old words were,
//! in glyphless fonts: under the photo, and invisible whatever the rendering mode.

mod cache;
mod covered;
mod family;
mod fit;
pub(crate) mod ink;
pub(crate) mod inpaint;
pub(crate) mod layer;
pub(crate) mod look;
pub(crate) mod placed;
pub(crate) mod raster;
mod stored;

use pdfcraft_content::{Matrix, Pieces};
use pdfcraft_cos::{Dict, Document, Object};
use pdfcraft_fonts::faces::{Face, GlyphPath};

use crate::EditError;
use crate::added::{Align, Family};
use crate::text::{BlockStyle, LineEdit, ShownWord, TextLine};
use layer::LayerWord;
use look::{Frame, Measure, Rng};
use raster::Raster;

pub use covered::{Cover, painted_over};
pub(crate) use covered::{check_shown, covered_runs};

/// How heavy a scan's strokes are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    Light,
    Regular,
    Bold,
}

/// How the new letters of a scan edit are drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScanInk {
    /// Into the scan on a degraded one (below 250 dpi, soft or grainy, bi-level or palette
    /// images), as vector outlines on a clean one.
    #[default]
    Auto,
    /// Crisp vector outlines over the scan.
    Vector,
    /// Into the scan's own pixels ("scan-matched"): at its resolution, with its blur, stroke
    /// weight, ink colour and grain.
    Raster,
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
    /// The evidence for `serif`: how much wider the stems' ink is at their feet than across the
    /// x-height (median ratio; serif faces' feet are two or three times as wide), and the
    /// thickness of horizontal strokes over vertical ones (serif faces' are thinner), when the
    /// scan shows them.
    pub feet: Option<f64>,
    pub contrast: Option<f64>,
    /// Whether the letters lean (italic or oblique), and by how much (degrees from upright,
    /// positive leaning right).
    pub italic: bool,
    pub slant: f64,
    /// Where the baseline starts (user space) and its direction (degrees counter-clockwise from
    /// the user-space x axis; a few degrees on a crooked scan).
    pub baseline: [f64; 2],
    pub angle: f64,
    /// The paper's grain (standard deviation of its lightness, 0–255).
    pub grain: f64,
    /// The scan's resolution along the line (pixels per inch) and how soft its letters' edges are
    /// (Gaussian σ in pixels; 0 when it couldn't be read).
    pub dpi: f64,
    pub blur: f64,
    /// Whether [`ScanInk::Auto`] draws new text into this scan.
    pub scan_matched: bool,
    /// The family new text is drawn in: the one the letters match best (a base font name such as
    /// "Calibri", drawn by that font when installed or its look-alike), or "Arial" or "Times New
    /// Roman" by the serifs when the line has no words to compare; whether it is fixed-pitch; and
    /// how each family compared, best first (empty when none was).
    pub family: Option<String>,
    pub monospace: bool,
    pub families: Vec<FamilyScore>,
    /// The strokes' thickness over the x-height, and what the matched face's regular and bold
    /// give for the same text, read the same way.
    pub stroke_xh: f64,
    pub face_stroke: Option<[f64; 2]>,
    /// The page's usual strokes over what the matched face gives (regular), when weighed: the
    /// line's weight is read relative to it.
    pub page_weight: Option<f64>,
    /// The sizes (points) the line's x-height band, its tall letters' top and the top of all its
    /// ink read as in the face, when they could be read (`size` is decided from them).
    pub size_from: [Option<f64>; 3],
}

/// How well one family matched a scanned line ([`ScanLook::families`]).
#[derive(Clone, Debug, PartialEq)]
pub struct FamilyScore {
    pub name: String,
    pub score: f64,
    /// The words' ink width over the face's prediction (log ratio, median over the words) and
    /// its spread; the shapes' normalised correlation, when compared.
    pub width: f64,
    pub spread: f64,
    pub shape: Option<f64>,
    pub letters: Option<f64>,
    pub stretch: Option<f64>,
}

/// Mark the lines that are recognised text over a scan: invisible, with their centre on an
/// image the page shows (drawn by the page or by a form it draws). Text a later picture paints
/// over ([`covered`]: Microsoft Lens writes its recognised words visibly, then the photo on top)
/// is hidden as much as invisible text is, and is a scan's recognised text too when the pictures
/// are the page's rendition of its text ([`Cover::Image`]); text a later filled shape paints over
/// (white-out), or a picture over a few words of an otherwise readable page, is hidden but not
/// scanned.
pub(crate) fn mark_scanned(doc: &Document, page: usize, lines: &mut [TextLine]) {
    // Painted-over text was read as invisible already ([`covered::covered_runs`]).
    if !lines.iter().any(|l| l.invisible) {
        return;
    }
    let covers = covered::covers(doc, page, lines);
    let Ok(images) = placed::shown_images(doc, page) else { return };
    let rects: Vec<[f64; 4]> = images.iter().filter(|i| i.width > 1 && i.height > 1).map(|i| i.rect).collect();
    for (l, c) in lines.iter_mut().zip(&covers) {
        let at = centre(l.rect);
        l.scanned = l.invisible
            && !matches!(c, Some(Cover::Shape | Cover::Picture))
            && !l.vertical
            && !l.words.is_empty()
            && rects.iter().any(|r| inside(r, at));
    }
}

impl TextLine {
    /// Whether the line can't be seen: drawn invisibly (rendering mode 3 or 7), or painted over by
    /// a picture or a filled shape drawn after it ([`painted_over`]).
    pub fn hidden(&self) -> bool {
        self.invisible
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

fn add(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

fn mul(a: [f64; 2], k: f64) -> [f64; 2] {
    [a[0] * k, a[1] * k]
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
    image: placed::ShownImage,
    dict: Dict,
    raster: Raster,
    /// User space → image unit square.
    inverse: Matrix,
    /// The looks earlier vector edits stored on the page ([`stored`]).
    looks: Vec<stored::StoredLook>,
    /// The page, and which picture this is ([`cache`]).
    page: usize,
    key: cache::Key,
}

impl Scan {
    /// The topmost image the page shows under `at` (user space).
    fn under(doc: &Document, page: usize, at: [f64; 2]) -> Result<Scan, EditError> {
        let images = placed::shown_images(doc, page)?;
        let image = images
            .into_iter()
            .rev()
            .find(|i| i.width > 1 && i.height > 1 && inside(&i.rect, at))
            .ok_or_else(|| EditError::Invalid("this text is not over an image the page shows".into()))?;
        let obj = doc.get(image.object);
        let Object::Stream(s) = &*obj else { return Err(EditError::Invalid("the scan image is not a stream".into())) };
        // Decoded once per picture: an edit after an undo, or the next edit of the same page,
        // finds it decoded.
        let key = cache::Key::of(image.object, s);
        let raster = match cache::image(&key) {
            Some(r) => Raster::clone(&r),
            None => {
                let r = Raster::load(doc, s)?;
                cache::keep_image(key, std::sync::Arc::new(r.clone()));
                r
            }
        };
        let inverse = Matrix(image.matrix).invert().ok_or_else(|| EditError::Invalid("the scan image has no area".into()))?;
        Ok(Scan { dict: s.dict.clone(), image, raster, inverse, looks: stored::on_page(doc, page), page, key })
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
    /// The look an earlier vector edit stored, when the line's letters are its outlines (their
    /// ink no longer in the scan).
    stored: Option<stored::StoredLook>,
}

/// Measure scanned line `line` in `scan`. Its measured words ([`Measure::words`]) are its drawn
/// words ([`TextLine::words`]), one for one.
fn measure_line(scan: &Scan, line: &TextLine) -> Result<Measured, EditError> {
    let first = line.words.first().ok_or_else(|| EditError::Invalid("the line has no words".into()))?;
    let last = line.words.last().unwrap_or(first);
    let px = |p: [f64; 2]| scan.to_px(p);
    let [bl, _, tl] = first.quad.map(px);
    let br = px(last.quad[1]);
    let mut frame = Frame::of(bl, br, tl).ok_or_else(|| EditError::Invalid("the line has no size in the scan".into()))?;
    // Oblong pixels (a 200 × 100 dpi fax): pixels along the line per pixel across it.
    let (k_along, k_up) = (scale_along(scan, frame.o, frame.ax), scale_along(scan, frame.o, frame.ay));
    if k_along > 1e-9 && k_up.is_finite() && (k_up / k_along).is_finite() {
        frame.aspect = k_up / k_along;
    }
    let mut spans = Vec::with_capacity(line.words.len());
    let mut height = frame.height;
    for w in &line.words {
        let [a, b, t] = w.quad.map(px);
        match (frame.local(a), frame.local(b), frame.local(t)) {
            (Some((s0, t0)), Some((s1, _)), Some((_, t1))) => {
                spans.push((s0.min(s1), s0.max(s1)));
                height = height.max(t1 - t0.min(0.0));
            }
            // A word with no extent keeps its place in the list.
            _ => spans.push((0.0, 0.0)),
        }
    }
    frame.height = height;
    frame.len = spans.iter().map(|s| s.1).fold(frame.len, f64::max);
    if frame.len * frame.height > look_limit() {
        return Err(EditError::Invalid("the line is too large in the scan to edit".into()));
    }
    let text = line.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    // Letters an earlier edit drew as outlines: their look is stored, their ink gone from the scan.
    let centres: Vec<[f64; 2]> = line.words.iter().map(|w| mul(add(w.quad[1], w.quad[2]), 0.5)).collect();
    let measured = match stored::for_words(&scan.looks, &centres, true) {
        Some(_) => None,
        None => look::measure(&scan.raster, &frame, &spans),
    };
    let (m, stored) = match measured {
        Some(m) => (m, None),
        None => {
            let look = stored::for_words(&scan.looks, &centres, false)
                .ok_or_else(|| EditError::Invalid(format!("no text could be seen in the scan under \"{}\"", line.text)))?;
            let m = from_stored(scan, &frame, &spans, look)
                .ok_or_else(|| EditError::Invalid(format!("the look stored for \"{}\" doesn't fit the scan", line.text)))?;
            (m, Some(look.clone()))
        }
    };
    Ok(Measured { line: line.clone(), frame, m, text, stored })
}

/// A line measured from the look an earlier vector edit stored for it ([`look::blank`]).
fn from_stored(scan: &Scan, frame: &Frame, spans: &[(f64, f64)], look: &stored::StoredLook) -> Option<Measure> {
    let (s0, t0) = frame.local(scan.to_px([look.base[0], look.base[1]]))?;
    let (s1, t1) = frame.local(scan.to_px([look.base[2], look.base[3]]))?;
    let slope = if (s1 - s0).abs() > 1.0 { (t1 - t0) / (s1 - s0) } else { 0.0 };
    // Image pixels per user space unit across the line.
    let k = 1.0 / scale_along(scan, frame.o, frame.ay).max(1e-9);
    let known = look::Known {
        base_t: t0,
        slope: if slope.is_finite() { slope.clamp(-0.2, 0.2) } else { 0.0 },
        s_ref: s0,
        x_t: t0 + look.x_height * k,
        top_t: t0 + look.top * k,
        bottom_t: t0 - look.bottom * k,
        stroke: look.stroke * k,
        blur: look.blur,
        slant: look.slant,
        ink: look.ink.map(|v| (v * 255.0) as f32),
    };
    look::blank(&scan.raster, frame, spans, &known)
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
        let v = match self.outline(c) {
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

    /// The face's outline of `c` (an Arabic presentation form the face doesn't map: the letter in
    /// that form, by the face's shaping tables, else the isolated letter); a space the face
    /// doesn't map still takes room.
    fn outline(&self, c: char) -> Option<GlyphPath> {
        let face = self.face.as_ref()?;
        face.glyph(c)
            // A face without presentation forms joins the letters with its own shaping tables.
            .or_else(|| crate::bidi::presentation_form(c).and_then(|(letters, before, after)| face.joined_glyph(&letters, before, after)))
            .or_else(|| crate::bidi::isolated_letter(c).and_then(|l| face.glyph(l)))
            .or_else(|| c.is_whitespace().then(|| GlyphPath { ops: Vec::new(), advance: face.advance(' ').unwrap_or(0.25), bbox: [0.0; 4] }))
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

/// `name` with its style as a `/BaseFont` names it ("Calibri,Bold"): an installed font whose
/// PostScript name is the family's own ("Calibri", "Verdana") would otherwise be found in its
/// regular style whatever was asked.
fn styled(name: &str, bold: bool, italic: bool) -> String {
    match (bold, italic) {
        (false, false) => name.to_string(),
        (true, false) => format!("{name},Bold"),
        (false, true) => format!("{name},Italic"),
        (true, true) => format!("{name},BoldItalic"),
    }
}

/// The face for family `name` in the given style ([`styled`]).
fn styled_face(name: &str, bold: bool, italic: bool) -> Option<Face> {
    pdfcraft_fonts::faces::face_for(&styled(name, bold, italic), bold, italic)
}

/// The base font name whose installed face or look-alike draws `family`.
fn face_name(family: Family) -> &'static str {
    match family {
        Family::Helvetica => "Arial",
        Family::Times => "Times New Roman",
        Family::Courier => "Courier New",
    }
}

/// A measured line's stroke (read along it) in pixels across it: on oblong pixels (a 200 × 100 dpi
/// fax) a stroke of so many pixels along the line is half as many across.
fn stroke_across(ml: &Measured) -> f64 {
    ml.m.stroke / aspect(ml)
}

/// Pixels along a measured line per pixel across it ([`look::Frame::aspect`]).
fn aspect(ml: &Measured) -> f64 {
    if ml.frame.aspect.is_finite() && ml.frame.aspect > 0.0 { ml.frame.aspect } else { 1.0 }
}

/// A measured line's strokes as read ([`look::Measure::stroke_read`]) over its x-height, both
/// across the line.
fn stroke_xh(ml: &Measured) -> f64 {
    ml.m.stroke_read / aspect(ml) / (ml.m.x_t - ml.m.base_t).max(1e-6)
}

/// How heavy `face` draws `ml`'s text read the way `ml`'s strokes are ([`family::face_stroke`]:
/// at its x-height, in pixels along the line, and through its blur), over the x-height.
fn face_weight(face: &Face, ml: &Measured) -> Option<f64> {
    family::face_stroke(face, &ml.text, (ml.m.x_t - ml.m.base_t) * aspect(ml), extra_blur(ml.m.blur))
}

/// The weight of strokes `ratio` of the size thick, for a line no face was matched to (digits,
/// scripts the families don't cover). Fitted on the corpus scans' such lines (126): 4 false
/// bolds, none missed, against 9 at 0.118.
fn weight_of(ratio: f64) -> Weight {
    if ratio > 0.13 {
        Weight::Bold
    } else if ratio < 0.06 {
        Weight::Light
    } else {
        Weight::Regular
    }
}

/// What the size of a measured line in a face is read from (pixels): the x-height band over the
/// face's x-height (or, for a line without small letters, over its capitals' height), the tall
/// letters' top over the face's tall letters, and the top of all the ink over the face's tallest
/// letter (which marks over the letters, an accent or a hat, inflate).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SizeFrom {
    pub band: Option<f64>,
    pub tall: Option<f64>,
    pub top: Option<f64>,
    /// Whether the text has no small letters (capitals and digits only): its band is theirs.
    pub caps: bool,
}

/// Letters whose top in the face is within this share of its x-height are small ([`size_from`]).
const SMALL_LETTER: (f64, f64) = (0.8, 1.06);
/// Small letters with an ascender ([`size_from`]).
const ASCENDERS: &str = "bdfhkltßþðđłħβδζθλξб";
/// Letters whose top in the face is within this many x-heights are tall (capitals, ascenders;
/// higher is an accented capital).
const TALL_LETTER: (f64, f64) = (1.15, 1.75);
/// How far apart (log ratio) the tall letters' and the x-height band's sizes may be and still be
/// read together ([`size_px`]).
const SIZE_AGREE: f64 = 0.1;
/// The most a size read from the x-height may be over the recognised box's ([`size_from`]).
const BOX_XH: f64 = 1.1;

/// The evidence for the size of measured line `ml` in `metrics`' face ([`SizeFrom`]).
fn size_from(ml: &Measured, metrics: &Metrics) -> SizeFrom {
    let m = &ml.m;
    let face_xh = metrics.face.as_ref().map_or_else(|| metrics.glyph('x').0, family::x_height);
    let letters: Vec<f64> = ml.text.chars().filter(|c| c.is_alphanumeric()).map(|c| metrics.glyph(c).0).collect();
    let small = letters.iter().filter(|t| (SMALL_LETTER.0 * face_xh..=SMALL_LETTER.1 * face_xh).contains(*t)).count();
    // Tall letters as the ink shows them: capitals, digits and ascenders, not a small letter
    // whose dot or accent makes it tall in the face (the ink's mark stands apart from it).
    let mut tall: Vec<f64> = ml
        .text
        .chars()
        .filter(|c| c.is_alphanumeric() && (!c.is_lowercase() || ASCENDERS.contains(*c)))
        .map(|c| metrics.glyph(c).0)
        .filter(|t| (TALL_LETTER.0 * face_xh..=TALL_LETTER.1 * face_xh).contains(t))
        .collect();
    tall.sort_by(f64::total_cmp);
    // Read in the face as in the scan when the face draws the text, else by its letters' tops.
    let face_tall = if tall.is_empty() {
        None
    } else {
        metrics.face.as_ref().and_then(|f| family::face_tall(f, &ml.text)).or_else(|| tall.get(tall.len() / 2).copied())
    };
    let band_px = m.x_t - m.base_t;
    let ok = |v: f64| (v.is_finite() && v > 0.0).then_some(v);
    // The dense band is the small letters' when the text has enough of them, else the capitals'
    // (and the capitals' too when, read as an x-height, it would make the text much larger than
    // its recognised box: a line of mostly capitals and digits).
    let by_box = ml.frame.height / 0.93;
    let as_xh = (face_xh > 0.2 && small * 4 >= letters.len() && small > 0).then(|| band_px / face_xh).and_then(ok);
    let as_caps = face_tall.and_then(|ft| ok(band_px / ft));
    let band = match (as_xh, as_caps) {
        (Some(x), Some(c)) if x > BOX_XH * by_box && m.cap_t.is_none() => Some(c),
        (Some(x), _) => Some(x),
        (None, c) => c,
    };
    let tall_px = m.cap_t.map(|c| c - m.base_t);
    let tall = match (tall_px, face_tall) {
        (Some(px), Some(ft)) if small > 0 && ft > 0.2 => ok(px / ft),
        _ => None,
    };
    let top = metrics.top(&ml.text);
    let ink = m.top_t - m.base_t;
    let top = (top > 0.2 && ink > 0.0).then(|| ink / top).and_then(ok);
    SizeFrom { band, tall, top, caps: small == 0 && face_tall.is_some() }
}

/// The size in pixels of a measured line in a face: from its tall letters' top over the face's
/// tall letters, the marks over them left out ([`size_from`]; on the corpus scans, whose sizes
/// are known, the closest reading: a median error of 3%, against 4% from the top of the ink and
/// 7% from the x-height band, which reads large on coarse scans). Without tall letters to read,
/// from the top of the ink over the face's tallest letter; when the recognised text has tall
/// letters the ink lacks (a misread, Cyrillic read as Latin say), its x-height over the face's.
/// Kept within reason of the recognised box.
fn size_px(ml: &Measured, metrics: &Metrics) -> f64 {
    let by_box = ml.frame.height / 0.93;
    let f = size_from(ml, metrics);
    let size = match (f.tall, f.band) {
        // Both read alike: the two together.
        (Some(t), Some(b)) if (t / b).ln().abs() <= SIZE_AGREE => (t * b).sqrt(),
        (Some(t), _) => t,
        // Capitals and digits only: their dense band is their height.
        (None, Some(b)) if f.caps => b,
        (None, _) => size_by_top(ml, metrics, f.top.unwrap_or(by_box * 0.9)),
    };
    size.clamp(by_box * 0.35, by_box * 1.4)
}

/// [`size_px`] without tall letters: `top` (the top of the ink over the face's tallest letter),
/// or the x-height over the face's when the recognised text has tall letters as well as small
/// ones and the ink shows one height only (its top is about its x-height).
fn size_by_top(ml: &Measured, metrics: &Metrics, top: f64) -> f64 {
    let tallest = metrics.top(&ml.text);
    let ink = ml.m.top_t - ml.m.base_t;
    let xh = ml.m.x_t - ml.m.base_t;
    let by_box = ml.frame.height / 0.93;
    // Small letters in the text too (else the band read as the x-height is the capitals').
    let small = |face_xh: f64| ml.text.chars().filter(|c| c.is_alphabetic()).any(|c| (0.8 * face_xh..=1.05 * face_xh).contains(&metrics.glyph(c).0));
    match metrics.face.as_ref().map(family::x_height) {
        Some(face_xh)
            if tallest > TALL_TEXT * face_xh
                && xh > 0.0
                && ink < TALL_TEXT * xh
                && small(face_xh)
                // and the band no taller than an x-height of the recognised box's size (the
                // capitals of a line of digits and capitals are a dense band too).
                && xh / face_xh <= BOX_XH * by_box =>
        {
            top.max(xh / face_xh)
        }
        _ => top,
    }
}

/// Letters taller than this many x-heights are tall ([`size_by_top`]).
const TALL_TEXT: f64 = 1.15;

/// User-space units per pixel along `dir` (a unit vector in pixels) at `at`.
fn scale_along(scan: &Scan, at: [f64; 2], dir: [f64; 2]) -> f64 {
    len(sub(scan.to_user([at[0] + dir[0], at[1] + dir[1]]), scan.to_user(at)))
}

/// The em of style `st` in image pixels along line `ml` (a scan's pixels needn't be square: a
/// fax is 200 × 100 dpi, and `st.px` is measured across the line).
fn em_along(scan: &Scan, ml: &Measured, st: &Style) -> f64 {
    let k = scale_along(scan, ml.frame.o, ml.frame.ax);
    if k > 1e-9 && st.pt.is_finite() && st.pt > 0.0 { st.pt / k } else { st.px }
}

/// The scan's resolution along a measured line (pixels per inch).
fn dpi(scan: &Scan, ml: &Measured) -> f64 {
    let s = scale_along(scan, ml.frame.o, ml.frame.ax);
    if s > 1e-9 { 72.0 / s } else { 0.0 }
}

/// What [`look::edge_blur`] reads on perfectly sharp letters sampled by pixels (anti-aliased
/// edges, read between pixel centres), measured on letters drawn by [`ink`] without blur.
pub(crate) const SHARP_EDGE: f64 = 0.57;

/// The blur new letters need on top of a pixel's own area (σ, pixels) to look like letters whose
/// edges read as `total`.
pub(crate) fn extra_blur(total: Option<f64>) -> f64 {
    total.map_or(0.0, |s| (s * s - SHARP_EDGE * SHARP_EDGE).max(0.0).sqrt())
}

/// Whether [`ScanInk::Auto`] draws into this scan: below 250 dpi, visibly soft edges, grainy
/// paper, or samples that can't blend (bi-level, palette, mask).
fn degraded(scan: &Scan, ml: &Measured) -> bool {
    dpi(scan, ml) < 250.0 || extra_blur(ml.m.blur) >= 0.45 || ml.m.noise >= 5.0 || !scan.raster.continuous()
}

/// What a line looks like, with its measured style resolved.
struct Style {
    family: Family,
    /// The base font name the face is looked up by ([`face_name`] of `family`, or the matched
    /// family), and how the families compared.
    face: &'static str,
    families: Vec<family::Scored>,
    face_stroke: Option<[f64; 2]>,
    /// The page's usual weight ([`page_weight`]), when it was weighed.
    page_weight: Option<f64>,
    bold: bool,
    italic: bool,
    weight: Weight,
    serif: bool,
    /// Size in pixels and in points, and what it was read from (pixels).
    px: f64,
    pt: f64,
    size_from: SizeFrom,
    ink: [f64; 3],
}

/// The line's words with their ink along it, for [`family::rank`].
/// (A word may be drawn in pieces: its pieces' text and ink are joined.)
fn line_words(ml: &Measured) -> Vec<family::LineWord> {
    crate::text::word_groups(&ml.line)
        .into_iter()
        .filter_map(|g| {
            let text: String = ml.line.words.get(g.clone())?.iter().map(|w| w.text.trim()).collect();
            let spans: Vec<(f64, f64)> = ml.m.words.get(g)?.iter().filter_map(|w| w.ink_s).collect();
            let ink = (spans.iter().map(|s| s.0).reduce(f64::min)?, spans.iter().map(|s| s.1).reduce(f64::max)?);
            Some(family::LineWord { text, ink })
        })
        .collect()
}

/// The families a line is compared with: the kind its letters read as first.
fn kinds_for(serif: bool) -> [family::Kind; 3] {
    use family::Kind::*;
    if serif { [Serif, Sans, Mono] } else { [Sans, Serif, Mono] }
}

/// Lines of the page a line's weight is weighed against.
const WEIGHT_LINES: usize = 8;

/// How heavy the page's text is drawn: over up to [`WEIGHT_LINES`] other scanned lines of the
/// page (`lines`, those over `scan`'s image other than `ml`), the median of their strokes over
/// what face `name` gives their text (regular). A scanner, a blur or a threshold thickens or thins
/// every line alike, and most lines are regular. `None` with fewer than three lines.
fn page_weight(scan: &Scan, lines: &[TextLine], ml: &Measured, name: &str, italic: bool) -> Option<f64> {
    let face = styled_face(name, false, italic)?;
    // The page's lines are weighed once per picture and face; the edited line is left out of the
    // median.
    let weights = match cache::weights(&scan.key, scan.page, &face.family, italic) {
        Some(w) => w,
        None => {
            let others: Vec<&TextLine> =
                lines.iter().filter(|l| l.scanned && inside(&scan.image.rect, centre(l.rect)) && l.text.chars().count() >= 8).collect();
            let every = others.len().div_ceil(WEIGHT_LINES + 1).max(1);
            let w: Vec<([f64; 4], f64)> = others
                .iter()
                .step_by(every)
                .take(WEIGHT_LINES + 1)
                .filter_map(|l| {
                    let m = measure_line(scan, &visual(l)).ok()?;
                    let reg = face_weight(&face, &m)?;
                    let q = stroke_xh(&m);
                    (q.is_finite() && q > 0.0 && reg > 0.0).then(|| (l.rect, q / reg))
                })
                .collect();
            let w = std::sync::Arc::new(w);
            cache::keep_weights(scan.key, scan.page, &face.family, italic, w.clone());
            w
        }
    };
    let mut ratios: Vec<f64> = weights.iter().filter(|(r, _)| *r != ml.line.rect).map(|(_, q)| *q).take(WEIGHT_LINES).collect();
    if ratios.len() < 3 {
        return None;
    }
    ratios.sort_by(f64::total_cmp);
    ratios.get(ratios.len() / 2).copied()
}

/// Whether a line is bold: its strokes over its x-height (`q`) against what its face gives the
/// same text in regular and bold (`face`), both past the geometric middle (times
/// [`BOLD_MARGIN`]) as they stand and relative to the page's own weight (`page`, a line of the
/// page's usual weight reading as its regular; within [`PAGE_WEIGHT`]). The face's strokes are
/// read the scan's way, at its resolution and through its blur ([`face_weight`]). Fitted on the
/// corpus scans (692 lines, 121 bold): 10 false bolds and 8 bold lines missed in all, against 60
/// and 20 from the old reading (whole-pixel runs, faces drawn sharp at 40 pixels).
fn bold_by_face(q: f64, face: [f64; 2], page: Option<f64>) -> Option<bool> {
    let [reg, bold] = face;
    if !(reg > 0.0 && bold > reg && q.is_finite()) {
        return None;
    }
    let mid = BOLD_MARGIN * (reg * bold).sqrt();
    let rho = page.unwrap_or(1.0).clamp(PAGE_WEIGHT.0, PAGE_WEIGHT.1);
    Some(q > mid && q / rho > mid)
}

const BOLD_MARGIN: f64 = 0.97;
/// Strokes thicker than this share of the x-height (as read) are heavy to [`look::Measure::serif`].
const HEAVY_STROKE: f64 = 0.24;
const PAGE_WEIGHT: (f64, f64) = (0.8, 1.25);

/// `ml`'s style as measured (and as `style` overrides it). With the page's lines (`page`), its
/// family is matched and its weight weighed against theirs; without, it only lends a paragraph
/// its size and weight.
fn resolve_style(scan: &Scan, ml: &Measured, style: &BlockStyle, page: Option<&[TextLine]>) -> Style {
    if let Some(look) = &ml.stored {
        return stored_style(scan, ml, look, style);
    }
    let match_family = page.is_some();
    // Heavy strokes (a bold line's) read with less contrast, serif or not.
    let serif = ml.m.serif(stroke_xh(ml) > HEAVY_STROKE);
    let provisional = Metrics::new(None, if serif { Family::Times } else { Family::Helvetica }, false);
    let weight = weight_of(stroke_across(ml) / size_px(ml, &provisional).max(1e-6));
    let italic0 = ml.m.italic();
    let load = |name: &str, bold: bool, italic: bool| styled_face(name, bold, italic);
    let families = if !match_family || style.family.is_some() {
        Vec::new()
    } else {
        family::rank(&scan.raster, &ml.frame, &ml.m, &line_words(ml), (weight == Weight::Bold, italic0), &kinds_for(serif), &load)
    };
    let matched = families.first().map(|f| (f.name, f.kind));
    let (family, bold, italic) = style.family.unwrap_or((
        match matched.map(|m| m.1) {
            Some(family::Kind::Mono) => Family::Courier,
            Some(family::Kind::Serif) => Family::Times,
            Some(family::Kind::Sans) => Family::Helvetica,
            None if serif => Family::Times,
            None => Family::Helvetica,
        },
        weight == Weight::Bold,
        italic0,
    ));
    let face = match (style.family, matched) {
        (None, Some((name, _))) => name,
        _ => face_name(family),
    };
    let face_stroke = matched.and_then(|(name, _)| {
        let reg = styled_face(name, false, italic0).and_then(|f| face_weight(&f, ml))?;
        let bold = styled_face(name, true, italic0).and_then(|f| face_weight(&f, ml))?;
        Some([reg, bold])
    });
    // The weight, from the face's own strokes when a family matched.
    let mut page_ref = None;
    let q = stroke_xh(ml);
    let by_face = match (matched, face_stroke, page) {
        (Some((name, _)), Some(fs), Some(lines)) => {
            let pw = page_weight(scan, lines, ml, name, italic0);
            page_ref = pw;
            bold_by_face(q, fs, pw)
        }
        _ => None,
    };
    let weight = match by_face {
        Some(true) => Weight::Bold,
        Some(false) if weight == Weight::Bold => Weight::Regular,
        _ => weight,
    };
    let bold = match (style.family, by_face) {
        (None, Some(b)) => b,
        _ => bold,
    };
    let bold = style.bold.unwrap_or(bold);
    let metrics = Metrics::new(styled_face(face, bold, italic), family, bold);
    let px = size_px(ml, &metrics);
    let pt = px * scale_along(scan, ml.frame.o, ml.frame.ay);
    let size_from = size_from(ml, &metrics);
    let ink = ml.m.ink.map(|v| f64::from(v / 255.0).clamp(0.0, 1.0));
    Style { family, face, families, face_stroke, page_weight: page_ref, bold, italic, weight, serif, px, pt, size_from, ink }
}

/// The style of a line an earlier vector edit drew, from the look it stored.
fn stored_style(scan: &Scan, ml: &Measured, look: &stored::StoredLook, style: &BlockStyle) -> Style {
    let known = family::CANDIDATES.iter().find(|(n, _)| *n == look.family);
    let kind = known.map(|k| k.1);
    let (family, bold, italic) = style.family.unwrap_or((
        match kind {
            Some(family::Kind::Mono) => Family::Courier,
            _ if look.serif => Family::Times,
            _ => Family::Helvetica,
        },
        look.bold,
        look.italic,
    ));
    let face = match (style.family, known) {
        (None, Some((name, _))) => name,
        _ => face_name(family),
    };
    let bold = style.bold.unwrap_or(bold);
    let px = look.size / scale_along(scan, ml.frame.o, ml.frame.ay).max(1e-9);
    Style {
        family,
        face,
        families: Vec::new(),
        face_stroke: None,
        page_weight: None,
        bold,
        italic,
        weight: if look.bold { Weight::Bold } else { Weight::Regular },
        serif: look.serif,
        px,
        pt: look.size,
        size_from: SizeFrom::default(),
        ink: look.ink,
    }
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
    let ml = measure_line(&scan, &visual(l))?;
    let st = resolve_style(&scan, &ml, &BlockStyle::default(), Some(&lines));
    let (a, b) = baseline_fit(&ml.m);
    let s0 = ml.m.words.first().and_then(|w| w.ink_s).map_or(0.0, |s| s.0);
    let origin = scan.to_user(ml.frame.at(s0, a + b * s0));
    let mirrored = is_mirrored(&scan, &ml.frame);
    let along = direction(&scan, &ml, s0).map_or([1.0, 0.0], |d| d.1);
    Ok(ScanLook {
        background: ml.m.bg.map(|v| f64::from(v / 255.0)),
        ink: st.ink,
        size: st.pt,
        weight: st.weight,
        stroke: stroke_across(&ml) / st.px.max(1e-6),
        serif: st.serif,
        feet: ml.m.serif_feet,
        contrast: ml.m.stroke_v.map(|v| v / ml.m.stroke_read.max(1e-9)),
        italic: ml.m.italic(),
        slant: ml.m.slant.unwrap_or(0.0).atan().to_degrees() * if mirrored { -1.0 } else { 1.0 },
        baseline: origin,
        angle: along[1].atan2(along[0]).to_degrees(),
        grain: f64::from(ml.m.noise),
        dpi: dpi(&scan, &ml),
        blur: ml.m.blur.unwrap_or(0.0),
        scan_matched: degraded(&scan, &ml),
        family: Some(st.face.to_string()),
        monospace: st.families.first().is_some_and(|f| f.kind == family::Kind::Mono),
        families: st
            .families
            .iter()
            .map(|f| FamilyScore {
                name: f.name.to_string(),
                score: f.score,
                width: f.width,
                spread: f.spread,
                shape: f.shape,
                letters: f.letters,
                stretch: f.stretch,
            })
            .collect(),
        stroke_xh: stroke_xh(&ml),
        face_stroke: st.face_stroke,
        page_weight: st.page_weight,
        size_from: {
            let k = scale_along(&scan, ml.frame.o, ml.frame.ay);
            [st.size_from.band, st.size_from.tall, st.size_from.top].map(|v| v.map(|v| v * k))
        },
    })
}

/// Whether the frame is mirrored in user space (up is clockwise from along).
fn is_mirrored(scan: &Scan, f: &Frame) -> bool {
    let o = scan.to_user(f.o);
    let a = sub(scan.to_user(f.at(1.0, 0.0)), o);
    let u = sub(scan.to_user(f.at(0.0, 1.0)), o);
    a[0] * u[1] - a[1] * u[0] < 0.0
}

/// The line's baseline as `t = a + b·s` (frame pixels).
fn baseline_fit(m: &Measure) -> (f64, f64) {
    m.baseline()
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
    /// Words replaced in place, each by one word (two words swapped, across runs of a row too):
    /// the rows of a paragraph that change, each its words in order ([`fit::RowWord`]), and the
    /// paragraph's box (user space), which the new words keep within when they can.
    Words {
        rows: Vec<Vec<fit::RowWord>>,
        bound: [f64; 4],
    },
}

/// A change to scanned paragraph `b` (to read `new`) that replaces words one for one, as a
/// [`Target::Words`]: the same number of words, the changed ones repainted where they stand
/// (consecutive ones as one run), the rest of the paragraph left as it is in the scan. `None`
/// when the word counts differ or the paragraph's words can't be told apart in its lines
/// (right-to-left text, a word hyphenated across rows).
pub(crate) fn word_changes(lines: &[TextLine], b: &crate::text::TextBlock, new: &str) -> Option<Target> {
    if b.rtl || b.vertical {
        return None;
    }
    let mut rows: Vec<Vec<fit::RowWord>> = Vec::new();
    let mut old: Vec<String> = Vec::new();
    for row in &b.rows {
        let mut r = Vec::new();
        for &li in row {
            let l = lines.get(li)?;
            if !l.scanned || l.rtl {
                return None;
            }
            let vl = visual(l);
            for g in crate::text::word_groups(&vl) {
                let text: String = vl.words.get(g.clone())?.iter().map(|w| w.text.trim()).collect();
                if !text.is_empty() {
                    old.push(text);
                    r.push(fit::RowWord { line: li, words: g, new: None });
                }
            }
        }
        rows.push(r);
    }
    let new: Vec<&str> = new.split_whitespace().collect();
    if new.len() != old.len() || !old.iter().map(String::as_str).eq(b.text.split_whitespace()) {
        return None;
    }
    for (k, w) in rows.iter_mut().flatten().enumerate() {
        let (o, n) = (old.get(k)?, new.get(k)?);
        if o != n {
            w.new = Some((*n).to_string());
        }
    }
    rows.retain(|r| r.iter().any(|w| w.new.is_some()));
    (!rows.is_empty()).then_some(Target::Words { rows, bound: b.rect })
}

/// Most words of a line compared word by word ([`line_changes`]).
const MAX_DIFF_WORDS: usize = 512;

/// A scanned line `line` (index `li`) retyped as `new` (its words), as the words that change: the
/// old and new words lined up by their longest common run (a word-level diff), each stretch of
/// changed words replaced by the new words in its place, a word inserted joined to the word before
/// it (the first word, for one at the start), a word deleted replaced by nothing. Every other word
/// is left as it is in the scan: what the recognition read for it never becomes its text, and its
/// pixels stay. `Some(empty)` when the words are the same; `None` for a line that can't be told
/// apart word by word (right to left, vertical, too long).
fn line_changes(li: usize, line: &TextLine, new: &[&str]) -> Option<Vec<fit::RowWord>> {
    if line.rtl || line.vertical {
        return None;
    }
    let vl = visual(line);
    let mut row: Vec<fit::RowWord> = Vec::new();
    let mut old: Vec<String> = Vec::new();
    for g in crate::text::word_groups(&vl) {
        let text: String = vl.words.get(g.clone())?.iter().map(|w| w.text.trim()).collect();
        if !text.is_empty() {
            old.push(text);
            row.push(fit::RowWord { line: li, words: g, new: None });
        }
    }
    if old.is_empty() || old.len() > MAX_DIFF_WORDS || new.len() > MAX_DIFF_WORDS {
        return None;
    }
    if old.iter().map(String::as_str).eq(new.iter().copied()) {
        return Some(Vec::new());
    }
    // The longest common subsequence of words, from the end (`lcs[i][j]`: of `old[i..]`, `new[j..]`).
    let (n, m) = (old.len(), new.len());
    let mut lcs = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            let v = if old.get(i).map(String::as_str) == new.get(j).copied() {
                lcs.get(i + 1).and_then(|r| r.get(j + 1)).map_or(0, |v| v.saturating_add(1))
            } else {
                let down = lcs.get(i + 1).and_then(|r| r.get(j)).copied().unwrap_or(0);
                let right = lcs.get(i).and_then(|r| r.get(j + 1)).copied().unwrap_or(0);
                down.max(right)
            };
            if let Some(c) = lcs.get_mut(i).and_then(|r| r.get_mut(j)) {
                *c = v;
            }
        }
    }
    let at = |i: usize, j: usize| lcs.get(i).and_then(|r| r.get(j)).copied().unwrap_or(0);
    // Walk it: the stretches of changed words between the matched ones.
    let (mut i, mut j) = (0usize, 0usize);
    let (mut ci, mut cj) = (0usize, 0usize);
    let mut changes: Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> = Vec::new();
    while i < n || j < m {
        if i < n && j < m && old.get(i).map(String::as_str) == new.get(j).copied() {
            if ci < i || cj < j {
                changes.push((ci..i, cj..j));
            }
            i += 1;
            j += 1;
            (ci, cj) = (i, j);
        } else if j < m && (i >= n || at(i, j + 1) >= at(i + 1, j)) {
            j += 1;
        } else {
            i += 1;
        }
    }
    if ci < n || cj < m {
        changes.push((ci..n, cj..m));
    }
    for (o, w) in changes {
        let words = new.get(w).map(|ws| ws.join(" ")).unwrap_or_default();
        if o.is_empty() {
            // Inserted between unchanged words: joined to the word before (or the first word).
            let k = o.start.saturating_sub(1);
            let kept = old.get(k)?;
            let text = if o.start == 0 { format!("{words} {kept}") } else { format!("{kept} {words}") };
            row.get_mut(k)?.new = Some(text);
            continue;
        }
        for (x, k) in o.enumerate() {
            row.get_mut(k)?.new = Some(if x == 0 { words.clone() } else { String::new() });
        }
    }
    Some(row)
}

/// One run of new text: where its baseline starts (user space), its direction and up vectors,
/// its horizontal scaling, and its size over the style's (below 1 only when it can't fit the room
/// it has otherwise, [`fit::fit`]).
#[derive(Clone)]
struct Run {
    text: String,
    origin: [f64; 2],
    u: [f64; 2],
    v: [f64; 2],
    scale: f64,
    shrink: f64,
    /// The size its recognised words are written at (the style's when `None`).
    em: Option<f64>,
    /// Optional `[lo, hi]` bounds along `u` from `origin` (user space) for this run's invisible
    /// recognised text layer, keeping it from overlapping neighbouring unedited words on the row
    /// without shifting the painted letters.
    layer_bounds: Option<(f64, f64)>,
}

/// The size an edited line's recognised words are written at: the line's own, so it stays one
/// paragraph with the lines around it (the letters drawn may be measured another size).
fn layer_size(ml: &Measured, st: &Style) -> f64 {
    if ml.line.size.is_finite() && ml.line.size > 0.0 { ml.line.size } else { st.pt }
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

/// One word of an edited line's new recognised text: an untouched word (already placed) or the
/// words of run `i`.
enum Slot {
    Kept(LayerWord),
    Run(usize),
}

/// The recognised words of `ml`'s word groups `groups` (ranges of [`TextLine::words`]), placed
/// along the line's fitted baseline over their ink.
fn kept_words(scan: &Scan, ml: &Measured, groups: &[std::ops::Range<usize>], pt: f64) -> Vec<Slot> {
    let (a, b) = baseline_fit(&ml.m);
    let mut out = Vec::new();
    for g in groups {
        let text: String = ml.line.words.get(g.clone()).map(|ws| ws.iter().map(|w| w.text.trim()).collect()).unwrap_or_default();
        let spans: Vec<(f64, f64)> = ml.m.words.get(g.clone()).map(|ws| ws.iter().map(|w| w.ink_s.unwrap_or(w.box_s)).collect()).unwrap_or_default();
        let (Some(s0), Some(s1)) = (spans.iter().map(|s| s.0).reduce(f64::min), spans.iter().map(|s| s.1).reduce(f64::max)) else { continue };
        let Some((o, _, v)) = direction(scan, ml, s0) else { continue };
        let e = scan.to_user(ml.frame.at(s1, a + b * s1));
        if text.is_empty() {
            continue;
        }
        out.push(Slot::Kept(LayerWord { text, origin: o, across: sub(e, o), up: mul(v, pt) }));
    }
    out
}

/// Replace scanned line `line` (an index into [`crate::text_lines`]) on `page`, or its word
/// `word` (0-based, as [`crate::replace_word`] counts), with `text`, drawn as `style` says (its
/// [`BlockStyle::scan_ink`] chooses between drawing into the scan and outlines over it).
pub fn edit_scanned(
    doc: &mut Document,
    page: usize,
    line: usize,
    word: Option<usize>,
    text: &str,
    style: &BlockStyle,
) -> Result<LineEdit, EditError> {
    let lines = crate::text::text_lines(doc, page)?;
    let l = lines.get(line).ok_or_else(|| EditError::Invalid(format!("page {} has no line {}", page + 1, line + 1)))?;
    let target = match word {
        Some(w) => {
            let words = word_range(l, w)
                .ok_or_else(|| EditError::Invalid(format!("line {} has {} words, not {}", line + 1, crate::text::word_groups(l).len(), w + 1)))?;
            Target::Word { line, words }
        }
        None => Target::Line(line),
    };
    edit(doc, page, &lines, target, text, style)
}

/// `line` with its drawn words in the order they stand on the page (left to right along the
/// words' own direction), whatever order they were drawn in (right-to-left text is drawn from
/// the right).
fn visual(line: &TextLine) -> TextLine {
    let mut l = line.clone();
    if !l.rtl {
        l.words = l.words.iter().flat_map(|w| split_shown(w, &l.base_font)).collect();
    }
    let Some(first) = l.words.first() else { return l };
    let along = sub(first.quad[1], first.quad[0]);
    let key = |w: &ShownWord| dot(add(w.quad[0], w.quad[1]), along);
    l.words.sort_by(|a, b| key(a).total_cmp(&key(b)));
    l
}

/// Most words one drawn word is split into ([`split_shown`]).
const MAX_PIECES: usize = 512;

/// A drawn word that holds several words (an OCR layer that writes a whole line with one `Tj`)
/// as one piece per word: its box divided by the widths of its text in its font (standard
/// metrics, Helvetica's for a font without them), each piece one word, all of them standing for
/// the same operator (its position and advance, so the layer is rewritten as before). The ink
/// found under each piece ([`look::measure`]) puts the boundaries right where the widths don't.
fn split_shown(w: &ShownWord, font: &str) -> Vec<ShownWord> {
    let text = w.text.as_str();
    let pieces: Vec<(usize, &str)> = text.split_whitespace().map(|p| (p.as_ptr() as usize - text.as_ptr() as usize, p)).collect();
    if pieces.len() < 2 || pieces.len() > MAX_PIECES {
        return vec![w.clone()];
    }
    let width = |s: &str| pdfcraft_fonts::pdf::standard_text_width(font, s, 1.0);
    let total = width(text);
    if !(total.is_finite() && total > 0.0) {
        return vec![w.clone()];
    }
    let [bl, br, tl] = w.quad;
    let along = sub(br, bl);
    let up = sub(tl, bl);
    pieces
        .into_iter()
        .map(|(at, p)| {
            let a = text.get(..at).map_or(0.0, width) / total;
            let b = a + width(p) / total;
            let start = add(bl, mul(along, a));
            let end = add(bl, mul(along, b));
            ShownWord { text: p.to_string(), quad: [start, end, add(start, up)], ..w.clone() }
        })
        .collect()
}

/// The drawn words (in page order, see [`visual`]) that make up word `word` of a scanned line, counting
/// its words in reading order ([`TextLine::text`]): a right-to-left line's words are drawn from
/// the left, so its first word is its last drawn.
pub(crate) fn word_range(line: &TextLine, word: usize) -> Option<std::ops::Range<usize>> {
    let line = visual(line);
    let groups = crate::text::word_groups(&line);
    let i = if line.rtl { groups.len().checked_sub(1)?.checked_sub(word)? } else { word };
    groups.get(i).cloned()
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
    let text = text.replace(['\r', '\n', '\t'], " ");
    let words_text: Vec<&str> = text.split_whitespace().collect();
    let joined = words_text.join(" ");
    // A line retyped: only the words that change are repainted (see [`line_changes`]).
    let target = match target {
        Target::Line(li) => match lines.get(li).and_then(|l| Some((l, line_changes(li, l, &words_text)?))) {
            Some((_, row)) if row.iter().all(|w| w.new.is_none()) => return Ok(LineEdit { substituted: None }),
            Some((l, row)) => Target::Words { rows: vec![row], bound: l.rect },
            None => Target::Line(li),
        },
        t => t,
    };
    // A word of a left-to-right line is a row of one line with one word changed.
    let target = match target {
        Target::Word { line, words } if lines.get(line).is_some_and(|l| !l.rtl) => {
            let l = lines.get(line).ok_or_else(|| EditError::Invalid("there is no such line".into()))?;
            let groups = crate::text::word_groups(&visual(l));
            let mut row: Vec<fit::RowWord> =
                groups.into_iter().map(|g| fit::RowWord { line, new: (g == words).then(|| joined.clone()), words: g }).collect();
            if !row.iter().any(|w| w.new.is_some()) {
                row = vec![fit::RowWord { line, words, new: Some(joined.clone()) }];
            }
            Target::Words { rows: vec![row], bound: l.rect }
        }
        t => t,
    };
    let members: Vec<usize> = match &target {
        Target::Word { line, .. } | Target::Line(line) => vec![*line],
        Target::Paragraph(l) => l.clone(),
        // The line of the first changed word first (its look is the new words'), then the rows'
        // other lines (where their words are, for the room the new ones have).
        Target::Words { rows, .. } => {
            let mut m: Vec<usize> = Vec::new();
            for w in rows.iter().flatten().filter(|w| w.new.is_some()).chain(rows.iter().flatten()) {
                if !m.contains(&w.line) {
                    m.push(w.line);
                }
            }
            m
        }
    };
    let first = members.first().and_then(|i| lines.get(*i)).ok_or_else(|| EditError::Invalid("there is no such line".into()))?;
    if let Some(l) = members.iter().filter_map(|i| lines.get(*i)).find(|l| !l.scanned) {
        return Err(EditError::Invalid(format!("\"{}\" is not recognised text over a scan", l.text)));
    }
    let mut scan = Scan::under(doc, page, centre(first.rect))?;
    let measured: Vec<Measured> = members.iter().filter_map(|i| lines.get(*i)).map(|l| measure_line(&scan, &visual(l))).collect::<Result<_, _>>()?;
    let ml0 = measured.first().ok_or_else(|| EditError::Invalid("there is no such line".into()))?;
    let mut st = resolve_style(&scan, ml0, style, Some(lines));
    if measured.len() > 1 && matches!(target, Target::Paragraph(_)) {
        // A paragraph's size is its lines' median; it is bold when most of its lines are.
        let styles: Vec<Style> = measured.iter().skip(1).map(|m| resolve_style(&scan, m, style, None)).collect();
        let mut pts: Vec<f64> = std::iter::once(st.pt).chain(styles.iter().map(|s| s.pt)).collect();
        pts.sort_by(f64::total_cmp);
        st.pt = pts.get(pts.len() / 2).copied().unwrap_or(st.pt);
        if style.bold.is_none() && style.family.is_none() {
            // The other lines weighed like the first: against its face, and the page.
            let face = st.families.first().and_then(|_| Some((styled_face(st.face, false, st.italic)?, styled_face(st.face, true, st.italic)?)));
            let bold_line = |m: &Measured, s: &Style| {
                face.as_ref()
                    .and_then(|(r, b)| {
                        let fs = [face_weight(r, m)?, face_weight(b, m)?];
                        bold_by_face(stroke_xh(m), fs, st.page_weight)
                    })
                    .unwrap_or(s.bold)
            };
            let bold = usize::from(st.bold) + measured.iter().skip(1).zip(&styles).filter(|(m, s)| bold_line(m, s)).count();
            st.bold = bold * 2 > styles.len() + 1;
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
    // What gets erased (per measured line: the indexes of its words) and what gets drawn.
    let mut erase_words: Vec<Vec<usize>> = measured.iter().map(|_| Vec::new()).collect();
    let mut runs: Vec<Run> = Vec::new();
    // The edited lines' recognised words afterwards, line by line.
    let mut layer_lines: Vec<Vec<Slot>> = Vec::new();
    // Words left standing that move along their line (their own pixels), see [`fit::Move`].
    let mut moves: Vec<fit::Move> = Vec::new();
    // The face, chosen for everything that will be drawn (known once the text is laid out; the
    // candidates are the new text and, for a word that doesn't fit, the rest of its line).
    let pick = |all: &str| {
        let face = crate::fallback::face_for(&styled(st.face, st.bold, st.italic), None, st.bold, st.italic, all);
        Metrics::new(face, st.family, st.bold)
    };
    let no_direction = || EditError::Invalid("the line has no direction".into());
    let rtl = ml0.line.rtl;
    let metrics = match &target {
        Target::Word { words, .. } => {
            // Right to left: the new word ends where the old one did, drawn in display order;
            // when it doesn't fit, the words after it (to its left) move along.
            let ml = ml0;
            let none = || EditError::Invalid("the line has no such word".into());
            let wi = ml.m.words.get(words.start).ok_or_else(none)?;
            let last = ml.m.words.get(words.end.saturating_sub(1)).ok_or_else(none)?;
            let metrics = pick(&joined);
            let end = last.ink_s.map_or(last.box_s.1, |s| s.1);
            let text = joined.clone();
            let width = metrics.advance(&crate::bidi::display(&text)) * st.px;
            let prev = words.start.checked_sub(1).and_then(|p| ml.m.words.get(p)).map(|p| p.ink_s.map_or(p.box_s.1, |s| s.1));
            let old_start = wi.ink_s.map_or(wi.box_s.0, |s| s.0);
            let (mut scale, mut shrink) = (1.0, 1.0);
            let from = words.start;
            if let Some(prev) = prev {
                let gap = (old_start - prev).clamp(0.15 * st.px, 0.35 * st.px);
                let room = end - (prev + gap);
                if width > room && room > 0.0 {
                    // Condensed, then smaller: the words after it (to its left) keep their pixels
                    // and their text, never redrawn from what the recognition read.
                    scale = (room / width.max(1e-6)).max(fit::MIN_SCALE);
                    shrink = (room / (width * scale).max(1e-6)).min(1.0);
                }
            }
            let shown = crate::bidi::display(&text);
            let start = end - metrics.advance(&shown) * st.px * scale * shrink;
            if let Some(e) = erase_words.first_mut() {
                *e = (from..words.end).collect();
            }
            let (o, u, v) = direction(&scan, ml, start).ok_or_else(no_direction)?;
            runs.push(Run { text: shown, origin: o, u, v, scale, shrink, em: Some(layer_size(ml, &st)), layer_bounds: None });
            let groups = crate::text::word_groups(&ml.line);
            let before: Vec<_> = groups.iter().filter(|g| g.end <= from).cloned().collect();
            let after: Vec<_> = groups.iter().filter(|g| g.start >= words.end).cloned().collect();
            let mut line = kept_words(&scan, ml, &before, layer_size(ml, &st));
            line.push(Slot::Run(0));
            line.extend(kept_words(&scan, ml, &after, layer_size(ml, &st)));
            layer_lines.push(line);
            metrics
        }
        Target::Words { rows, bound } => {
            let laid = fit::lay_words(&scan, &measured, &members, rows, *bound, &st, &pick)?;
            erase_words = laid.erase;
            runs = laid.runs;
            layer_lines = laid.layer;
            moves = laid.moves;
            laid.metrics
        }
        Target::Line(_) => {
            let ml = ml0;
            let metrics = pick(&joined);
            let shown = if rtl { crate::bidi::display(&joined) } else { joined.clone() };
            let w0 = ml.m.words.first();
            let end = ml.m.words.last().map_or(ml.frame.len, |w| w.ink_s.map_or(w.box_s.1, |s| s.1));
            let px = em_along(&scan, ml, &st);
            let width = metrics.advance(&shown) * px;
            let (start, scale, shrink) = if rtl {
                // Right to left: the line keeps its right end.
                (end - width, 1.0, 1.0)
            } else {
                // Left to right: from its first letter, fitted into the room up to the next ink
                // on its row (within its own length when it can be, see [`fit`]).
                let start = w0.map_or(0.0, |w| w.ink_s.map_or(w.box_s.0, |s| s.0)) - metrics.lsb(&joined) * px;
                let (scale, shrink) = fit::room_fit(&scan, ml, (start, end, None, end), width, px, true).unwrap_or((1.0, 1.0));
                (start, scale, shrink)
            };
            if let Some(e) = erase_words.first_mut() {
                *e = (0..ml.line.words.len()).collect();
            }
            let (o, u, v) = direction(&scan, ml, start).ok_or_else(no_direction)?;
            runs.push(Run { text: shown, origin: o, u, v, scale, shrink, em: Some(layer_size(ml, &st)), layer_bounds: None });
            layer_lines.push(vec![Slot::Run(0)]);
            metrics
        }
        Target::Paragraph(_) => {
            // Rewrapped to the paragraph's width at its line spacing, from its first line's start.
            let metrics = pick(&joined);
            let w0 = ml0.m.words.first();
            let start = w0.map_or(0.0, |w| w.ink_s.map_or(w.box_s.0, |s| s.0)) - metrics.lsb(&joined) * st.px;
            let (origin, u, v) = direction(&scan, ml0, start).ok_or_else(|| EditError::Invalid("the paragraph has no direction".into()))?;
            let mut baselines = Vec::new();
            let mut width: f64 = 0.0;
            for (i, ml) in measured.iter().enumerate() {
                if let Some(e) = erase_words.get_mut(i) {
                    *e = (0..ml.line.words.len()).collect();
                }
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
            let shown = |s: &str| if rtl { crate::bidi::display(s) } else { s.to_string() };
            let advance = |s: &str| metrics.advance(&shown(s)) * st.pt;
            let wrapped = crate::text::wrap(&joined, width, advance);
            for (j, line) in wrapped.iter().enumerate() {
                let shift = match style.align {
                    Some(Align::Center) => (width - advance(line)) / 2.0,
                    Some(Align::Right) => width - advance(line),
                    Some(Align::Left) => 0.0,
                    // Right-to-left paragraphs keep their right edge.
                    _ if rtl => width - advance(line),
                    _ => 0.0,
                };
                let down = j as f64 * pitch;
                let o = [origin[0] + u[0] * shift - v[0] * down, origin[1] + u[1] * shift - v[1] * down];
                layer_lines.push(vec![Slot::Run(runs.len())]);
                runs.push(Run { text: shown(line), origin: o, u, v, scale: 1.0, shrink: 1.0, em: None, layer_bounds: None });
            }
            metrics
        }
    };
    let ink = match style.scan_ink.unwrap_or_default() {
        _ if metrics.face.is_none() => Drawn::Text,
        ScanInk::Raster => Drawn::Raster,
        ScanInk::Vector => Drawn::Vector,
        ScanInk::Auto if degraded(&scan, ml0) => Drawn::Raster,
        ScanInk::Auto => Drawn::Vector,
    };
    // Lines of the rows that lose no word keep their recognised text as it is.
    let (measured, erase_words, layer_lines) = if matches!(target, Target::Words { .. }) {
        let keep: Vec<bool> = erase_words.iter().map(|e| !e.is_empty()).collect();
        // The moves' lines, counted among the lines kept.
        let index: Vec<Option<usize>> = keep
            .iter()
            .scan(0usize, |n, k| {
                let i = k.then_some(*n);
                *n += usize::from(*k);
                Some(i)
            })
            .collect();
        moves = moves.into_iter().filter_map(|mv| Some(fit::Move { m: index.get(mv.m).copied().flatten()?, ..mv })).collect();
        (only(measured, &keep), only(erase_words, &keep), only(layer_lines, &keep))
    } else {
        (measured, erase_words, layer_lines)
    };
    finish(doc, page, &mut scan, &measured, &erase_words, &moves, &runs, &layer_lines, &st, &metrics, style, ink)
}

/// The items of `v` whose `keep` is set.
fn only<T>(v: Vec<T>, keep: &[bool]) -> Vec<T> {
    v.into_iter().zip(keep).filter(|(_, k)| **k).map(|(x, _)| x).collect()
}

/// How the new letters end up on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drawn {
    /// In the scan's pixels.
    Raster,
    /// As outlines over the scan.
    Vector,
    /// As visible text in a standard font (no face to draw outlines with).
    Text,
}

/// One glyph of a run: its character, where it starts along the run (em) and its outline.
struct RunGlyph {
    c: char,
    pen: f64,
    advance: f64,
    outline: Option<GlyphPath>,
}

fn run_glyphs(run: &Run, metrics: &Metrics) -> Vec<RunGlyph> {
    let mut pen = 0.0;
    run.text
        .chars()
        .map(|c| {
            let outline = metrics.outline(c);
            let advance = outline.as_ref().map_or_else(|| metrics.glyph(c).2, |g| g.advance);
            let g = RunGlyph { c, pen, advance, outline };
            pen += advance;
            g
        })
        .collect()
}

/// The em of run `run` in user space: 1000-unit glyph space → user space at pen position 0.
fn run_matrix(run: &Run, pt: f64) -> Matrix {
    let pt = pt * run.shrink;
    let (x, y) = (mul(run.u, pt * run.scale / 1000.0), mul(run.v, pt / 1000.0));
    Matrix([x[0], x[1], y[0], y[1], run.origin[0], run.origin[1]])
}

/// Keep a run's invisible recognised words within `run.layer_bounds` along `run.u` so text
/// extraction never interleaves them with an unedited neighbour whose OCR box slightly overlaps
/// the measured ink. Painted letters are unaffected.
fn clamp_layer_words(run: &Run, words: &mut [LayerWord]) {
    let Some((lo, hi)) = run.layer_bounds else { return };
    if words.is_empty() {
        return;
    }
    let proj = |p: [f64; 2]| {
        let d = sub(p, run.origin);
        d[0] * run.u[0] + d[1] * run.u[1]
    };
    let spans: Vec<(f64, f64)> = words.iter().map(|w| (proj(w.origin), proj(add(w.origin, w.across)))).collect();
    let span_a = spans.iter().map(|s| s.0).fold(f64::INFINITY, f64::min);
    let span_b = spans.iter().map(|s| s.1).fold(f64::NEG_INFINITY, f64::max);
    let len = span_b - span_a;
    if !(len.is_finite() && len > 1e-6) {
        return;
    }
    let target_a = if lo.is_finite() { span_a.max(lo) } else { span_a };
    let target_b = if hi.is_finite() { span_b.min(hi) } else { span_b };
    if target_a == span_a && target_b == span_b {
        return;
    }
    let new_len = target_b - target_a;
    if !(new_len.is_finite() && new_len > 0.5) {
        return;
    }
    let scale = new_len / len;
    for (w, (a, b)) in words.iter_mut().zip(spans) {
        let na = target_a + (a - span_a) * scale;
        let nb = target_a + (b - span_a) * scale;
        w.origin = add(run.origin, mul(run.u, na));
        w.across = mul(run.u, nb - na);
    }
}

/// The words of a run (split at spaces) as recognised words over the letters drawn.
fn run_words(run: &Run, glyphs: &[RunGlyph], pt: f64) -> Vec<LayerWord> {
    let pt = pt * run.shrink;
    let k = pt * run.scale;
    let mut out = Vec::new();
    let mut word: Option<(String, f64, f64)> = None;
    for g in glyphs {
        if g.c.is_whitespace() {
            out.extend(word.take());
            continue;
        }
        let w = word.get_or_insert_with(|| (String::new(), g.pen, g.pen));
        w.0.push(g.c);
        w.2 = g.pen + g.advance;
    }
    out.extend(word.take());
    out.into_iter()
        .map(|(text, a, b)| LayerWord { text, origin: add(run.origin, mul(run.u, a * k)), across: mul(run.u, (b - a) * k), up: mul(run.v, pt) })
        .collect()
}

/// Turns text into the codes of the font it is drawn in.
type Encoder = Box<dyn Fn(&str) -> Option<Vec<u8>>>;

fn fmt(v: f64) -> String {
    match pdfcraft_content::num(v) {
        Object::Int(i) => i.to_string(),
        Object::Real(r) => format!("{r}"),
        _ => "0".into(),
    }
}

/// `words` (indexes) as runs of consecutive ones, in order (a range is never empty).
fn consecutive(words: &[usize]) -> Vec<std::ops::Range<usize>> {
    let mut sorted = words.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for w in sorted {
        match out.last_mut() {
            Some(r) if r.end == w => r.end = w + 1,
            _ => out.push(w..w + 1),
        }
    }
    out
}

/// Erase the words, draw the new letters, write the image back and write the edited lines'
/// recognised text again.
#[allow(clippy::too_many_arguments)]
fn finish(
    doc: &mut Document,
    page: usize,
    scan: &mut Scan,
    measured: &[Measured],
    erase_words: &[Vec<usize>],
    moves: &[fit::Move],
    runs: &[Run],
    layer_lines: &[Vec<Slot>],
    st: &Style,
    metrics: &Metrics,
    style: &BlockStyle,
    drawn: Drawn,
) -> Result<LineEdit, EditError> {
    let offset = style.offset.filter(|o| o.iter().all(|v| v.is_finite())).unwrap_or([0.0; 2]);
    let runs: Vec<Run> = runs.iter().map(|r| Run { origin: add(r.origin, offset), ..r.clone() }).collect();
    let glyphs: Vec<Vec<RunGlyph>> = runs.iter().map(|r| run_glyphs(r, metrics)).collect();
    if drawn != Drawn::Text
        && let Some(g) = glyphs.iter().flatten().find(|g| g.outline.is_none())
    {
        let family = metrics.face.as_ref().map_or("the face", |f| f.family.as_str());
        return Err(EditError::Invalid(format!("{family} has no glyph for U+{:04X}", g.c as u32)));
    }
    // 1. Erase: one region per run of consecutive words, between the neighbours left standing.
    let mut rng = Rng::new(0x5ca7_ed17 ^ page as u64);
    let mut regions: Vec<[f64; 4]> = Vec::new();
    for (ml, words) in measured.iter().zip(erase_words).flat_map(|(ml, w)| consecutive(w).into_iter().map(move |r| (ml, r))) {
        let (lo, hi) = (words.start, words.end.saturating_sub(1));
        let ink = |i: usize| ml.m.words.get(i).map(|w| w.ink_s.unwrap_or(w.box_s));
        let (Some(a), Some(b)) = (ink(lo), ink(hi)) else { continue };
        // Up to the neighbours' ink (their pieces aren't the word's; `erase` keeps them), or half
        // an em past the ends of the line (a T's bar overhangs its stem).
        let em = em_along(scan, ml, st);
        let left = lo.checked_sub(1).and_then(ink).map_or(a.0 - 0.6 * em, |p| p.1 + 0.5);
        let right = ink(hi + 1).map_or(b.1 + 0.6 * em, |n| n.0 - 0.5);
        let lim = (left.min(a.0), right.max(b.1));
        // From below the descenders to above the accents; pieces of the lines above and below
        // reaching in are told apart by `erase`.
        let h = ml.frame.height;
        let below = (ml.m.base_t - 0.45 * st.px).max(-0.35 * h).min(ml.m.bottom_t - 2.0);
        let above = (ml.m.base_t + 1.05 * st.px).min(1.35 * h).max(ml.m.top_t + (0.1 * h).max(2.0));
        let t = (below, above);
        look::erase(&mut scan.raster, &ml.frame, (a.0, b.1), lim, t, &ml.m, &mut rng);
        let corners = [(lim.0, t.0), (lim.1, t.0), (lim.0, t.1), (lim.1, t.1)].map(|(s, t)| scan.to_user(ml.frame.at(s, ml.m.t_at(s, t))));
        regions.push(
            corners.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |r, p| [r[0].min(p[0]), r[1].min(p[1]), r[2].max(p[0]), r[3].max(p[1])]),
        );
    }
    // 1b. Words left standing that move along their line: their own pixels, moved by whole
    // pixels (the edited words are erased already, so only theirs are picked up).
    for mv in moves {
        let Some(ml) = measured.get(mv.m) else { continue };
        let em = em_along(scan, ml, st);
        let shift = sub(ml.frame.at(mv.delta, 0.0), ml.frame.at(0.0, 0.0));
        let shift = (shift[0].round(), shift[1].round());
        if !(shift.0.is_finite() && shift.1.is_finite()) || shift.0.abs() > scan.raster.w as f64 || shift.1.abs() > scan.raster.h as f64 {
            continue;
        }
        let h = ml.frame.height;
        let below = (ml.m.base_t - 0.45 * st.px).max(-0.35 * h).min(ml.m.bottom_t - 2.0);
        let above = (ml.m.base_t + 1.05 * st.px).min(1.35 * h).max(ml.m.top_t + (0.1 * h).max(2.0));
        let lim = (mv.span.0 - 0.3 * em, mv.span.1 + 0.6 * em);
        if let Some(mask) = look::ink_mask(&scan.raster, &ml.frame, mv.span, lim, (below, above), &ml.m) {
            look::move_ink(&mut scan.raster, &mask, (shift.0 as i64, shift.1 as i64), &ml.m, &mut rng);
        }
    }
    // 2. Scan-matched letters, drawn into the image.
    let ml0 = measured.first().ok_or_else(|| EditError::Invalid("there is no such line".into()))?;
    if drawn == Drawn::Raster {
        let mut placed = Vec::new();
        for (run, gs) in runs.iter().zip(&glyphs) {
            let em = run_matrix(run, st.pt);
            // 1000-unit em → user → pixels (`to_px` is affine: three points give it).
            let p0 = scan.to_px(run.origin);
            let px = sub(scan.to_px(add(run.origin, [em.0[0], em.0[1]])), p0);
            let py = sub(scan.to_px(add(run.origin, [em.0[2], em.0[3]])), p0);
            let to_px = Matrix([px[0], px[1], py[0], py[1], p0[0], p0[1]]);
            for g in gs {
                if let Some(o) = &g.outline {
                    placed.push((o, Matrix::translate(g.pen * 1000.0, 0.0).then(&to_px)));
                }
            }
        }
        let placed: Vec<ink::Placed> = placed.iter().map(|(g, m)| ink::Placed { glyph: g, to_px: *m }).collect();
        let (a, b) = baseline_fit(&ml0.m);
        let s0 = ml0.m.words.first().map_or(0.0, |w| w.ink_s.map_or(w.box_s.0, |s| s.0));
        // The frame's up unit vector, tilted with the baseline.
        let tilt = (1.0 + b * b).sqrt();
        let up = [(ml0.frame.ay[0] - b * ml0.frame.ax[0]) / tilt, (ml0.frame.ay[1] - b * ml0.frame.ax[1]) / tilt];
        let xh = (ml0.m.x_t - ml0.m.base_t).max(1.0);
        // The face's own stroke for the line's text (the letters the scan's stroke was read
        // over), at the size and set width drawn: a few new letters' runs (an e's bar, an S's
        // spine) say little about the face's stems.
        let own = metrics.face.as_ref().zip(runs.first()).and_then(|(face, run)| {
            let q = family::face_stroke(face, &ml0.text, family::STROKE_XH, 0.0)?;
            let em = em_along(scan, ml0, st) * run.shrink;
            Some(q * family::x_height(face) * em * run.scale)
        });
        let look = ink::InkLook {
            blur: extra_blur(ml0.m.blur),
            stroke: Some(ml0.m.stroke),
            own,
            origin: ml0.frame.at(s0, a + b * s0),
            up,
            band: (0.25 * xh, 0.75 * xh),
        };
        if let Some(grid) = ink::coverage(&placed, &look, scan.raster.w, scan.raster.h) {
            ink::lay(&mut scan.raster, &grid, &ml0.m, &mut rng);
        }
    }
    // 3. The image, written back as a new object under the same resource name.
    let encoded = scan.raster.encode(&scan.dict)?;
    let lossless = encoded.dict.get(b"Filter").and_then(Object::as_name) == Some(&b"FlateDecode"[..]);
    let image = doc.add(Object::Stream(encoded));
    // A losslessly written picture decodes to these very samples: the next edit starts from them.
    if lossless && let Object::Stream(s) = &*doc.get(image) {
        cache::keep_image(cache::Key::of(image, s), std::sync::Arc::new(scan.raster.clone()));
    }
    // 4. The edited lines' recognised text, written again; letters an earlier vector edit drew
    // over erased words go.
    let run_layer: Vec<Vec<LayerWord>> = runs
        .iter()
        .zip(&glyphs)
        .map(|(r, g)| {
            let mut words = run_words(r, g, st.pt);
            clamp_layer_words(r, &mut words);
            if let Some(em) = r.em {
                words.iter_mut().for_each(|w| w.up = mul(r.v, em));
            }
            words
        })
        .collect();
    let new_lines: Vec<Vec<LayerWord>> = layer_lines
        .iter()
        .map(|slots| {
            slots
                .iter()
                .flat_map(|s| match s {
                    Slot::Kept(w) => vec![w.clone()],
                    // Visible standard-font text is found by search itself.
                    Slot::Run(_) if drawn == Drawn::Text => Vec::new(),
                    Slot::Run(i) => run_layer.get(*i).cloned().unwrap_or_default(),
                })
                .collect()
        })
        .collect();
    let p = crate::text::page_dict(doc, page)?;
    let streams = crate::text::content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let old: Vec<&ShownWord> = measured.iter().flat_map(|ml| ml.line.words.iter()).collect();
    let layer = layer::rewrite(&old, &ops, &new_lines).ok_or_else(|| EditError::Invalid("the line's recognised text can't be rewritten".into()))?;
    let stale = layer::ink_over(&ops, &regions);
    let new_data = crate::text::splice(&pieces, &ops, |i| match layer.replace.get(&i) {
        Some(v) => (v.clone(), false),
        None => (Vec::new(), !stale.contains(&i)),
    });
    let contents = crate::text::rewritten_contents(doc, &streams, new_data);
    let mut res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    placed::put_image(doc, &mut res, &scan.image, image)?;
    let mut fonts = res.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    if !layer.fonts.is_empty() {
        let empty = doc.add(Object::Stream(pdfcraft_cos::Stream::flate(Dict::new(), b"")));
        for (name, glyphs) in &layer.fonts {
            if !fonts.contains(name.as_bytes()) {
                let f = crate::invisible_font(doc, glyphs, empty);
                fonts.set(name.clone().into_bytes(), Object::Ref(f));
            }
        }
    }
    // 5. The letters drawn over the scan: outlines, or standard-font text.
    let [r, g, b] = st.ink;
    let fill = if (r - g).abs() < 0.03 && (g - b).abs() < 0.03 {
        format!("{} g", fmt((r + g + b) / 3.0))
    } else {
        format!("{} {} {} rg", fmt(r), fmt(g), fmt(b))
    };
    let mut label = metrics.face.as_ref().map_or_else(
        || st.family.base_font(st.bold, st.italic).to_string(),
        |face| {
            let source = match face.source {
                pdfcraft_fonts::faces::Source::Installed => "installed",
                pdfcraft_fonts::faces::Source::LookAlike => "look-alike",
            };
            format!("{} ({source})", face.family)
        },
    );
    let mut content: Vec<u8> = Vec::new();
    match drawn {
        Drawn::Raster => label.push_str(", drawn into the scan"),
        Drawn::Vector => {
            // The look goes with the letters ([`stored`]): heights in user space, scaled to a
            // size the edit chose.
            let per_px = scale_along(scan, ml0.frame.o, ml0.frame.ay);
            let keep = per_px * if st.px > 0.0 && per_px > 0.0 { st.pt / (st.px * per_px) } else { 1.0 };
            content.extend_from_slice(format!("q\n{fill}\n").as_bytes());
            for (run, gs) in runs.iter().zip(&glyphs) {
                let em = run_matrix(run, st.pt);
                for w in run_words(run, gs, st.pt) {
                    let (lo, hi) = (mul(w.up, -0.21), mul(w.up, 0.72));
                    let end = add(w.origin, w.across);
                    let quad = [add(w.origin, lo), add(end, lo), add(w.origin, hi), add(end, hi)];
                    let bx = quad
                        .iter()
                        .fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |r, p| [r[0].min(p[0]), r[1].min(p[1]), r[2].max(p[0]), r[3].max(p[1])]);
                    if !bx.iter().all(|v| v.is_finite()) {
                        continue;
                    }
                    let end = add(w.origin, w.across);
                    let look = stored::StoredLook {
                        bbox: bx,
                        base: [w.origin[0], w.origin[1], end[0], end[1]],
                        size: st.pt * run.shrink,
                        x_height: keep * (ml0.m.x_t - ml0.m.base_t),
                        top: keep * (ml0.m.top_t - ml0.m.base_t),
                        bottom: keep * (ml0.m.base_t - ml0.m.bottom_t),
                        stroke: keep * ml0.m.stroke,
                        ink: st.ink,
                        blur: ml0.m.blur,
                        family: st.face.to_string(),
                        bold: st.bold,
                        italic: st.italic,
                        serif: st.serif,
                        slant: ml0.m.slant.unwrap_or(0.0),
                    };
                    content.extend_from_slice(format!("/{} {} BDC\n", layer::INK_TAG, look.props()).as_bytes());
                    // The glyphs of this word: those whose pen lies inside it.
                    let k = st.pt * run.shrink * run.scale;
                    let (wa, wb) = (dot(sub(w.origin, run.origin), run.u) / k, dot(sub(add(w.origin, w.across), run.origin), run.u) / k);
                    for g in gs.iter().filter(|g| g.pen >= wa - 1e-9 && g.pen < wb - 1e-9) {
                        let Some(o) = g.outline.as_ref().filter(|o| !o.ops.is_empty()) else { continue };
                        let m = Matrix::translate(g.pen * 1000.0, 0.0).then(&em);
                        if !m.0.iter().all(|v| v.is_finite()) {
                            continue;
                        }
                        content.extend_from_slice(format!("q {} cm\n", m.0.map(fmt).join(" ")).as_bytes());
                        content.extend_from_slice(&o.ops);
                        content.extend_from_slice(b"\nf\nQ\n");
                    }
                    content.extend_from_slice(b"EMC\n");
                }
            }
            content.extend_from_slice(b"Q\n");
        }
        Drawn::Text => {
            let all: String = runs.iter().map(|r| r.text.as_str()).collect::<Vec<_>>().join(" ");
            crate::drawable([all.as_str()])?;
            let base = st.family.base_font(st.bold, st.italic);
            let name = format!("PCScan{}", base.replace('-', ""));
            let mut f = Dict::new();
            f.set(b"Type".to_vec(), Object::name("Font"));
            f.set(b"Subtype".to_vec(), Object::name("Type1"));
            f.set(b"BaseFont".to_vec(), Object::name(base));
            f.set(b"Encoding".to_vec(), Object::name("WinAnsiEncoding"));
            fonts.set(name.clone().into_bytes(), Object::Dict(f));
            let encode: Encoder = Box::new(|s: &str| Some(pdfcraft_fonts::win_ansi(s)));
            // The text state is reset: an OCR layer drawn before (outside q … Q) leaves rendering
            // mode 3 (invisible) behind.
            content.extend_from_slice(format!("q\nBT\n0 Tr 0 Tc 0 Tw 0 Ts\n{fill}\n/{name} 1 Tf\n").as_bytes());
            for run in &runs {
                if run.text.is_empty() {
                    continue;
                }
                let bytes = encode(&run.text).ok_or_else(|| EditError::Invalid(format!("\"{}\" can't be drawn in {base}", run.text)))?;
                let s = st.pt * run.shrink;
                let m = [run.u[0] * s, run.u[1] * s, run.v[0] * s, run.v[1] * s, run.origin[0], run.origin[1]];
                if !m.iter().all(|v| v.is_finite()) {
                    return Err(EditError::Invalid("the new text's position is not a number".into()));
                }
                // Never a hair off 100: viewers draw any other scaling unhinted.
                let tz = if (run.scale - 1.0).abs() < 5e-4 { 100.0 } else { run.scale * 100.0 };
                content.extend_from_slice(format!("{} Tz\n", fmt(tz)).as_bytes());
                content.extend_from_slice(format!("{} Tm\n", m.map(fmt).join(" ")).as_bytes());
                content.extend(pdfcraft_fonts::literal(&bytes));
                content.extend_from_slice(b" Tj\n");
            }
            content.extend_from_slice(b"ET\nQ\n");
        }
    }
    res.set(b"Font".to_vec(), Object::Dict(fonts));
    doc.update_dict(p.obj, |d| {
        d.set(b"Contents".to_vec(), contents);
        d.set(b"Resources".to_vec(), Object::Dict(res));
    })?;
    if !content.is_empty() {
        let page_obj = crate::text::page_dict(doc, page)?;
        crate::place_tagged(doc, &page_obj, "ScanText", content, false)?;
    }
    Ok(LineEdit { substituted: Some(label) })
}

#[cfg(test)]
mod tests;
