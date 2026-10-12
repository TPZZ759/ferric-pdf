//! Edit a PDF ▸ Edit text: the text lines already on a page, and replacing a line's text in place.
//!
//! A *line* is a run of text-showing operators inside one `BT … ET` on the same baseline, read
//! from one content stream. Replacing it rewrites only that stream (as a new object, since content
//! streams may be shared): the first operator of the line shows the new text, the others are
//! dropped, and every positioning operator stays, so the lines after it keep their places
//! (`Td`, `T*` and friends move from the line matrix, which showing text doesn't change).
//!
//! The new text uses the line's own font when every character has a code and a glyph in it;
//! otherwise it is set in Helvetica (WinAnsi), and the result says the font was substituted.
//! Reflowing a paragraph to a new width is not done here (see `edit.text-reflow`).

use std::collections::HashMap;
use std::rc::Rc;

use pdfcraft_content::{Matrix, Op, Pieces, parse, serialize_ops};
use pdfcraft_cos::{Dict, Document, Object, PdfString, Stream};
use pdfcraft_fonts::pdf::Metrics;
use pdfcraft_fonts::{CraftFont, GlyphError, japanese_glyph_from};

use crate::EditError;
use crate::geometry::{self, Frame};

mod patch;

/// One line of existing text.
#[derive(Clone, Debug, PartialEq)]
pub struct TextLine {
    /// The line's text as shown.
    pub text: String,
    /// Its box in user space.
    pub rect: [f64; 4],
    /// The font's resource name and `/BaseFont` (or Type 3 descriptor's `/FontName`), and its size in text space.
    pub font: String,
    pub base_font: String,
    pub size: f64,
    pub bold: bool,
    pub italic: bool,
    /// The current fill colour as RGB.
    pub color: [f64; 3],
    /// Whether new text in this font can only be shown by substituting another font (no
    /// Unicode mapping for the line, so nothing could be reused).
    pub decodable: bool,
    /// Whether the line runs right to left (Arabic, Hebrew). `text` is in logical order either way.
    pub rtl: bool,
    /// Whether the line is set vertically (top to bottom, as East Asian text can be).
    pub vertical: bool,
    /// Rotated, mirrored and sheared text (see `geometry`): the baseline's direction in degrees
    /// counter-clockwise from the user-space x axis (0 for ordinary text, 90 reading upwards),
    /// the unit vectors along the baseline and text-space "up", and the line's extents along
    /// them in user space. `rect` is the bounding box of that frame-aligned box.
    pub angle: f64,
    pub advance_axis: [f64; 2],
    pub up_axis: [f64; 2],
    pub length: f64,
    pub height: f64,
    /// Whether the line is recognised text over a scanned page (invisible text over an image,
    /// as Scan & OCR writes it): editing it repaints the scan (see [`crate::scan`]).
    pub scanned: bool,
    /// Whether the line is drawn invisibly (rendering mode 3 or 7).
    pub(crate) invisible: bool,
    /// The words as drawn: one per text-showing operator.
    pub(crate) words: Vec<ShownWord>,
    /// The content stream piece the line starts in, and its operators (indices into the page's
    /// streams parsed joined).
    stream: usize,
    ops: Vec<usize>,
    /// Where the line starts: text matrix (text space), the state there, and its `BT`.
    origin: Origin,
}

/// One text-showing operator of a line: its text, its box as drawn (user space: bottom-left,
/// bottom-right and top-left corners, from the font's descent to its ascent) and its operator.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShownWord {
    pub text: String,
    pub quad: [[f64; 2]; 3],
    pub op: usize,
}

/// Text and graphics state captured for rewriting.
#[derive(Clone, Debug, PartialEq)]
struct TextState {
    font: Option<(String, f64)>,
    char_spacing: f64,
    word_spacing: f64,
    scale: f64,
    leading: f64,
    rise: f64,
    render: i64,
    fill: Vec<Op>,
    /// Stroke colour and line width: they draw outlined text (render modes 1, 2, 5 and 6).
    stroke: Vec<Op>,
    line_width: Option<Op>,
}

impl TextState {
    fn of(ts: &Ts) -> Self {
        TextState {
            font: ts.font.as_ref().map(|(n, _)| (String::from_utf8_lossy(n).into_owned(), ts.size)),
            char_spacing: ts.char_spacing,
            word_spacing: ts.word_spacing,
            scale: ts.scale,
            leading: ts.leading,
            rise: ts.rise,
            render: ts.render_mode,
            fill: ts.fill.clone(),
            stroke: ts.stroke.clone(),
            line_width: ts.line_width.clone(),
        }
    }

    /// Operators that set this state (inside a text object).
    fn ops(&self) -> Vec<Op> {
        let n = pdfcraft_content::num;
        let mut v = Vec::new();
        if let Some((f, size)) = &self.font {
            v.push(Op::new("Tf", vec![Object::name(f), n(*size)]));
        }
        v.push(Op::new("Tc", vec![n(self.char_spacing)]));
        v.push(Op::new("Tw", vec![n(self.word_spacing)]));
        v.push(Op::new("Tz", vec![n(self.scale * 100.0)]));
        v.push(Op::new("TL", vec![n(self.leading)]));
        v.push(Op::new("Ts", vec![n(self.rise)]));
        if (0..=7).contains(&self.render) {
            v.push(Op::new("Tr", vec![Object::Int(self.render)]));
        }
        v.extend(self.fill.iter().cloned());
        v.extend(self.stroke.iter().cloned());
        v.extend(self.line_width.iter().cloned());
        v
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Origin {
    tm: [f64; 6],
    /// The text line matrix there (where the next line's Td/T* starts from).
    tlm: [f64; 6],
    /// Text-space units → user space (the scale of the text rendering matrix's y axis).
    k: f64,
    /// The CTM there (current space → page space), for moving the paragraph in page space.
    ctm: [f64; 6],
    baseline: f64,
    x: f64,
    /// The line's own frame (direction, extents), see `geometry`.
    frame: Frame,
    state: TextState,
    bt_op: usize,
    bt_state: TextState,
}

/// A paragraph: consecutive lines in one stream with the same font and size, aligned on the left
/// and regularly spaced.
#[derive(Clone, Debug, PartialEq)]
pub struct TextBlock {
    /// The lines' text joined with spaces (lines that ended in a hyphen are joined directly).
    pub text: String,
    pub rect: [f64; 4],
    pub base_font: String,
    pub size: f64,
    pub bold: bool,
    pub italic: bool,
    /// The text fill colour as RGB, used by the visual editor and preserved when no colour
    /// override is requested.
    pub color: [f64; 3],
    /// Indexes into [`text_lines`].
    pub lines: Vec<usize>,
    /// Whether the paragraph runs right to left (its first line does).
    pub rtl: bool,
    /// Whether the paragraph is one vertical line.
    pub vertical: bool,
    /// The baseline direction of its first line in degrees (see [`TextLine::angle`]).
    pub angle: f64,
    /// Whether the paragraph is recognised text over a scanned page ([`TextLine::scanned`]).
    pub scanned: bool,
}

impl TextLine {
    /// The baseline's height in user space.
    pub fn origin_baseline(&self) -> f64 {
        self.origin.baseline
    }

    /// Set the public geometry fields from the line's frame (after runs were joined).
    fn sync_geometry(&mut self) {
        let f = self.origin.frame;
        (self.angle, self.advance_axis, self.up_axis, self.length, self.height) = (f.angle(), f.along, f.up, f.length(), f.height());
    }

    /// Whether the line is drawn upright on the page (no rotation, skew or mirroring).
    pub fn upright(&self) -> bool {
        crate::layout::upright(&Matrix(self.origin.tm).then(&Matrix(self.origin.ctm)).0)
    }
}

/// What replacing a line did.
#[derive(Clone, Debug, PartialEq)]
pub struct LineEdit {
    /// `Some(font)` when the line's font couldn't show the new text and Helvetica was used.
    pub substituted: Option<String>,
}

#[derive(Clone)]
struct Ts {
    ctm: Matrix,
    /// The operators that set the current fill colour (`g`, `rg`, `k`, or `cs` + `sc`/`scn`).
    fill: Vec<Op>,
    /// The operators that set the stroke colour (`G`, `RG`, `K`, or `CS` + `SC`/`SCN`), and `w`.
    stroke: Vec<Op>,
    line_width: Option<Op>,
    font: Option<(Vec<u8>, Rc<Metrics>)>,
    size: f64,
    char_spacing: f64,
    word_spacing: f64,
    scale: f64,
    leading: f64,
    rise: f64,
    render_mode: i64,
}

pub(crate) fn content_streams(doc: &Document, page: &Dict) -> Vec<(Object, Vec<u8>)> {
    let list: Vec<Object> = match page.get(b"Contents") {
        None => Vec::new(),
        Some(c) => match &*doc.resolve(c) {
            Object::Array(a) => a.clone(),
            _ => vec![c.clone()],
        },
    };
    list.into_iter()
        .map(|o| {
            let data = match &*doc.resolve(&o) {
                Object::Stream(s) => s.decoded().unwrap_or_default(),
                _ => Vec::new(),
            };
            (o, data)
        })
        .collect()
}

/// Rewrite a page's content (its streams joined, see [`Pieces`]): `edit(i)` gives the operators
/// to insert before operator `i` of `ops` (parsed from the joined pieces) and whether to keep it.
/// Everything else is copied byte for byte. A page's streams are one stream in pieces, split
/// between any two tokens (ISO 32000-2 §7.8.2), so an operator's operands can end one piece and
/// its keyword start the next; removing or replacing it rewrites every piece it spans. Returns
/// each piece's new bytes.
pub(crate) fn splice(pieces: &Pieces, ops: &[Op], mut edit: impl FnMut(usize) -> (Vec<Op>, bool)) -> Vec<Vec<u8>> {
    let data = pieces.data();
    let mut edits = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let (insert, keep) = edit(i);
        if insert.is_empty() && keep {
            continue;
        }
        let mut bytes = Vec::new();
        if !insert.is_empty() {
            if op.span.start.checked_sub(1).and_then(|p| data.get(p)).is_some_and(|b| !b.is_ascii_whitespace()) {
                bytes.push(b'\n');
            }
            bytes.extend_from_slice(&serialize_ops(&insert));
        }
        let end = if keep { op.span.start } else { op.span.end };
        edits.push((op.span.start..end, bytes));
    }
    pieces.splice(edits)
}

/// The page's `/Contents` after a [`splice`]: pieces whose bytes changed become new streams
/// (keeping their dictionaries), the others stay as they were.
pub(crate) fn rewritten_contents(doc: &mut Document, streams: &[(Object, Vec<u8>)], new: Vec<Vec<u8>>) -> Object {
    let mut contents: Vec<Object> = Vec::with_capacity(streams.len());
    for ((obj, old), data) in streams.iter().zip(new) {
        if *old == data {
            contents.push(obj.clone());
            continue;
        }
        let mut dict = match &*doc.resolve(obj) {
            Object::Stream(s) => s.dict.clone(),
            _ => Dict::new(),
        };
        dict.remove(b"Length");
        contents.push(Object::Ref(doc.add(Object::Stream(Stream::flate(dict, &data)))));
    }
    match <[Object; 1]>::try_from(contents) {
        Ok([one]) => one,
        Err(many) => Object::Array(many),
    }
}

pub(crate) fn page_dict(doc: &Document, page: usize) -> Result<pdfcraft_model::Page, EditError> {
    pdfcraft_model::pages(doc).into_iter().nth(page).ok_or(EditError::NoSuchPage(page))
}

fn fill_color(fill: &[Op]) -> [f64; 3] {
    let Some(op) = fill.iter().rev().find(|op| matches!(op.op.as_slice(), b"g" | b"rg" | b"k")) else {
        return [0.0, 0.0, 0.0];
    };
    match op.op.as_slice() {
        b"g" => {
            let v = op.operands.first().and_then(Object::as_f64).unwrap_or(0.0).clamp(0.0, 1.0);
            [v, v, v]
        }
        b"rg" => [
            op.operands.first().and_then(Object::as_f64).unwrap_or(0.0).clamp(0.0, 1.0),
            op.operands.get(1).and_then(Object::as_f64).unwrap_or(0.0).clamp(0.0, 1.0),
            op.operands.get(2).and_then(Object::as_f64).unwrap_or(0.0).clamp(0.0, 1.0),
        ],
        b"k" => {
            let c = op.operands.first().and_then(Object::as_f64).unwrap_or(0.0);
            let m = op.operands.get(1).and_then(Object::as_f64).unwrap_or(0.0);
            let y = op.operands.get(2).and_then(Object::as_f64).unwrap_or(0.0);
            let k = op.operands.get(3).and_then(Object::as_f64).unwrap_or(0.0);
            [(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)]
        }
        _ => [0.0, 0.0, 0.0],
    }
}

/// The text-showing operators of one stream with their text, font, box and baseline.
struct Shown {
    op: usize,
    /// The text matrix where it starts (text space), and the state there and at its `BT`.
    tm: Matrix,
    tlm: Matrix,
    state: Ts,
    bt_op: usize,
    bt_state: Ts,
    text: String,
    rect: [f64; 4],
    /// The run's frame (direction and extents), see `geometry`.
    frame: Frame,
    baseline: f64,
    start_x: f64,
    /// How far it moves the text position (text space, scaled horizontally).
    advance: f64,
    bt: usize,
    font: Vec<u8>,
    base_font: String,
    size: f64,
    bold: bool,
    italic: bool,
    decodable: bool,
    /// Bottom-left, bottom-right and top-left corners of its box (user space).
    quad: [[f64; 2]; 3],
    /// Drawn invisibly (rendering mode 3 or 7).
    invisible: bool,
}

/// The graphics state carried from one of a page's content streams to the next: the streams
/// are one stream in pieces (§7.8.2), so a `cm` (AutoCAD scales the whole page in the first
/// stream), an unbalanced `q`, the font and the colour still apply in the streams after it.
struct Carry {
    ts: Ts,
    stack: Vec<Ts>,
}

impl Carry {
    fn new() -> Self {
        let ts = Ts {
            ctm: Matrix::IDENTITY,
            fill: Vec::new(),
            stroke: Vec::new(),
            line_width: None,
            font: None,
            size: 0.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            scale: 1.0,
            leading: 0.0,
            rise: 0.0,
            render_mode: 0,
        };
        Carry { ts, stack: Vec::new() }
    }
}

/// A `Do` met while interpreting: its operator index, XObject name and the state there.
type Invocation = (usize, Vec<u8>, Ts);

fn interpret(
    doc: &Document,
    ops: &[Op],
    fonts_res: &Dict,
    cache: &mut HashMap<Vec<u8>, Rc<Metrics>>,
    carry: &mut Carry,
    mut invoked: Option<&mut Vec<Invocation>>,
) -> Vec<Shown> {
    let mut out = Vec::new();
    let mut ts = carry.ts.clone();
    let mut at_bt = (0usize, ts.clone());
    let mut stack: Vec<Ts> = std::mem::take(&mut carry.stack);
    let (mut tm, mut tlm) = (Matrix::IDENTITY, Matrix::IDENTITY);
    let mut bt = 0usize;
    for (i, op) in ops.iter().enumerate() {
        match op.op.as_slice() {
            b"q" => stack.push(ts.clone()),
            b"Q" => {
                if let Some(s) = stack.pop() {
                    ts = s;
                }
            }
            b"cm" => {
                if let Some(m) = op.nums::<6>() {
                    ts.ctm = Matrix(m).then(&ts.ctm);
                }
            }
            b"BT" => {
                tm = Matrix::IDENTITY;
                tlm = Matrix::IDENTITY;
                bt += 1;
                at_bt = (i, ts.clone());
            }
            b"g" | b"rg" | b"k" | b"cs" => ts.fill = vec![op.clone()],
            b"sc" | b"scn" => {
                ts.fill.retain(|o| o.is("cs"));
                ts.fill.push(op.clone());
            }
            b"G" | b"RG" | b"K" | b"CS" => ts.stroke = vec![op.clone()],
            b"SC" | b"SCN" => {
                ts.stroke.retain(|o| o.is("CS"));
                ts.stroke.push(op.clone());
            }
            b"w" => ts.line_width = Some(op.clone()),
            b"Tf" => {
                // The last two operands, as lenient readers take them (writers have been seen to
                // put a stray name before the font's).
                let n = op.operands.len();
                ts.size = op.num(n.saturating_sub(1)).unwrap_or(ts.size);
                if let Some(name) = op.name(n.saturating_sub(2)) {
                    let m = cache.entry(name.to_vec()).or_insert_with(|| {
                        Rc::new(
                            fonts_res
                                .get(name)
                                .and_then(|f| doc.resolve(f).as_dict().cloned())
                                .map(|d| Metrics::from_dict(doc, &d))
                                .unwrap_or_else(Metrics::fallback),
                        )
                    });
                    ts.font = Some((name.to_vec(), m.clone()));
                }
            }
            b"Tc" => ts.char_spacing = op.num(0).unwrap_or(0.0),
            b"Tw" => ts.word_spacing = op.num(0).unwrap_or(0.0),
            b"Tz" => ts.scale = op.num(0).unwrap_or(100.0) / 100.0,
            b"TL" => ts.leading = op.num(0).unwrap_or(0.0),
            b"Ts" => ts.rise = op.num(0).unwrap_or(0.0),
            b"Tr" => ts.render_mode = op.operands.first().and_then(Object::as_int).unwrap_or(-1),
            b"Do" => {
                if let (Some(list), Some(name)) = (invoked.as_deref_mut(), op.name(0)) {
                    list.push((i, name.to_vec(), ts.clone()));
                }
            }
            b"Td" | b"TD" => {
                if let Some([x, y]) = op.nums::<2>() {
                    if op.is("TD") {
                        ts.leading = -y;
                    }
                    tlm = Matrix([1.0, 0.0, 0.0, 1.0, x, y]).then(&tlm);
                    tm = tlm;
                }
            }
            b"Tm" => {
                if let Some(m) = op.nums::<6>() {
                    tlm = Matrix(m);
                    tm = tlm;
                }
            }
            b"T*" => {
                tlm = Matrix([1.0, 0.0, 0.0, 1.0, 0.0, -ts.leading]).then(&tlm);
                tm = tlm;
            }
            b"Tj" | b"TJ" | b"'" | b"\"" => {
                if matches!(op.op.as_slice(), b"'" | b"\"") {
                    if op.is("\"") {
                        ts.word_spacing = op.num(0).unwrap_or(ts.word_spacing);
                        ts.char_spacing = op.num(1).unwrap_or(ts.char_spacing);
                    }
                    tlm = Matrix([1.0, 0.0, 0.0, 1.0, 0.0, -ts.leading]).then(&tlm);
                    tm = tlm;
                }
                let Some((name, m)) = ts.font.clone() else { continue };
                // Pieces: strings, and TJ number adjustments.
                let pieces: Vec<Object> = match op.op.as_slice() {
                    b"TJ" => op.operands.first().and_then(Object::as_array).cloned().unwrap_or_default(),
                    _ => op.operands.last().cloned().into_iter().collect(),
                };
                let trm0 = tm.then(&ts.ctm);
                let start = trm0.apply(0.0, ts.rise);
                let mut text = String::new();
                let mut decodable = true;
                let mut x_text = 0.0;
                for p in &pieces {
                    match p {
                        Object::String(s) => {
                            for (code, len) in m.codes(&s.bytes) {
                                match m.text_of(code) {
                                    Some(t) => text.push_str(&t),
                                    None => decodable = false,
                                }
                                let w = m.width(code) * ts.size + ts.char_spacing + if m.is_space(code, len) { ts.word_spacing } else { 0.0 };
                                x_text += w * ts.scale;
                            }
                        }
                        other => {
                            if let Some(n) = other.as_f64() {
                                let dx = -n / 1000.0 * ts.size * ts.scale;
                                // A large gap inside TJ reads as a space.
                                if dx > ts.size * 0.2 && !text.ends_with(' ') {
                                    text.push(' ');
                                }
                                x_text += dx;
                            }
                        }
                    }
                }
                tm = Matrix([1.0, 0.0, 0.0, 1.0, x_text, 0.0]).then(&tm);
                // The box: from descent to ascent along the run.
                let corners = [
                    trm0.apply(0.0, ts.rise + m.descent * ts.size),
                    trm0.apply(x_text, ts.rise + m.descent * ts.size),
                    trm0.apply(0.0, ts.rise + m.ascent * ts.size),
                    trm0.apply(x_text, ts.rise + m.ascent * ts.size),
                ];
                let rect = corners
                    .iter()
                    .fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, p| [b[0].min(p.0), b[1].min(p.1), b[2].max(p.0), b[3].max(p.1)]);
                let size_user = (trm0.0[2].powi(2) + trm0.0[3].powi(2)).sqrt() * ts.size;
                // A numeric-only TJ adjusts the current text matrix but paints no glyphs.
                // It must not create a phantom editable line or enlarge its neighbours' boxes.
                if !pieces.iter().any(|p| matches!(p, Object::String(s) if !s.bytes.is_empty())) {
                    continue;
                }
                out.push(Shown {
                    op: i,
                    tm: Matrix([tm.0[0], tm.0[1], tm.0[2], tm.0[3], tm.0[4] - x_text * tm.0[0], tm.0[5] - x_text * tm.0[1]]),
                    state: ts.clone(),
                    tlm,
                    bt_op: at_bt.0,
                    bt_state: at_bt.1.clone(),
                    text,
                    rect,
                    frame: Frame::new(&trm0, ts.rise, x_text, m.descent * ts.size, m.ascent * ts.size),
                    baseline: start.1,
                    start_x: start.0,
                    advance: x_text,
                    bt,
                    font: name,
                    base_font: m.base_font.clone(),
                    size: if size_user > 0.0 { size_user } else { ts.size },
                    bold: m.bold,
                    italic: m.italic,
                    decodable,
                    quad: [[corners[0].0, corners[0].1], [corners[1].0, corners[1].1], [corners[2].0, corners[2].1]],
                    invisible: matches!(ts.render_mode, 3 | 7),
                });
            }
            _ => {}
        }
    }
    carry.ts = ts;
    carry.stack = stack;
    out
}

/// The lines of text on a page (0-based), in content order.
pub fn text_lines(doc: &Document, page: usize) -> Result<Vec<TextLine>, EditError> {
    let p = page_dict(doc, page)?;
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let fonts_res = res.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    let mut cache = HashMap::new();
    let mut lines: Vec<TextLine> = Vec::new();
    let mut carry = Carry::new();
    // The streams are one stream in pieces (§7.8.2), split between any two tokens: parse them
    // joined, so an operator whose operands end one piece still has them.
    let pieces = Pieces::join(&content_streams(doc, &p.dict).into_iter().map(|(_, d)| d).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let shown = interpret(doc, &ops, &fonts_res, &mut cache, &mut carry, None);
    let mut last: Option<(usize, usize, Frame, f64)> = None; // (piece, bt, previous run's frame, size)
    for s in shown {
        // A line belongs to the piece its first operator starts in (lines in different pieces
        // aren't joined or grouped, as before; editing rewrites every piece an edit touches).
        let si = ops.get(s.op).map_or(0, |op| pieces.pieces_of(op).0);
        // Runs continue a line when they sit on its baseline, measured in the line's own frame
        // (rotated, mirrored and sheared text have no page-space baseline).
        let run_gap = last.and_then(|(piece, bt, prev, size)| {
            let gap = geometry::continues(&prev, &s.frame, size)?;
            (piece == si && bt == s.bt).then_some(gap)
        });
        // Recognised words each have their own size (their box's height): a line of them joins
        // when the sizes are close.
        let tolerance = |l: &TextLine| if l.invisible && s.invisible { l.size * 0.15 } else { 0.01 };
        let joins = run_gap.is_some()
            && lines.last().is_some_and(|l| l.font.as_bytes() == s.font.as_slice() && l.invisible == s.invisible)
            && lines.last().is_some_and(|l| {
                (s.size - l.size).abs() < tolerance(l) && s.bold == l.bold && s.italic == l.italic && fill_color(&s.state.fill) == l.color
            });
        if joins && let Some(l) = lines.last_mut() {
            let gap = run_gap.unwrap_or(0.0);
            l.origin.frame.absorb(&s.frame);
            // Recognised text draws one word per operator: any gap between two is a space.
            let space = if l.invisible && s.invisible { l.size * 0.05 } else { l.size * 0.2 };
            if gap > space && !l.text.ends_with(' ') && !s.text.starts_with(' ') {
                l.text.push(' ');
            }
            l.text.push_str(&s.text);
            l.rect = [l.rect[0].min(s.rect[0]), l.rect[1].min(s.rect[1]), l.rect[2].max(s.rect[2]), l.rect[3].max(s.rect[3])];
            l.ops.push(s.op);
            l.words.push(ShownWord { text: s.text.clone(), quad: s.quad, op: s.op });
            l.decodable &= s.decodable;
            l.color = fill_color(&s.state.fill);
        } else {
            lines.push(TextLine {
                text: s.text.clone(),
                rect: s.rect,
                font: String::from_utf8_lossy(&s.font).into_owned(),
                base_font: s.base_font.clone(),
                size: s.size,
                bold: s.bold,
                italic: s.italic,
                color: fill_color(&s.state.fill),
                decodable: s.decodable,
                rtl: false,
                vertical: false,
                angle: s.frame.angle(),
                advance_axis: s.frame.along,
                up_axis: s.frame.up,
                length: s.frame.length(),
                height: s.frame.height(),
                scanned: false,
                invisible: s.invisible,
                words: vec![ShownWord { text: s.text.clone(), quad: s.quad, op: s.op }],
                stream: si,
                ops: vec![s.op],
                origin: Origin {
                    tm: s.tm.0,
                    tlm: s.tlm.0,
                    k: (s.tm.then(&s.state.ctm).0[2].powi(2) + s.tm.then(&s.state.ctm).0[3].powi(2)).sqrt(),
                    ctm: s.state.ctm.0,
                    baseline: s.baseline,
                    x: s.start_x,
                    frame: s.frame,
                    state: TextState::of(&s.state),
                    bt_op: s.bt_op,
                    bt_state: TextState::of(&s.bt_state),
                },
            });
        }
        last = Some((si, s.bt, s.frame, s.size.max(1.0)));
    }
    // Lines of only spaces aren't editable text.
    lines.retain(|l| !l.text.trim().is_empty());
    let mut lines = finish_lines(lines);
    crate::scan::mark_scanned(doc, page, &mut lines);
    Ok(lines)
}

/// Lines as typed: right-to-left runs of one line joined (writers draw each direction run on
/// its own, often in its own text object), right-to-left text put in logical order, and
/// characters fonts stand in for (presentation forms, radicals) read as what they stand for.
fn finish_lines(lines: Vec<TextLine>) -> Vec<TextLine> {
    let mut lines = join_vertical_runs(join_rtl_runs(lines));
    for l in &mut lines {
        l.sync_geometry();
        if l.text.chars().any(crate::bidi::is_rtl) {
            l.rtl = crate::bidi::visual_rtl(&l.text);
            l.text = crate::bidi::visual_to_logical(&crate::bidi::arabic_shared_forms(&l.text));
        }
        l.text = crate::bidi::normalize(&l.text);
    }
    lines
}

/// East Asian characters a vertical line is made of: ideographs, kana, hangul and their
/// punctuation.
fn vertical_char(c: char) -> bool {
    standalone(c) || matches!(c as u32, 0x3000..=0x303F)
}

/// Join vertical text: writers draw it a character (or two) at a time down a column, which reads
/// as one short line per character. Three or more such pieces stacked in one column, each a size
/// apart at most and drawn top first, become one vertical line read top to bottom.
fn join_vertical_runs(lines: Vec<TextLine>) -> Vec<TextLine> {
    let piece = |l: &TextLine| {
        let t = l.text.trim();
        let n = t.chars().count();
        let size = l.size.max(1.0);
        (1..=2).contains(&n) && t.chars().all(vertical_char) && l.rect[2] - l.rect[0] < size * 1.6 * n as f64
    };
    if lines.iter().filter(|l| piece(l)).count() < 3 {
        return lines;
    }
    let centre = |l: &TextLine| (l.rect[0] + l.rect[2]) / 2.0;
    // Columns of pieces, each top to bottom.
    let mut cand: Vec<usize> = (0..lines.len()).filter(|&i| piece(&lines[i])).collect();
    cand.sort_by(|&a, &b| centre(&lines[a]).total_cmp(&centre(&lines[b])));
    let mut columns: Vec<Vec<usize>> = Vec::new();
    for i in cand {
        match columns.last_mut() {
            Some(col) if col.first().is_some_and(|&f| (centre(&lines[f]) - centre(&lines[i])).abs() < lines[f].size.max(1.0) * 0.5) => col.push(i),
            _ => columns.push(vec![i]),
        }
    }
    let mut chains: Vec<Vec<usize>> = Vec::new();
    for mut col in columns {
        col.sort_by(|&a, &b| lines[b].rect[3].total_cmp(&lines[a].rect[3]));
        let mut chain: Vec<usize> = Vec::new();
        for i in col {
            let l = &lines[i];
            let follows = chain.last().is_some_and(|&p| {
                let prev = &lines[p];
                let gap = prev.rect[1] - l.rect[3];
                let size = prev.size.max(1.0);
                (prev.size - l.size).abs() < size * 0.1 && prev.stream == l.stream && gap > -size * 0.4 && gap < size * 1.2
            });
            if !follows && !chain.is_empty() {
                chains.push(std::mem::take(&mut chain));
            }
            chain.push(i);
        }
        if !chain.is_empty() {
            chains.push(chain);
        }
    }
    // Drawn top first, so the line starts (and is rewritten) where its first piece is.
    chains.retain(|c| c.len() >= 3 && c.windows(2).all(|w| lines[w[0]].ops.first() < lines[w[1]].ops.first()));
    if chains.is_empty() {
        return lines;
    }
    let mut merged: HashMap<usize, TextLine> = HashMap::new();
    let mut skip = std::collections::HashSet::new();
    for chain in chains {
        let Some(&top) = chain.first() else { continue };
        let mut line = lines[top].clone();
        line.vertical = true;
        line.text = chain.iter().map(|&i| lines[i].text.trim()).collect();
        for &i in chain.iter().skip(1) {
            let l = &lines[i];
            line.rect = [line.rect[0].min(l.rect[0]), line.rect[1].min(l.rect[1]), line.rect[2].max(l.rect[2]), line.rect[3].max(l.rect[3])];
            line.origin.frame.absorb(&l.origin.frame);
            line.ops.extend(l.ops.iter().copied());
            line.words.extend(l.words.iter().cloned());
            line.decodable &= l.decodable;
            skip.insert(i);
        }
        line.ops.sort_unstable();
        line.ops.dedup();
        merged.insert(top, line);
    }
    lines.into_iter().enumerate().filter(|(i, _)| !skip.contains(i)).map(|(i, l)| merged.remove(&i).unwrap_or(l)).collect()
}

/// Whether a line was drawn by an edit in a fallback font (named `PCEd…`).
fn edit_fallback(l: &TextLine) -> bool {
    l.font.starts_with("PCEd")
}

/// Join the runs of a line drawn in pieces: runs on the same baseline, side by side, in the same
/// stream, size and colour, when the line has right-to-left text (writers draw each direction
/// run on its own), when an edit drew part of it in a fallback font, or when it is East Asian
/// text set tight. Other lines stay as they are.
fn join_rtl_runs(lines: Vec<TextLine>) -> Vec<TextLine> {
    if !lines.iter().any(|l| l.text.chars().any(crate::bidi::is_rtl) || edit_fallback(l)) {
        return lines;
    }
    // Runs of one line may differ in font (an edit draws what the font lacks in another one).
    let same_style = |a: &TextLine, b: &TextLine| a.stream == b.stream && (a.size - b.size).abs() < a.size.max(1.0) * 0.05 && a.color == b.color;
    // Rows: lines whose baselines are within a third of their size, each row left to right.
    let mut order: Vec<usize> = (0..lines.len()).collect();
    order.sort_by(|&a, &b| lines[b].origin.baseline.total_cmp(&lines[a].origin.baseline));
    let mut rows: Vec<Vec<usize>> = Vec::new();
    for i in order {
        let l = &lines[i];
        match rows.last_mut() {
            Some(row) if row.last().is_some_and(|&p| (lines[p].origin.baseline - l.origin.baseline).abs() < l.size.max(1.0) * 0.3) => row.push(i),
            _ => rows.push(vec![i]),
        }
    }
    // Clusters of neighbours in a row; a cluster with right-to-left text becomes one line.
    let mut joined: Vec<Vec<usize>> = Vec::new();
    for mut row in rows {
        row.sort_by(|&a, &b| lines[a].rect[0].total_cmp(&lines[b].rect[0]));
        let mut cluster: Vec<usize> = Vec::new();
        for i in row {
            let l = &lines[i];
            let next_to = cluster.last().is_some_and(|&p| {
                let prev = &lines[p];
                same_style(prev, l) && l.rect[0] <= prev.rect[2] + l.size.max(1.0) && l.rect[0] >= prev.rect[0]
            });
            if !next_to && !cluster.is_empty() {
                joined.push(std::mem::take(&mut cluster));
            }
            cluster.push(i);
        }
        if !cluster.is_empty() {
            joined.push(cluster);
        }
    }
    let tight = |c: &Vec<usize>| {
        c.windows(2).all(|w| lines[w[1]].rect[0] - lines[w[0]].rect[2] < lines[w[1]].size.max(1.0) * 0.3)
            && c.iter().all(|&i| lines[i].text.chars().any(standalone))
    };
    joined.retain(|c| c.len() > 1 && (c.iter().any(|&i| lines[i].text.chars().any(crate::bidi::is_rtl) || edit_fallback(&lines[i])) || tight(c)));
    if joined.is_empty() {
        return lines;
    }
    // Each joined line takes the place (and the starting state) of its run drawn first.
    let mut merged: HashMap<usize, TextLine> = HashMap::new();
    let mut skip = std::collections::HashSet::new();
    for cluster in joined {
        let Some(&first) = cluster.iter().min_by_key(|&&i| lines[i].ops.first().copied().unwrap_or(usize::MAX)) else { continue };
        let mut line = lines[first].clone();
        let mut text = String::new();
        let mut right: Option<f64> = None;
        for &i in &cluster {
            let l = &lines[i];
            if let Some(r) = right
                && l.rect[0] - r > l.size * 0.2
                && !text.ends_with(' ')
                && !l.text.starts_with(' ')
            {
                text.push(' ');
            }
            text.push_str(&l.text);
            right = Some(l.rect[2]);
            if i != first {
                line.rect = [line.rect[0].min(l.rect[0]), line.rect[1].min(l.rect[1]), line.rect[2].max(l.rect[2]), line.rect[3].max(l.rect[3])];
                line.origin.frame.absorb(&l.origin.frame);
                line.ops.extend(l.ops.iter().copied());
                line.words.extend(l.words.iter().cloned());
                line.decodable &= l.decodable;
                skip.insert(i);
            }
        }
        line.ops.sort_unstable();
        line.ops.dedup();
        line.text = text;
        merged.insert(first, line);
    }
    lines.into_iter().enumerate().filter(|(i, _)| !skip.contains(i)).map(|(i, l)| merged.remove(&i).unwrap_or(l)).collect()
}

/// The line `s` continues, or a new one: `last` is the previous run of the same stream
/// (`bt`, baseline, end x, size).
fn add_shown(lines: &mut Vec<TextLine>, last: &mut Option<(usize, Frame, f64)>, s: Shown, stream: usize) {
    // `last`: (bt, the previous run's frame, size); runs join in the line's own frame.
    let run_gap = last.and_then(|(bt, prev, size)| geometry::continues(&prev, &s.frame, size).filter(|_| bt == s.bt));
    let joins = run_gap.is_some()
        && lines.last().is_some_and(|l| l.font.as_bytes() == s.font.as_slice())
        && lines
            .last()
            .is_some_and(|l| (s.size - l.size).abs() < 0.01 && s.bold == l.bold && s.italic == l.italic && fill_color(&s.state.fill) == l.color);
    if joins && let Some(l) = lines.last_mut() {
        let gap = run_gap.unwrap_or(0.0);
        l.origin.frame.absorb(&s.frame);
        if gap > l.size * 0.2 && !l.text.ends_with(' ') && !s.text.starts_with(' ') {
            l.text.push(' ');
        }
        l.text.push_str(&s.text);
        l.rect = [l.rect[0].min(s.rect[0]), l.rect[1].min(s.rect[1]), l.rect[2].max(s.rect[2]), l.rect[3].max(s.rect[3])];
        l.ops.push(s.op);
        l.words.push(ShownWord { text: s.text.clone(), quad: s.quad, op: s.op });
        l.decodable &= s.decodable;
        l.color = fill_color(&s.state.fill);
    } else {
        lines.push(TextLine {
            text: s.text.clone(),
            rect: s.rect,
            font: String::from_utf8_lossy(&s.font).into_owned(),
            base_font: s.base_font.clone(),
            size: s.size,
            bold: s.bold,
            italic: s.italic,
            color: fill_color(&s.state.fill),
            decodable: s.decodable,
            rtl: false,
            vertical: false,
            angle: s.frame.angle(),
            advance_axis: s.frame.along,
            up_axis: s.frame.up,
            length: s.frame.length(),
            height: s.frame.height(),
            scanned: false,
            invisible: s.invisible,
            words: vec![ShownWord { text: s.text.clone(), quad: s.quad, op: s.op }],
            stream,
            ops: vec![s.op],
            origin: Origin {
                tm: s.tm.0,
                tlm: s.tlm.0,
                k: (s.tm.then(&s.state.ctm).0[2].powi(2) + s.tm.then(&s.state.ctm).0[3].powi(2)).sqrt(),
                ctm: s.state.ctm.0,
                baseline: s.baseline,
                x: s.start_x,
                frame: s.frame,
                state: TextState::of(&s.state),
                bt_op: s.bt_op,
                bt_state: TextState::of(&s.bt_state),
            },
        });
    }
    *last = Some((s.bt, s.frame, s.size.max(1.0)));
}

/// How deep form XObjects nest before reading stops (they may also refer to themselves).
pub(crate) const MAX_FORM_DEPTH: usize = 12;

/// The most form XObjects one page's walk enters, at any depth. The depth cap alone still lets
/// a form that draws another form many times fan out exponentially (100 `Do`s on each of 12
/// levels), which would hang export on a hostile PDF.
pub(crate) const MAX_FORM_VISITS: usize = 4096;

/// A form XObject a page draws: its object, content, resources and its matrix composed with the
/// CTM at the `Do`.
pub(crate) struct FormCall {
    pub(crate) obj: Option<pdfcraft_cos::ObjRef>,
    pub(crate) data: Vec<u8>,
    pub(crate) resources: Dict,
    pub(crate) ctm: Matrix,
}

/// The form XObject `name` in `resources`, drawn with `ctm`. `None` for images, missing names
/// and forms already being read (`path`), nested too deep, or past the page's `visits` budget
/// ([`MAX_FORM_VISITS`]); each form entered counts one visit.
pub(crate) fn form_call(
    doc: &Document,
    resources: &Dict,
    name: &[u8],
    ctm: Matrix,
    path: &[pdfcraft_cos::ObjRef],
    visits: &mut usize,
) -> Option<FormCall> {
    if path.len() >= MAX_FORM_DEPTH || *visits >= MAX_FORM_VISITS {
        return None;
    }
    let xobjects = resources.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned())?;
    let o = xobjects.get(name)?;
    let obj = o.as_ref();
    if obj.is_some_and(|r| path.contains(&r)) {
        return None;
    }
    let Object::Stream(s) = &*doc.resolve(o) else { return None };
    if s.dict.name(b"Subtype") != Some(b"Form") {
        return None;
    }
    let m = s.dict.get(b"Matrix").map(|m| doc.resolve(m)).and_then(|m| {
        let a = m.as_array()?;
        let v: Vec<f64> = a.iter().filter_map(|x| doc.resolve(x).as_f64()).collect();
        <[f64; 6]>::try_from(v).ok().filter(|v| v.iter().all(|x| x.is_finite()))
    });
    // A form without its own resources uses the ones it was drawn with (PDF 1.1 files).
    let own = s.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned());
    *visits = visits.saturating_add(1);
    Some(FormCall {
        obj,
        data: s.decoded().unwrap_or_default(),
        resources: own.unwrap_or_else(|| resources.clone()),
        ctm: m.map_or(ctm, |m| Matrix(m).then(&ctm)),
    })
}

/// The lines a page shows as it reads, including text drawn by form XObjects (which
/// [`text_lines`] leaves out because it can only rewrite the page's own streams). Lines from a
/// form carry a stream number past the page's streams, one per form drawn.
fn reading_lines(doc: &Document, page: usize) -> Result<Vec<TextLine>, EditError> {
    struct Walk<'a> {
        doc: &'a Document,
        lines: Vec<TextLine>,
        next_stream: usize,
        path: Vec<pdfcraft_cos::ObjRef>,
        visits: usize,
    }
    fn walk(w: &mut Walk, ops: &[Op], resources: &Dict, carry: &mut Carry, stream: usize) {
        let fonts_res = resources.get(b"Font").map(|f| w.doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap_or_default();
        let mut cache = HashMap::new();
        let mut invoked = Vec::new();
        let shown = interpret(w.doc, ops, &fonts_res, &mut cache, carry, Some(&mut invoked));
        let mut last = None;
        let mut forms = invoked.into_iter().peekable();
        for s in shown {
            while let Some((_, name, ts)) = forms.next_if(|f| f.0 < s.op) {
                enter(w, resources, &name, ts);
                // Text after a form starts a new line.
                last = None;
            }
            add_shown(&mut w.lines, &mut last, s, stream);
        }
        for (_, name, ts) in forms {
            enter(w, resources, &name, ts);
        }
    }
    fn enter(w: &mut Walk, resources: &Dict, name: &[u8], ts: Ts) {
        let Some(form) = form_call(w.doc, resources, name, ts.ctm, &w.path, &mut w.visits) else { return };
        let ops = parse(&form.data).ops;
        // The form starts with the graphics state at its `Do`, its own matrix applied.
        let mut carry = Carry { ts: Ts { ctm: form.ctm, ..ts }, stack: Vec::new() };
        let stream = w.next_stream;
        w.next_stream = w.next_stream.saturating_add(1);
        if let Some(r) = form.obj {
            w.path.push(r);
        }
        walk(w, &ops, &form.resources, &mut carry, stream);
        if form.obj.is_some() {
            w.path.pop();
        }
    }
    let p = page_dict(doc, page)?;
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let streams = content_streams(doc, &p.dict);
    let mut w = Walk { doc, lines: Vec::new(), next_stream: streams.len(), path: Vec::new(), visits: 0 };
    let mut carry = Carry::new();
    for (si, (_, data)) in streams.into_iter().enumerate() {
        walk(&mut w, &parse(&data).ops, &res, &mut carry, si);
    }
    let mut lines = w.lines;
    lines.retain(|l| !l.text.trim().is_empty());
    Ok(finish_lines(lines))
}

/// The width in text space of a piece of text at a font size.
type Measure = Box<dyn Fn(&str, f64) -> f64>;

/// Text → the bytes that show it in the chosen font.
type Encoder = Box<dyn Fn(&str) -> Option<Vec<u8>>>;

/// The bytes that show `text` in `m`: as [`Metrics::encode`], else character by character with
/// what a PDF's ToUnicode may name instead of a character: an isolated Arabic form's letter (fonts
/// map the letter's nominal glyph to the letter itself), a form drawn by the same glyph, or a
/// radical standing for an ideograph.
fn own_encode(m: &Metrics, text: &str) -> Option<Vec<u8>> {
    if let Some(bytes) = m.encode(text) {
        return Some(bytes);
    }
    let mut out = Vec::new();
    for c in text.chars() {
        let mut buf = [0u8; 4];
        let bytes = m.encode(c.encode_utf8(&mut buf)).or_else(|| {
            let mut others = crate::bidi::isolated_letter(c).into_iter().chain(crate::bidi::same_glyph(c)).chain(crate::bidi::stand_ins_for(c));
            others.find_map(|other| m.encode(other.encode_utf8(&mut [0u8; 4])))
        })?;
        out.extend(bytes);
    }
    Some(out)
}

/// Width in text space of `bytes` in `m` at `size`, with the state's character and word spacing.
fn own_width(m: &Metrics, bytes: &[u8], size: f64, state: &TextState) -> f64 {
    m.codes(bytes).iter().map(|(c, l)| m.width(*c) * size + state.char_spacing + if m.is_space(*c, *l) { state.word_spacing } else { 0.0 }).sum()
}

/// A standard font's width for `s` (approximate for Times and the bold faces).
pub(crate) fn standard_width(family: crate::added::Family, bold: bool, s: &str, size: f64) -> f64 {
    match family {
        crate::added::Family::Courier => s.chars().count() as f64 * 0.6 * size,
        crate::added::Family::Times => pdfcraft_fonts::helvetica_width(s, size) * 0.92,
        crate::added::Family::Helvetica => pdfcraft_fonts::helvetica_width(s, size) * if bold { 1.05 } else { 1.0 },
    }
}

/// Ideographs, kana and hangul: each is a word of its own for font fallback, since East Asian
/// text has no spaces and its characters sit together fine in two typefaces.
fn standalone(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3134F)
}

/// Text split for showing: runs in the line's own font (`true`) or in the fallback (`false`).
/// Whole words stay together: a word goes to the fallback when its own font lacks any of its
/// characters (an embedded subset usually holds only the glyphs the document used), so a word
/// never mixes two typefaces. Spaces take the line's font when it has one.
fn font_runs(text: &str, own: Option<&Metrics>) -> Vec<(bool, String)> {
    let mut runs: Vec<(bool, String)> = Vec::new();
    let mut push = |own_font: bool, piece: &str| match runs.last_mut() {
        Some((f, t)) if *f == own_font => t.push_str(piece),
        _ => runs.push((own_font, piece.to_string())),
    };
    let fits = |piece: &str| own.is_some_and(|m| own_encode(m, piece).is_some());
    let mut word = String::new();
    let mut spaces = String::new();
    for c in text.chars() {
        if standalone(c) {
            if !spaces.is_empty() {
                push(fits(&spaces), &spaces);
                spaces.clear();
            }
            if !word.is_empty() {
                push(fits(&word), &word);
                word.clear();
            }
            let mut buf = [0u8; 4];
            let one: &str = c.encode_utf8(&mut buf);
            push(fits(one), one);
        } else if c.is_whitespace() {
            if !word.is_empty() {
                push(fits(&word), &word);
                word.clear();
            }
            spaces.push(c);
        } else {
            if !spaces.is_empty() {
                push(fits(&spaces), &spaces);
                spaces.clear();
            }
            word.push(c);
        }
    }
    if !word.is_empty() {
        push(fits(&word), &word);
    }
    if !spaces.is_empty() {
        push(fits(&spaces), &spaces);
    }
    runs
}

/// The cap height (glyph units, 1000 to the em) a font's descriptor records, or a CID font's
/// first descendant's. Type 3 fonts have their own glyph space, so they have none here.
fn cap_height(doc: &Document, font: &Dict) -> Option<f64> {
    if font.name(b"Subtype") == Some(b"Type3") {
        return None;
    }
    let descriptor = |d: &Dict| d.get(b"FontDescriptor").map(|o| doc.resolve(o)).and_then(|o| o.as_dict().cloned());
    let desc = descriptor(font).or_else(|| {
        let kids = font.get(b"DescendantFonts").map(|o| doc.resolve(o))?;
        let first = kids.as_array()?.first().cloned()?;
        descriptor(doc.resolve(&first).as_dict()?)
    })?;
    let v = desc.get(b"CapHeight").map(|o| doc.resolve(o)).and_then(|o| o.as_f64())?;
    (200.0..=1000.0).contains(&v).then_some(v)
}

/// The standard fonts' cap heights (their AFM metrics).
fn standard_cap_height(family: crate::added::Family) -> f64 {
    match family {
        crate::added::Family::Helvetica => 718.0,
        crate::added::Family::Times => 662.0,
        crate::added::Family::Courier => 562.0,
    }
}

/// The size a fallback font is set at so its capitals stand as tall as those of the font it
/// stands in for (Helvetica at Calibri's size looks a size larger). Within a quarter either way.
fn matched_size(size: f64, own_cap: Option<f64>, fallback_cap: f64) -> f64 {
    own_cap.map_or(size, |c| size * (c / fallback_cap).clamp(0.75, 1.25))
}

/// The text of the runs that need the fallback font.
fn fallback_text(runs: &[(bool, String)]) -> String {
    runs.iter().filter(|(own, _)| !own).map(|(_, t)| t.as_str()).collect()
}

fn is_win_ansi_char(c: char) -> bool {
    c == '\t' || pdfcraft_fonts::win_ansi_byte(c).is_some()
}

fn needs_type3(text: &str) -> bool {
    text.chars().any(|c| !is_win_ansi_char(c))
}

fn source_family(base_font: &str) -> crate::added::Family {
    let name = base_font.to_ascii_lowercase();
    if ["courier", "mono", "consolas", "menlo", "monaco", "lucida console"].iter().any(|s| name.contains(s)) {
        crate::added::Family::Courier
    } else if !name.contains("sans")
        && ["times", "serif", "roman", "mincho", "cambria", "georgia", "palatino", "garamond"].iter().any(|s| name.contains(s))
    {
        crate::added::Family::Times
    } else {
        crate::added::Family::Helvetica
    }
}

const SUBSTITUTE_NAME: &str = "PCEdHelv";
const SUBSTITUTE: &[u8] = SUBSTITUTE_NAME.as_bytes();
const MAX_TYPE3_GLYPHS: usize = 240;

#[derive(Clone)]
pub(crate) struct Type3Fallback {
    pub name: String,
    /// What the edit reports as substituted ("Shippori Mincho Type3", "Calibri (installed)").
    pub label: String,
    pub codes: Vec<(char, u8, f64)>,
}

fn pdf_num(v: f64) -> String {
    if v.fract() == 0.0 { format!("{v:.0}") } else { format!("{v:.4}").trim_end_matches('0').trim_end_matches('.').to_string() }
}

fn type3_path(face: &CraftFont, ch: char) -> Result<(Vec<u8>, f64), EditError> {
    let glyph = japanese_glyph_from(face, ch).map_err(|e| match e {
        GlyphError::NoFont => no_japanese_font(),
        GlyphError::Missing => EditError::Invalid(format!("no fallback font has a glyph for U+{:04X}", ch as u32)),
        GlyphError::TooComplex => EditError::Invalid(format!("Japanese fallback glyph U+{:04X} is too complex", ch as u32)),
    })?;
    let (dx, width) = proportional(ch, &glyph);
    let scale = 1000.0;
    // d1 is `wx wy llx lly urx ury` (ISO 32000-2 §9.6.4) with a box enclosing the glyph;
    // Acrobat draws a bullet in place of a glyph whose d1 is malformed.
    let b = if glyph.contours.is_empty() { [0.0; 4] } else { glyph.bbox };
    let mut out = format!(
        "{} 0 {} {} {} {} d1\n",
        pdf_num(width * scale),
        pdf_num(((b[0] + dx) * scale).floor()),
        pdf_num((b[1] * scale).floor()),
        pdf_num(((b[2] + dx) * scale).ceil()),
        pdf_num((b[3] * scale).ceil())
    )
    .into_bytes();
    for contour in glyph.contours {
        let Some(first) = contour.first() else { continue };
        out.extend_from_slice(format!("{} {} m\n", pdf_num((first[0] + dx) * scale), pdf_num(first[1] * scale)).as_bytes());
        for p in contour.iter().skip(1) {
            out.extend_from_slice(format!("{} {} l\n", pdf_num((p[0] + dx) * scale), pdf_num(p[1] * scale)).as_bytes());
        }
        out.extend_from_slice(b"h\n");
    }
    out.extend_from_slice(b"f\n");
    Ok((out, width))
}

/// Side bearing (em) given to a respaced glyph on each side.
const SIDE_BEARING: f64 = 0.05;

/// Shift and advance for a fallback glyph. Japanese faces draw Cyrillic and Greek full-width
/// (one em each, as in JIS X 0208) and have no proportional (`palt`) metrics for them, so a
/// word set that way reads as letter-spaced. Those letters get their ink width plus a side
/// bearing instead; everything else keeps the face's own advance.
fn proportional(ch: char, glyph: &pdfcraft_fonts::GlyphOutline) -> (f64, f64) {
    let respace = matches!(ch, '\u{0370}'..='\u{03FF}' | '\u{0400}'..='\u{052F}' | '\u{1F00}'..='\u{1FFF}');
    let ink = glyph.bbox[2] - glyph.bbox[0];
    if !respace || glyph.contours.is_empty() || !(ink > 0.0 && ink < glyph.width) {
        return (0.0, glyph.width);
    }
    (SIDE_BEARING - glyph.bbox[0], ink + 2.0 * SIDE_BEARING)
}

fn unicode_hex(ch: char) -> String {
    let mut units = [0u16; 2];
    let encoded = ch.encode_utf16(&mut units);
    encoded.iter().map(|u| format!("{u:04X}")).collect()
}

/// This build has no Japanese face to draw replacement text with.
fn no_japanese_font() -> EditError {
    EditError::Invalid(
        "this text needs PdfCraft's Japanese fallback font, which this build doesn't include \
         (official releases do; to build it in, set CRAFT_FONTS_DIR to a craft-fonts checkout)"
            .into(),
    )
}

/// The first of `faces` (best match first) that has a glyph for every one of `chars`, else the first.
fn fallback_face<'a>(faces: &[&'a CraftFont], chars: &[char], has_glyph: impl Fn(&CraftFont, char) -> bool) -> Option<&'a CraftFont> {
    faces.iter().copied().find(|face| chars.iter().all(|ch| has_glyph(face, *ch))).or_else(|| faces.first().copied())
}

fn type3_font(doc: &mut Document, fonts_res: &mut Dict, text: &str, family: crate::added::Family, bold: bool) -> Result<Type3Fallback, EditError> {
    let faces = pdfcraft_fonts::document_japanese_fonts_for_style(family == crate::added::Family::Times, bold);
    let mut chars = Vec::new();
    for ch in text.chars() {
        if !chars.contains(&ch) {
            if chars.len() >= MAX_TYPE3_GLYPHS {
                return Err(EditError::Invalid("Japanese replacement has too many unique characters".into()));
            }
            chars.push(ch);
        }
    }
    if chars.is_empty() {
        return Err(EditError::Invalid("replacement text is empty".into()));
    }
    // The faces differ in coverage (e.g. of Cyrillic), so use the best face that has every
    // character. When none has them all, the best face reports the character it lacks.
    let face = fallback_face(&faces, &chars, |face, ch| japanese_glyph_from(face, ch).is_ok()).ok_or_else(no_japanese_font)?;
    let family = face.family;
    let mut codes = Vec::with_capacity(chars.len());
    let mut charprocs = Dict::new();
    let mut widths = Vec::with_capacity(chars.len());
    let mut differences = vec![Object::Int(1)];
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CMapType 2 def\n1 begincodespacerange\n<01> <FF>\nendcodespacerange\n",
    );
    cmap.push_str(&format!("{} beginbfchar\n", chars.len()));
    for (i, ch) in chars.into_iter().enumerate() {
        let code = u8::try_from(i + 1).map_err(|_| EditError::Invalid("Japanese replacement has too many unique characters".into()))?;
        let glyph_name = format!("g{code:02X}");
        let (path, width) = type3_path(face, ch)?;
        let mut pd = Dict::new();
        pd.set(b"Length".to_vec(), path.len() as i64);
        let proc_ref = doc.add(Object::Stream(Stream::from_raw(pd, path)));
        charprocs.set(glyph_name.as_bytes().to_vec(), Object::Ref(proc_ref));
        differences.push(Object::name(&glyph_name));
        widths.push(Object::Real((width * 1000.0).round()));
        cmap.push_str(&format!("<{code:02X}> <{}>\n", unicode_hex(ch)));
        codes.push((ch, code, width));
    }
    cmap.push_str("endbfchar\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    let mut cmap_dict = Dict::new();
    cmap_dict.set(b"Length".to_vec(), cmap.len() as i64);
    let cmap_ref = doc.add(Object::Stream(Stream::from_raw(cmap_dict, cmap.into_bytes())));
    let mut encoding = Dict::new();
    encoding.set(b"Type".to_vec(), Object::name("Encoding"));
    encoding.set(b"Differences".to_vec(), Object::Array(differences));
    let mut font = Dict::new();
    font.set(b"Type".to_vec(), Object::name("Font"));
    font.set(b"Subtype".to_vec(), Object::name("Type3"));
    font.set(b"Name".to_vec(), Object::name("PCJapanese"));
    let mut descriptor = Dict::new();
    descriptor.set(b"Type".to_vec(), Object::name("FontDescriptor"));
    descriptor.set(b"FontName".to_vec(), Object::name(&format!("{}-{}", face.family, face.style).replace(' ', "")));
    descriptor.set(b"FontFamily".to_vec(), Object::String(PdfString::literal(face.family.as_bytes().to_vec())));
    descriptor.set(b"Flags".to_vec(), Object::Int(if face.family.contains("Mincho") { 6 } else { 4 }));
    descriptor.set(b"ItalicAngle".to_vec(), Object::Int(0));
    // PDF 1.7 tables 5.9 and 5.19: a Type 3 descriptor is indirect; Ascent/Descent may be omitted.
    font.set(b"FontDescriptor".to_vec(), Object::Ref(doc.add(Object::Dict(descriptor))));
    font.set(b"FontBBox".to_vec(), Object::Array(vec![Object::Int(0), Object::Int(-300), Object::Int(1000), Object::Int(1000)]));
    font.set(
        b"FontMatrix".to_vec(),
        Object::Array(vec![Object::Real(0.001), Object::Int(0), Object::Int(0), Object::Real(0.001), Object::Int(0), Object::Int(0)]),
    );
    font.set(b"FirstChar".to_vec(), Object::Int(1));
    font.set(b"LastChar".to_vec(), Object::Int(codes.len() as i64));
    font.set(b"Widths".to_vec(), Object::Array(widths));
    font.set(b"Encoding".to_vec(), Object::Dict(encoding));
    font.set(b"CharProcs".to_vec(), Object::Dict(charprocs));
    font.set(b"ToUnicode".to_vec(), Object::Ref(cmap_ref));
    let mut name = String::from("PCJp");
    let mut suffix = 0usize;
    while fonts_res.contains(name.as_bytes()) {
        suffix = suffix.saturating_add(1);
        name = format!("PCJp{suffix}");
    }
    fonts_res.set(name.as_bytes().to_vec(), Object::Dict(font));
    Ok(Type3Fallback { name, label: format!("{family} Type3"), codes })
}

/// A Type 3 font drawing `text`'s characters with `face`'s outlines (the document's own font
/// installed here, or its metric-compatible look-alike): only these glyphs go into the PDF.
///
/// `original` is the font being replaced: a look-alike that is not metric-compatible with it is
/// drawn with the original's advances, so lines keep their length.
pub(crate) fn outline_type3(
    doc: &mut Document,
    fonts_res: &mut Dict,
    face: &pdfcraft_fonts::faces::Face,
    text: &str,
    original: Option<&Metrics>,
) -> Result<Type3Fallback, EditError> {
    let fitter = original.map(|m| pdfcraft_fonts::faces::Fitter::new(face, &m.advance_samples()));
    let draw = |c: char| fitter.as_ref().map_or_else(|| face.glyph(c), |f| f.glyph(c));
    let mut chars: Vec<char> = Vec::new();
    for ch in text.chars() {
        if !chars.contains(&ch) {
            if chars.len() >= MAX_TYPE3_GLYPHS {
                return Err(EditError::Invalid("the replacement has too many different characters".into()));
            }
            chars.push(ch);
        }
    }
    let mut glyphs = Vec::with_capacity(chars.len());
    for &ch in &chars {
        let g = match draw(ch).or_else(|| crate::bidi::isolated_letter(ch).and_then(&draw)) {
            Some(g) => g,
            // A space the face doesn't map still takes room.
            None if ch.is_whitespace() => pdfcraft_fonts::faces::GlyphPath { ops: Vec::new(), advance: 0.25, bbox: [0.0; 4] },
            None => return Err(EditError::Invalid(format!("{} has no glyph for U+{:04X}", face.family, ch as u32))),
        };
        glyphs.push(g);
    }
    let mut codes = Vec::with_capacity(chars.len());
    let mut charprocs = Dict::new();
    let mut widths = Vec::with_capacity(chars.len());
    let mut differences = vec![Object::Int(1)];
    let mut bbox = [0f64, 0.0, 0.0, 0.0];
    let mut to_unicode = Vec::with_capacity(chars.len());
    for (i, (ch, g)) in chars.iter().zip(&glyphs).enumerate() {
        let code = u8::try_from(i + 1).map_err(|_| EditError::Invalid("the replacement has too many different characters".into()))?;
        let name = format!("g{code:02X}");
        let b = g.bbox;
        let mut proc = format!(
            "{} 0 {} {} {} {} d1\n",
            pdf_num((g.advance * 1000.0).round()),
            pdf_num(b[0].floor()),
            pdf_num(b[1].floor()),
            pdf_num(b[2].ceil()),
            pdf_num(b[3].ceil())
        )
        .into_bytes();
        if !g.ops.is_empty() {
            proc.extend_from_slice(&g.ops);
            proc.extend_from_slice(b"f\n");
        }
        charprocs.set(name.as_bytes().to_vec(), Object::Ref(doc.add(Object::Stream(Stream::flate(Dict::new(), &proc)))));
        differences.push(Object::name(&name));
        widths.push(Object::Real((g.advance * 1000.0).round()));
        to_unicode.push(format!("<{code:02X}> <{}>\n", unicode_hex(*ch)));
        bbox = [bbox[0].min(b[0]), bbox[1].min(b[1]), bbox[2].max(b[2]), bbox[3].max(b[3])];
        codes.push((*ch, code, g.advance));
    }
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CMapType 2 def\n1 begincodespacerange\n<01> <FF>\nendcodespacerange\n",
    );
    for block in to_unicode.chunks(100) {
        cmap.push_str(&format!("{} beginbfchar\n{}endbfchar\n", block.len(), block.concat()));
    }
    cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    let cmap_ref = doc.add(Object::Stream(Stream::flate(Dict::new(), cmap.as_bytes())));
    let mut encoding = Dict::new();
    encoding.set(b"Type".to_vec(), Object::name("Encoding"));
    encoding.set(b"Differences".to_vec(), Object::Array(differences));
    let mut descriptor = Dict::new();
    descriptor.set(b"Type".to_vec(), Object::name("FontDescriptor"));
    descriptor.set(b"FontName".to_vec(), Object::name(&face.family.replace(' ', "")));
    descriptor.set(b"FontFamily".to_vec(), Object::String(PdfString::literal(face.family.as_bytes().to_vec())));
    descriptor.set(b"Flags".to_vec(), Object::Int(32));
    descriptor.set(b"ItalicAngle".to_vec(), Object::Int(0));
    let mut font = Dict::new();
    font.set(b"Type".to_vec(), Object::name("Font"));
    font.set(b"Subtype".to_vec(), Object::name("Type3"));
    font.set(b"FontDescriptor".to_vec(), Object::Ref(doc.add(Object::Dict(descriptor))));
    font.set(b"FontBBox".to_vec(), Object::Array(bbox.iter().map(|v| Object::Real(v.round())).collect()));
    font.set(
        b"FontMatrix".to_vec(),
        Object::Array(vec![Object::Real(0.001), Object::Int(0), Object::Int(0), Object::Real(0.001), Object::Int(0), Object::Int(0)]),
    );
    font.set(b"FirstChar".to_vec(), Object::Int(1));
    font.set(b"LastChar".to_vec(), Object::Int(codes.len() as i64));
    font.set(b"Widths".to_vec(), Object::Array(widths));
    font.set(b"Encoding".to_vec(), Object::Dict(encoding));
    font.set(b"CharProcs".to_vec(), Object::Dict(charprocs));
    font.set(b"Resources".to_vec(), Object::Dict(Dict::new()));
    font.set(b"ToUnicode".to_vec(), Object::Ref(cmap_ref));
    let mut name = String::from("PCEdGlyphs");
    let mut suffix = 0usize;
    while fonts_res.contains(name.as_bytes()) {
        suffix = suffix.saturating_add(1);
        name = format!("PCEdGlyphs{suffix}");
    }
    fonts_res.set(name.as_bytes().to_vec(), Object::Dict(font));
    let source = match face.source {
        pdfcraft_fonts::faces::Source::Installed => "installed",
        pdfcraft_fonts::faces::Source::LookAlike => "look-alike",
    };
    Ok(Type3Fallback { name, label: format!("{} ({source})", face.family), codes })
}

pub(crate) fn type3_encode(fallback: &Type3Fallback, text: &str) -> Option<Vec<u8>> {
    text.chars().map(|ch| fallback.codes.iter().find(|(c, _, _)| *c == ch).map(|(_, code, _)| *code)).collect()
}

/// Replace the text of line `line` (an index into [`text_lines`]) on `page` with `text`.
pub fn replace_line(doc: &mut Document, page: usize, line: usize, text: &str) -> Result<LineEdit, EditError> {
    let text = text.replace(['\n', '\r'], " ");
    let lines = text_lines(doc, page)?;
    let target = lines.get(line).cloned().ok_or_else(|| EditError::Invalid(format!("page {} has no line {}", page + 1, line + 1)))?;
    // The line's own text changes nothing.
    if text == target.text {
        return Ok(LineEdit { substituted: None });
    }
    // Recognised text over a scan: the scan itself is repainted.
    if target.scanned {
        return crate::scan::edit(doc, page, &lines, crate::scan::Target::Line(line), &text, &BlockStyle::default());
    }
    // Words that stay keep their glyphs, kerning and run styles; only what changed is rewritten.
    if let Some(edit) = patched_line(doc, page, &lines, line, &text, None)? {
        return Ok(edit);
    }
    // A vertical line is rewritten as the paragraph it is, a character at a time down its column.
    if target.vertical
        && let Some(block) = group_blocks(&lines).iter().position(|b| b.lines.contains(&line))
    {
        return rewrite_block(doc, page, block, Some(&text), &BlockStyle::default());
    }
    // Right-to-left text is drawn joined, in display order (and read back in logical order).
    let rtl = target.rtl || crate::bidi::logical_rtl(&text);
    let text = crate::bidi::display(&text, rtl);
    let p = page_dict(doc, page)?;
    let mut res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let mut fonts_res = res.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    let streams = content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let first = target.ops.first().copied().filter(|i| *i < ops.len()).ok_or_else(|| EditError::Invalid("the page's content changed".into()))?;
    // The line's own font, when it can show every character.
    let font = fonts_res.get(target.font.as_bytes()).and_then(|f| doc.resolve(f).as_dict().cloned()).map(|d| Metrics::from_dict(doc, &d));
    let reused = font.as_ref().and_then(|m| own_encode(m, &text));
    // Words the line's font can't show go to a fallback; the rest keep the font.
    let runs = font_runs(&text, font.as_ref());
    let mixed = runs.iter().any(|(own, _)| *own) && runs.iter().any(|(own, _)| !own);
    let fallback_for = if mixed { fallback_text(&runs) } else { text.clone() };
    let mut substituted = None;
    let mut replacement: Vec<Op> = Vec::new();
    // ' and " also move to the next line; keep that.
    match ops[first].op.as_slice() {
        b"'" => replacement.push(Op::new("T*", vec![])),
        b"\"" => {
            replacement.push(Op::new("Tw", vec![ops[first].operands.first().cloned().unwrap_or(Object::Int(0))]));
            replacement.push(Op::new("Tc", vec![ops[first].operands.get(1).cloned().unwrap_or(Object::Int(0))]));
            replacement.push(Op::new("T*", vec![]));
        }
        _ => {}
    }
    // The size in text space: the current Tf's size; the new text's width in text space.
    let size = font_size_before(&ops, first).unwrap_or(target.size);
    let mut width = 0.0;
    let after_quote = replacement.len();
    match reused {
        Some(bytes) => {
            width += font.as_ref().map_or(0.0, |m| own_width(m, &bytes, size, &target.origin.state));
            replacement.push(Op::new("Tj", vec![Object::String(PdfString::literal(bytes))]));
        }
        None => {
            let own_cap = fonts_res.get(target.font.as_bytes()).and_then(|f| doc.resolve(f).as_dict().cloned()).and_then(|d| cap_height(doc, &d));
            let mut fallback_size = size;
            // One face for a text in one script; a face per script, combined, for a mixed one.
            let face = crate::fallback::face_for(&target.base_font, font.as_ref(), target.bold, target.italic, &fallback_for);
            let fallback_width: Measure;
            let (fallback_name, encode): (String, Encoder) = if let Some(face) = face {
                // The document's own typeface (installed) or its look-alike draws what's missing.
                let fallback = outline_type3(doc, &mut fonts_res, &face, &fallback_for, font.as_ref())?;
                substituted = Some(fallback.label.clone());
                let name = fallback.name.clone();
                let widths = fallback.clone();
                fallback_width = Box::new(move |s, at| s.chars().filter_map(|c| widths.codes.iter().find(|x| x.0 == c)).map(|x| x.2 * at).sum());
                (name, Box::new(move |s: &str| type3_encode(&fallback, s)))
            } else if needs_type3(&fallback_for) {
                let fallback = type3_font(doc, &mut fonts_res, &fallback_for, source_family(&target.base_font), target.bold)?;
                substituted = Some(fallback.label.clone());
                let name = fallback.name.clone();
                let widths = fallback.clone();
                fallback_width = Box::new(move |s, at| s.chars().filter_map(|c| widths.codes.iter().find(|x| x.0 == c)).map(|x| x.2 * at).sum());
                (name, Box::new(move |s: &str| type3_encode(&fallback, s)))
            } else {
                let win = pdfcraft_fonts::win_ansi(&fallback_for);
                // WinAnsi turns what it can't show into '?'; refuse rather than print the wrong thing.
                let back: String = win.iter().map(|b| char::from_u32(u32::from(*b)).unwrap_or('?')).collect();
                if fallback_for.chars().zip(back.chars()).any(|(a, b)| b == '?' && a != '?') {
                    return Err(EditError::Invalid(format!("\"{text}\" has characters neither {} nor Helvetica can show", target.base_font)));
                }
                let family = source_family(&target.base_font);
                let base = family.base_font(target.bold, target.italic);
                let substitute_name = format!("PCEd{}", base.replace('-', ""));
                fallback_size = matched_size(size, own_cap, standard_cap_height(family));
                substituted = Some(base.to_string());
                let bold = target.bold;
                fallback_width = Box::new(move |s, at| standard_width(family, bold, s, at));
                let mut f = Dict::new();
                f.set(b"Type".to_vec(), Object::name("Font"));
                f.set(b"Subtype".to_vec(), Object::name("Type1"));
                f.set(b"BaseFont".to_vec(), Object::name(base));
                f.set(b"Encoding".to_vec(), Object::name("WinAnsiEncoding"));
                fonts_res.set(substitute_name.clone().into_bytes(), Object::Dict(f));
                (substitute_name, Box::new(|s: &str| Some(pdfcraft_fonts::win_ansi(s))))
            };
            let runs = if mixed { runs } else { vec![(false, text.clone())] };
            let mut current: Option<bool> = None;
            for (own, piece) in &runs {
                let bytes = if *own { font.as_ref().and_then(|m| own_encode(m, piece)) } else { encode(piece) }
                    .ok_or_else(|| EditError::Invalid(format!("\"{piece}\" can't be shown")))?;
                width += match (own, &font) {
                    (true, Some(m)) => own_width(m, &bytes, size, &target.origin.state),
                    _ => fallback_width(piece, fallback_size) + piece.chars().count() as f64 * target.origin.state.char_spacing,
                };
                if current != Some(*own) {
                    let (name, at) = if *own { (target.font.as_str(), size) } else { (fallback_name.as_str(), fallback_size) };
                    replacement.push(Op::new("Tf", vec![Object::name(name), pdfcraft_content::num(at)]));
                    current = Some(*own);
                }
                replacement.push(Op::new("Tj", vec![Object::String(PdfString::literal(bytes))]));
            }
            if current != Some(true) {
                replacement.push(Op::new("Tf", vec![Object::name(&target.font), pdfcraft_content::num(size)]));
            }
        }
    }
    // A right-to-left line keeps its right edge: the new text starts where it then has to, moved
    // with a TJ adjustment (which moves the text position but not the line matrix that later
    // lines of the text object are placed from).
    if target.rtl {
        let scale = target.origin.state.scale.max(1e-6);
        // Measured along the line's own baseline, in text space (rotated lines included).
        let shift = geometry::rtl_shift(&target.origin.frame, width * scale);
        let adjust = -shift * 1000.0 / (size.max(1e-6) * scale);
        if adjust.is_finite() && adjust.abs() > 0.01 {
            replacement.insert(after_quote, Op::new("TJ", vec![Object::Array(vec![pdfcraft_content::num(adjust)])]));
        }
    }
    // Rebuild: the line's first operator becomes the replacement, its others go. Copies of the
    // line drawn in the same area go too, so the replacement is all that shows.
    let drops = coincident_ops(&lines, &[&target]);
    let new_data = splice(&pieces, &ops, |i| if i == first { (std::mem::take(&mut replacement), false) } else { (Vec::new(), !drops.contains(&i)) });
    let contents = rewritten_contents(doc, &streams, new_data);
    let page_ref = p.obj;
    if substituted.is_some() {
        res.set(b"Font".to_vec(), Object::Dict(fonts_res));
    }
    doc.update_dict(page_ref, |d| {
        d.set(b"Contents".to_vec(), contents);
        if substituted.is_some() {
            d.set(b"Resources".to_vec(), Object::Dict(res));
        }
    })?;
    Ok(LineEdit { substituted })
}

/// Edit line `index` of `lines` (the page's [`text_lines`]) to read `text` by patching the
/// operators that show it ([`patch::patch_line`]): `None` when it can't be patched, or would then
/// end past `limit` (along the line's baseline from where it starts, see [`geometry::Frame`]). A copy of the line drawn over it (fake bold, a hidden text
/// layer) would still show the old text, so such lines aren't patched.
fn patched_line(
    doc: &mut Document,
    page: usize,
    lines: &[TextLine],
    index: usize,
    text: &str,
    limit: Option<f64>,
) -> Result<Option<LineEdit>, EditError> {
    // Recognised text over a scan is edited by repainting the scan (crate::scan), never patched.
    let Some(target) = lines.get(index).filter(|l| !l.scanned) else { return Ok(None) };
    let copies: Vec<TextLine> = lines.iter().filter(|l| l.text.trim() == target.text.trim()).cloned().collect();
    if copies.len() > 1 && coincident_ops(&copies, &[target]).iter().any(|op| !target.ops.contains(op)) {
        return Ok(None);
    }
    let p = page_dict(doc, page)?;
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let fonts_res = res.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    let streams = content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let shown = interpret(doc, &ops, &fonts_res, &mut HashMap::new(), &mut Carry::new(), None);
    let (mut edits, right) = match patch::patch_line(target, text, &ops, &shown) {
        Err(_) => return Ok(None),
        Ok(patch::Patch::Same) => return Ok(Some(LineEdit { substituted: None })),
        Ok(patch::Patch::Ops { edits, right }) => (edits, right),
    };
    if let (Some(limit), Some(right)) = (limit, right)
        && right > limit
    {
        return Ok(None);
    }
    let new_data = splice(&pieces, &ops, |i| match edits.remove(&i) {
        Some(v) => (v, false),
        None => (Vec::new(), true),
    });
    let contents = rewritten_contents(doc, &streams, new_data);
    doc.update_dict(p.obj, |d| d.set(b"Contents".to_vec(), contents))?;
    Ok(Some(LineEdit { substituted: None }))
}

/// A paragraph token: whether it is a space, its text, the line it comes from (`None` when it
/// spans or joins lines) and its character range in the paragraph's text.
type BlockToken = (bool, String, Option<usize>, usize, usize);

/// A paragraph edit that changes words of one line only: that line's index, its new text and how
/// far right it may then reach (the paragraph's right edge; a one-line paragraph may grow to the
/// page's margin). `None` when the change crosses lines (it is then rewrapped).
fn one_line_change(lines: &[TextLine], b: &TextBlock, new: &str, crop: [f64; 4]) -> Option<(usize, String, f64)> {
    // The paragraph's text as group_blocks builds it, each character with the line it comes from
    // (`None` for the space joining two lines).
    let mut text: Vec<(char, Option<usize>)> = Vec::new();
    let mut segments: Vec<(usize, usize, usize)> = Vec::new(); // (line, start, end) in `text`
    for (j, &li) in b.lines.iter().enumerate() {
        let l = lines.get(li)?;
        let t = l.text.trim_matches(paragraph_separator);
        if j > 0 {
            if text.last().is_some_and(|c| c.0 == '-') {
                text.pop();
                if let Some(last) = segments.last_mut() {
                    last.2 = last.2.min(text.len());
                }
                // The word joined across the lines belongs to neither.
                for c in text.iter_mut().rev().take_while(|c| !c.0.is_whitespace()) {
                    c.1 = None;
                }
            } else {
                text.push((' ', None));
            }
        }
        let start = text.len();
        text.extend(t.chars().map(|c| (c, Some(li))));
        segments.push((li, start, text.len()));
    }
    if text.iter().map(|c| c.0).collect::<String>() != b.text {
        return None;
    }
    let mut old: Vec<BlockToken> = Vec::new();
    for (i, (c, owner)) in text.iter().enumerate() {
        let space = c.is_whitespace();
        match old.last_mut() {
            Some(t) if t.0 == space => {
                t.1.push(*c);
                if t.2 != *owner {
                    t.2 = None;
                }
                t.4 = i + 1;
            }
            _ => old.push((space, c.to_string(), *owner, i, i + 1)),
        }
    }
    let new_tokens = patch::text_tokens(new);
    let eq = |a: &BlockToken, b: &(bool, String)| a.0 == b.0 && (a.0 || a.1 == b.1);
    let mut pre = 0;
    while pre < old.len() && pre < new_tokens.len() && eq(&old[pre], &new_tokens[pre]) {
        pre += 1;
    }
    let mut suf = 0;
    while suf < old.len() - pre && suf < new_tokens.len() - pre && eq(&old[old.len() - 1 - suf], &new_tokens[new_tokens.len() - 1 - suf]) {
        suf += 1;
    }
    let changed = old.get(pre..old.len() - suf)?;
    let owner = match changed.first() {
        Some(first) => first.2?,
        // Typed between two tokens: into the line of the one before (else the one after).
        None => pre.checked_sub(1).and_then(|i| old.get(i)).or_else(|| old.get(pre)).and_then(|t| t.2)?,
    };
    if changed.iter().any(|t| t.2 != Some(owner)) {
        return None;
    }
    let &(li, seg_start, seg_end) = segments.iter().find(|s| s.0 == owner)?;
    let (from, to) = match (changed.first(), changed.last()) {
        (Some(f), Some(l)) => (f.3, l.4),
        _ => {
            let at = pre.checked_sub(1).and_then(|i| old.get(i)).filter(|t| t.2 == Some(owner)).map_or(seg_start, |t| t.4);
            (at, at)
        }
    };
    let middle: String = new_tokens.get(pre..new_tokens.len() - suf)?.iter().map(|t| t.1.as_str()).collect();
    let chars = |r: std::ops::Range<usize>| text.get(r).map(|s| s.iter().map(|c| c.0).collect::<String>());
    let segment = format!("{}{middle}{}", chars(seg_start..from)?, chars(to..seg_end)?);
    // The line's own text around its segment: leading spaces, and a hyphen or trailing spaces.
    let l = lines.get(li)?;
    let lead: String = l.text.chars().take_while(|c| paragraph_separator(*c)).collect();
    let old_segment = chars(seg_start..seg_end)?;
    let trail: String = l.text.chars().skip(lead.chars().count() + old_segment.chars().count()).collect();
    // A line may reach a little past the paragraph's edge (less than a sixth of an em) before the
    // paragraph is rewrapped; a one-line paragraph may grow to the page's margin. Measured along
    // the line's own baseline (it may be turned).
    let lf = l.origin.frame;
    let limit = if b.lines.len() == 1 {
        lf.u[1].max(lf.u[0] + geometry::room_to_grow(&lf, false, [0.0, 0.0], crop))
    } else {
        let mut pf = lines.get(*b.lines.first()?)?.origin.frame;
        for m in b.lines.iter().skip(1).filter_map(|i| lines.get(*i)) {
            pf.absorb(&m.origin.frame);
        }
        let edge = lf.coords(pf.point(pf.u[1], 0.0)).0;
        edge.max(lf.u[1]) + (l.size * 0.15).max(0.5)
    };
    Some((li, format!("{lead}{segment}{trail}"), limit))
}

/// Replace word `word` (0-based, counting the line's words as [`TextLine::text`] separates them
/// with spaces) of line `line` on `page` with `text`. On a scan only that word is repainted
/// (and the rest of its line, when the new word doesn't fit before the next one); elsewhere the
/// line is rewritten with the word changed.
pub fn replace_word(doc: &mut Document, page: usize, line: usize, word: usize, text: &str) -> Result<LineEdit, EditError> {
    let lines = text_lines(doc, page)?;
    let target = lines.get(line).ok_or_else(|| EditError::Invalid(format!("page {} has no line {}", page + 1, line + 1)))?;
    if target.scanned {
        let groups = word_groups(target);
        let ops =
            groups.get(word).cloned().ok_or_else(|| EditError::Invalid(format!("line {} has {} words, not {}", line + 1, groups.len(), word + 1)))?;
        return crate::scan::edit(doc, page, &lines, crate::scan::Target::Word { line, words: ops }, text, &BlockStyle::default());
    }
    let mut words: Vec<&str> = target.text.split_whitespace().collect();
    let count = words.len();
    let slot = words.get_mut(word).ok_or_else(|| EditError::Invalid(format!("line {} has {count} words, not {}", line + 1, word + 1)))?;
    *slot = text;
    let new = words.join(" ");
    replace_line(doc, page, line, &new)
}

/// Which of a line's drawn words ([`TextLine::words`]) make up each of its space-separated
/// words ([`TextLine::text`] split at spaces): a word may be drawn in pieces.
pub(crate) fn word_groups(line: &TextLine) -> Vec<std::ops::Range<usize>> {
    let one_each = || (0..line.words.len()).map(|i| i..i + 1).collect();
    let text: Vec<char> = line.text.chars().collect();
    let mut at = 0usize;
    let mut groups: Vec<std::ops::Range<usize>> = Vec::new();
    for (i, w) in line.words.iter().enumerate() {
        let piece: Vec<char> = w.text.trim().chars().collect();
        let mut spaced = at == 0;
        while text.get(at).is_some_and(|c| c.is_whitespace()) {
            at += 1;
            spaced = true;
        }
        if piece.is_empty() {
            continue;
        }
        if text.get(at..at + piece.len()) != Some(piece.as_slice()) {
            // The line's text was rewritten (right-to-left, normalised): one word per piece.
            return one_each();
        }
        at += piece.len();
        match groups.last_mut() {
            Some(g) if !spaced => g.end = i + 1,
            _ => groups.push(i..i + 1),
        }
    }
    groups
}

/// The size of the last `Tf` before operator `at`.
fn font_size_before(ops: &[Op], at: usize) -> Option<f64> {
    ops.get(..at)?.iter().rev().find(|o| o.is("Tf")).and_then(|o| o.num(o.operands.len().saturating_sub(1)))
}

/// The operators of every line drawn in the same area as one of `rects`. Documents sometimes
/// draw a line more than once (fake bold, an invisible text layer), and a surviving copy would
/// show the old text under the replaced line. Copies overlap a member's rect by more than half of
/// the smaller rect; neighbouring lines share no area.
fn coincident_ops(lines: &[TextLine], members: &[&TextLine]) -> std::collections::HashSet<usize> {
    let mut drop = std::collections::HashSet::new();
    for l in lines {
        // Overlap is measured between the lines' own (frame-aligned) boxes: the bounding boxes of
        // neighbouring lines of rotated text overlap, the lines themselves don't.
        let covered = members.iter().any(|m| geometry::overlap(&m.origin.frame, &l.origin.frame) > 0.5);
        if covered {
            drop.extend(l.ops.iter().copied());
        }
    }
    drop
}

/// The paragraphs on a page (0-based).
pub fn text_blocks(doc: &Document, page: usize) -> Result<Vec<TextBlock>, EditError> {
    let lines = text_lines(doc, page)?;
    Ok(group_blocks(&lines))
}

/// The paragraphs on a page as a reader sees them, including text drawn by form XObjects
/// (Export to Word, HTML and RTF). Read-only: indexes into this list are not
/// [`text_blocks`] indexes, so they can't be passed to [`replace_block`] or [`rewrite_block`].
pub fn reading_blocks(doc: &Document, page: usize) -> Result<Vec<TextBlock>, EditError> {
    let lines = reading_lines(doc, page)?;
    Ok(group_blocks(&lines))
}

/// [`reading_blocks`] with each paragraph's lines (Export a PDF ▸ exact layout places them).
pub fn reading_paragraphs(doc: &Document, page: usize) -> Result<Vec<(TextBlock, Vec<TextLine>)>, EditError> {
    let lines = reading_lines(doc, page)?;
    Ok(group_blocks(&lines)
        .into_iter()
        .map(|b| {
            let members = b.lines.iter().filter_map(|&i| lines.get(i).cloned()).collect();
            (b, members)
        })
        .collect())
}

/// Lines that share a left edge, a centre or a right edge (left, centred or right-aligned text).
fn aligned(a: &TextLine, b: &TextLine) -> bool {
    // Edges are measured along the lines' own baseline (see `geometry`).
    geometry::aligned(&a.origin.frame, &b.origin.frame, b.size.max(1.0))
}

fn group_blocks(lines: &[TextLine]) -> Vec<TextBlock> {
    let mut blocks: Vec<TextBlock> = Vec::new();
    let mut gap: Option<f64> = None;
    for (i, l) in lines.iter().enumerate() {
        let joins = i > 0
            && blocks.last().is_some_and(|b| {
                let Some(&p) = b.lines.last() else { return false };
                let prev = &lines[p];
                let g = geometry::line_gap(&prev.origin.frame, &l.origin.frame);
                // Right-to-left lines an edit wrote may start in a fallback font. A vertical line
                // is a paragraph of its own.
                // Recognised lines of a scan: each line has its own size (its box), and a scan's
                // line spacing wobbles a little.
                if prev.scanned || l.scanned {
                    return prev.scanned
                        && l.scanned
                        && prev.stream == l.stream
                        && (prev.size - l.size).abs() < prev.size.max(l.size) * 0.25
                        && (prev.rect[0] - l.rect[0]).abs() < l.size.max(1.0) * 1.5
                        && g > l.size * 0.7
                        && g < l.size * 2.2
                        && gap.is_none_or(|first| (g - first).abs() < first * 0.25);
                }
                !prev.vertical
                    && !l.vertical
                    && prev.stream == l.stream
                    && (prev.font == l.font && prev.base_font == l.base_font || prev.rtl && l.rtl)
                    && prev.bold == l.bold
                    && prev.italic == l.italic
                    && prev.color == l.color
                    && (prev.size - l.size).abs() < 0.01
                    && prev.origin.frame.parallel(&l.origin.frame)
                    && aligned(prev, l)
                    && g > l.size * 0.8
                    && g < l.size * 2.5
                    && gap.is_none_or(|first| (g - first).abs() < first * 0.2)
            });
        if joins
            && let Some(b) = blocks.last_mut()
            && let Some(&p) = b.lines.last()
        {
            let prev = &lines[p];
            gap.get_or_insert(geometry::line_gap(&prev.origin.frame, &l.origin.frame));
            if b.text.ends_with('-') {
                b.text.pop();
            } else {
                b.text.push(' ');
            }
            b.text.push_str(l.text.trim_matches(paragraph_separator));
            b.rect = [b.rect[0].min(l.rect[0]), b.rect[1].min(l.rect[1]), b.rect[2].max(l.rect[2]), b.rect[3].max(l.rect[3])];
            b.lines.push(i);
        } else {
            gap = None;
            blocks.push(TextBlock {
                text: l.text.trim_matches(paragraph_separator).to_string(),
                rect: l.rect,
                base_font: l.base_font.clone(),
                size: l.size,
                bold: l.bold,
                italic: l.italic,
                color: l.color,
                lines: vec![i],
                rtl: l.rtl,
                vertical: l.vertical,
                angle: l.angle,
                scanned: l.scanned,
            });
        }
    }
    blocks
}

// An ideographic space carries intentional Japanese spacing, including paragraph indentation.
// Keep other whitespace normalization unchanged.
fn paragraph_separator(c: char) -> bool {
    c.is_whitespace() && c != '\u{3000}'
}

/// Greedy word wrapping to `width` with `advance` giving a string's width.
pub(crate) fn wrap(text: &str, width: f64, advance: impl Fn(&str) -> f64) -> Vec<String> {
    wrap_widths(text, width, width, advance)
}

/// Greedy word wrapping, the first line to `first` and the others to `width`.
fn wrap_widths(text: &str, first: f64, width: f64, advance: impl Fn(&str) -> f64) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split(paragraph_separator).filter(|word| !word.is_empty()) {
        let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if !line.is_empty() && advance(&candidate) > if out.is_empty() { first } else { width } {
            out.push(std::mem::take(&mut line));
            line = word.to_string();
        } else {
            line = candidate;
        }
    }
    if !line.is_empty() || out.is_empty() {
        out.push(line);
    }
    out
}

/// Replace paragraph `block` (an index into [`text_blocks`]) with `text`, rewrapped to the
/// paragraph's width with its line spacing. The paragraph keeps its first line's position, font
/// (or Helvetica when the font can't show the text), size and colour.
pub fn replace_block(doc: &mut Document, page: usize, block: usize, text: &str) -> Result<LineEdit, EditError> {
    rewrite_block(doc, page, block, Some(text), &BlockStyle::default())
}

/// Formatting for a rewritten paragraph (`None` keeps the paragraph's own).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlockStyle {
    /// A standard font family, bold, italic.
    pub family: Option<(crate::added::Family, bool, bool)>,
    /// Override weight without choosing a different family (`None` keeps the source weight).
    pub bold: Option<bool>,
    /// Font size in points (user space).
    pub size: Option<f64>,
    /// Fill colour (RGB 0–1).
    pub color: Option<[f64; 3]>,
    pub align: Option<crate::added::Align>,
    /// Draw a line under each line of text.
    pub underline: Option<bool>,
    /// Line spacing as a multiple of the font size (1.2 is ordinary).
    pub line_spacing: Option<f64>,
    /// Character spacing (points) and horizontal scaling (percent).
    pub char_spacing: Option<f64>,
    pub scale: Option<f64>,
    /// Move the paragraph by `[dx, dy]` in user space (dragging its box).
    pub offset: Option<[f64; 2]>,
    /// Rewrap to this width in user space (dragging the box's edge).
    pub width: Option<f64>,
}

/// Rewrite paragraph `block` with new text (or its own) and formatting, rewrapped to its width.
pub fn rewrite_block(doc: &mut Document, page: usize, block: usize, text: Option<&str>, style: &BlockStyle) -> Result<LineEdit, EditError> {
    let lines = text_lines(doc, page)?;
    let blocks = group_blocks(&lines);
    let b = blocks.get(block).cloned().ok_or_else(|| EditError::Invalid(format!("page {} has no paragraph {}", page + 1, block + 1)))?;
    if b.scanned {
        let target = match b.lines.as_slice() {
            [one] => crate::scan::Target::Line(*one),
            many => crate::scan::Target::Paragraph(many.to_vec()),
        };
        // One line keeps its own line unless the style asks for a box (a width to wrap to).
        let target = if style.width.is_some() { crate::scan::Target::Paragraph(b.lines.clone()) } else { target };
        return crate::scan::edit(doc, page, &lines, target, text.unwrap_or(&b.text), style);
    }
    // Changing words without changing the style: unchanged text changes nothing, and words of one
    // line are patched in place (each run keeping its style); anything else is rewrapped.
    if *style == BlockStyle::default()
        && let Some(new) = text
    {
        let words = |s: &str| s.split(paragraph_separator).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        let new = words(new);
        if new == words(&b.text) {
            return Ok(LineEdit { substituted: None });
        }
        let crop = page_dict(doc, page)?.crop(doc);
        if !b.rtl
            && !b.vertical
            && let Some((index, line_text, limit)) = one_line_change(&lines, &b, &new, crop)
            && let Some(edit) = patched_line(doc, page, &lines, index, &line_text, Some(limit))?
        {
            return Ok(edit);
        }
    }
    let members: Vec<&TextLine> = b.lines.iter().map(|i| &lines[*i]).collect();
    let first = members[0];
    let p = page_dict(doc, page)?;
    let mut res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let mut fonts_res = res.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    let streams = content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let text = text.unwrap_or(&b.text).split(paragraph_separator).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ");
    // Right-to-left lines are drawn joined, in display order, and kept to the right edge.
    let rtl = b.rtl || crate::bidi::logical_rtl(&text);
    let shown_of = move |s: &str| crate::bidi::display(s, rtl);
    let o = &first.origin;
    let (font_name, old_size) = o.state.font.clone().ok_or_else(|| EditError::Invalid("the paragraph has no font".into()))?;
    let k = o.k.max(1e-6);
    // The paragraph's frame: its lines' extents along the first line's baseline (see `geometry`),
    // and the user-space length of a text-space unit along it. Widths, wrapping and alignment
    // are measured along the text direction, so rotated paragraphs rewrap along their own lines.
    let mut bf = first.origin.frame;
    for m in members.iter().skip(1) {
        bf.absorb(&m.origin.frame);
    }
    let kx = bf.kx.max(1e-6);
    // The size in text space: points ÷ the text-to-user scale.
    let size = style.size.map_or(old_size, |pt| (pt / k).max(0.1));
    // Spacing and scaling (text state), with the chosen values.
    let mut ts_state = o.state.clone();
    if let Some(c) = style.char_spacing {
        ts_state.char_spacing = c / k;
    }
    if let Some(sc) = style.scale {
        ts_state.scale = (sc / 100.0).clamp(0.1, 10.0);
    }
    // Justified lines get their own word spacing; other lines keep the paragraph's.
    if style.align == Some(crate::added::Align::Justify) {
        ts_state.word_spacing = 0.0;
    }
    let o_state = ts_state.clone();
    let metrics = fonts_res.get(font_name.as_bytes()).and_then(|f| doc.resolve(f).as_dict().cloned()).map(|d| Metrics::from_dict(doc, &d));
    let own_style = style.family.is_none() && style.bold.is_none();
    let reuse = own_style && metrics.as_ref().is_some_and(|m| own_encode(m, &shown_of(&text)).is_some());
    // With the paragraph's own style, words its font can't show go to a fallback and the rest
    // keep the font; a chosen family or weight sets the whole paragraph in it.
    let own_metrics = metrics.as_ref().filter(|_| own_style);
    let shown_text = shown_of(&text);
    let mixed = !reuse && own_metrics.is_some() && font_runs(&shown_text, own_metrics).iter().any(|(own, _)| *own);
    let fallback_for = if mixed { fallback_text(&font_runs(&shown_text, own_metrics)) } else { shown_text.clone() };
    // The chosen style also determines the real Japanese fallback outlines and advances.
    let (family, bold, italic) = style.family.unwrap_or((source_family(&b.base_font), b.bold, b.italic));
    let bold = style.bold.unwrap_or(bold);
    let face = match (&metrics, !reuse && own_style) {
        (Some(m), true) => pdfcraft_fonts::faces::face_for_descriptor(&b.base_font, m.weight, m.italic_angle, m.flags, &fallback_for),
        (None, true) => pdfcraft_fonts::faces::face_covering(&b.base_font, b.bold, b.italic, &fallback_for),
        _ => None,
    };
    let type3 = match face {
        Some(face) => Some(outline_type3(doc, &mut fonts_res, &face, &fallback_for, metrics.as_ref())?),
        None if !reuse && needs_type3(&fallback_for) => Some(type3_font(doc, &mut fonts_res, &fallback_for, family, bold)?),
        None => None,
    };
    // A standard fallback for the paragraph's own style is sized to match its capitals.
    let own_cap = fonts_res.get(font_name.as_bytes()).and_then(|f| doc.resolve(f).as_dict().cloned()).and_then(|d| cap_height(doc, &d));
    let fsize = if own_style && type3.is_none() { matched_size(size, own_cap, standard_cap_height(family)) } else { size };
    let std_width = move |s: &str, size: f64| -> f64 {
        match family {
            crate::added::Family::Courier => s.chars().count() as f64 * 0.6 * size,
            crate::added::Family::Times => pdfcraft_fonts::helvetica_width(s, size) * 0.92,
            crate::added::Family::Helvetica => pdfcraft_fonts::helvetica_width(s, size) * if bold { 1.05 } else { 1.0 },
        }
    };
    let [dx, dy] = style.offset.unwrap_or([0.0, 0.0]);
    if !(dx.is_finite() && dy.is_finite()) {
        return Err(EditError::Invalid("the paragraph can't be moved that far".into()));
    }
    // A paragraph keeps its width (or takes the one asked for); a single line grows to the right,
    // up to the page's margin.
    let width = match style.width {
        // Capped at the largest page PDF allows (14 400 pt).
        Some(w) if w.is_finite() => w.clamp(size * k, 14_400.0),
        Some(_) => return Err(EditError::Invalid("the paragraph's width must be a number".into())),
        // A right-to-left line grows to the left instead.
        None if members.len() == 1 && rtl => bf.length().max(size * k).max(geometry::room_to_grow(&bf, true, [dx, dy], p.crop(doc))),
        None if members.len() == 1 => bf.length().max(size * k).max(geometry::room_to_grow(&bf, false, [dx, dy], p.crop(doc))),
        None => bf.length().max(size * k),
    };
    // Width in text space of a piece in the paragraph's own font, and in the fallback.
    let own_width = |m: &Metrics, s: &str| -> f64 {
        own_encode(m, s)
            .map(|bytes| {
                m.codes(&bytes)
                    .iter()
                    .map(|(c, l)| m.width(*c) * size + o_state.char_spacing + if m.is_space(*c, *l) { o_state.word_spacing } else { 0.0 })
                    .sum::<f64>()
            })
            .unwrap_or(0.0)
    };
    let fallback_width = |s: &str| -> f64 {
        match &type3 {
            Some(fallback) => {
                fallback.codes.iter().map(|(ch, _, width)| s.chars().filter(|c| c == ch).count() as f64 * width * size).sum::<f64>()
                    + s.chars().count() as f64 * o_state.char_spacing
            }
            None => std_width(s, fsize) + s.chars().count() as f64 * o_state.char_spacing + s.matches(' ').count() as f64 * o_state.word_spacing,
        }
    };
    // How a line is shown: its runs, own font (`true`) or fallback.
    let runs_of = |s: &str| -> Vec<(bool, String)> {
        let s = shown_of(s);
        if reuse {
            vec![(true, s)]
        } else if mixed {
            font_runs(&s, own_metrics)
        } else {
            vec![(false, s)]
        }
    };
    let advance = |s: &str| -> f64 {
        let t: f64 = runs_of(s)
            .iter()
            .map(|(own, piece)| match (own, &metrics) {
                (true, Some(m)) => own_width(m, piece),
                _ => fallback_width(piece),
            })
            .sum();
        t * o_state.scale * kx
    };
    let vertical = members.iter().all(|l| l.vertical);
    // The first line may start right of the others (indented, or after text in another run on its
    // line): it keeps its start, and the other lines start where they did.
    // Measured along the first line's own baseline (the paragraph may be turned).
    let rest = members.iter().skip(1).map(|l| first.origin.frame.coords(l.origin.frame.origin).0).fold(f64::INFINITY, f64::min);
    let indent = if !rtl
        && !vertical
        && style.width.is_none()
        && matches!(style.align, None | Some(crate::added::Align::Left) | Some(crate::added::Align::Justify))
        && rest.is_finite()
        && -rest > 1.0
    {
        (-rest).min(width * 0.8)
    } else {
        0.0
    };
    let wrapped = if vertical { vec![text.clone()] } else { wrap_widths(&text, width - indent + 0.5, width + 0.5, advance) };
    let mut substituted = None;
    let new_font = !reuse;
    let (show_font, encode): (String, Encoder) = if let Some(m) = metrics.clone().filter(|_| reuse) {
        (font_name.clone(), Box::new(move |s: &str| own_encode(&m, s)))
    } else if let Some(fallback) = type3.clone() {
        let name = fallback.name.clone();
        let encoder = fallback.clone();
        substituted = Some(fallback.label.clone());
        (name, Box::new(move |s: &str| type3_encode(&encoder, s)))
    } else {
        let win = pdfcraft_fonts::win_ansi(&fallback_for);
        let back: String = win.iter().map(|c| char::from_u32(u32::from(*c)).unwrap_or('?')).collect();
        let base = family.base_font(bold, italic);
        if fallback_for.chars().zip(back.chars()).any(|(a, c)| c == '?' && a != '?') {
            return Err(EditError::Invalid(format!("\"{text}\" has characters neither {} nor {base} can show", b.base_font)));
        }
        let mut f = Dict::new();
        f.set(b"Type".to_vec(), Object::name("Font"));
        f.set(b"Subtype".to_vec(), Object::name("Type1"));
        f.set(b"BaseFont".to_vec(), Object::name(base));
        f.set(b"Encoding".to_vec(), Object::name("WinAnsiEncoding"));
        let name = if style.family.is_none() { String::from_utf8_lossy(SUBSTITUTE).into_owned() } else { format!("PCEd{}", base.replace('-', "")) };
        fonts_res.set(name.clone().into_bytes(), Object::Dict(f));
        if style.family.is_none() {
            substituted = Some(base.to_string());
        }
        (name, Box::new(|s: &str| Some(pdfcraft_fonts::win_ansi(s))))
    };
    // Line spacing in text space: the paragraph's own (scaled with the size), or 1.2 × the size.
    let lead = match style.line_spacing {
        Some(m) => size * m.clamp(0.5, 5.0),
        None if members.len() > 1 => geometry::line_gap(&members[0].origin.frame, &members[1].origin.frame) / k * size / old_size,
        None if o_state.leading > 0.0 => o_state.leading,
        None => size * 1.2,
    };
    let n = pdfcraft_content::num;
    // In its own graphics state, so a new colour (or anything else) stops at the paragraph.
    let mut block_ops = vec![Op::new("q", vec![])];
    // Moved: a translation inside that state. The move is in page space, so it is taken back
    // through the CTM's linear part into the space the paragraph is drawn in.
    if dx != 0.0 || dy != 0.0 {
        let c = o.ctm;
        let back = Matrix([c[0], c[1], c[2], c[3], 0.0, 0.0])
            .invert()
            .ok_or_else(|| EditError::Invalid("the paragraph is drawn in a space it can't be moved in".into()))?;
        let (ax, ay) = back.apply(dx, dy);
        block_ops.push(Op::new("cm", vec![n(1.0), n(0.0), n(0.0), n(1.0), n(ax), n(ay)]));
    }
    block_ops.push(Op::new("BT", vec![]));
    let mut state = o_state.clone();
    // Mixed paragraphs start in whichever font their first run uses.
    let starts_own = mixed && wrapped.first().and_then(|l| runs_of(l).first().map(|r| r.0)).unwrap_or(false);
    state.font = Some(if starts_own || reuse { (font_name.clone(), size) } else { (show_font.clone(), fsize) });
    if let Some([r, g, bl]) = style.color {
        state.fill = vec![Op::new("rg", vec![n(r), n(g), n(bl)])];
    }
    block_ops.extend(state.ops());
    // The matrix is kept to full precision: rounding a turned matrix would turn the text.
    block_ops.push(Op::new("Tm", o.tm.iter().map(|v| geometry::exact(*v)).collect()));
    // Alignment: each line's offset from the left edge, in text space.
    // A right-to-left paragraph keeps its right edge unless another alignment is chosen.
    let right_edge = bf.u[1] / kx;
    let avail = |i: usize| if i == 0 { width - indent } else { width };
    let offset = |line: &str, i: usize| -> f64 {
        let free = (avail(i) - advance(line)).max(0.0) / kx;
        let start = if i == 0 { 0.0 } else { -indent / kx };
        start
            + match style.align {
                Some(crate::added::Align::Center) => free / 2.0,
                Some(crate::added::Align::Right) => free,
                None if rtl => right_edge - advance(line) / kx,
                _ => 0.0,
            }
    };
    // Justify: word spacing (single-byte code 32 only) so each line but the last fills the width.
    let single_byte = if reuse || mixed { metrics.as_ref().is_some_and(|m| !m.composite) } else { true };
    let justify = style.align == Some(crate::added::Align::Justify) && single_byte;
    let mut x = 0.0;
    let mut tw_set = state.word_spacing;
    let mut current_font = state.font.as_ref().map(|(f, _)| f.clone());
    let mut underlines: Vec<(f64, f64, f64)> = Vec::new(); // (x0, x1, y) in text space
    if vertical {
        // Down the column from where its first character was, one em a character, each centred
        // across the column; the text matrix is set for every character.
        let base = o.tm;
        let mut i = 0usize;
        for (own, piece) in runs_of(&text) {
            for c in piece.chars() {
                let mut buf = [0u8; 4];
                let one: &str = c.encode_utf8(&mut buf);
                let (name, bytes) = match (own, &metrics) {
                    (true, Some(m)) if !reuse => (&font_name, own_encode(m, one)),
                    _ => (if own { &font_name } else { &show_font }, encode(one)),
                };
                let bytes = bytes.ok_or_else(|| EditError::Invalid(format!("\"{c}\" can't be shown")))?;
                let at = if *name == font_name { size } else { fsize };
                if current_font.as_deref() != Some(name.as_str()) {
                    block_ops.push(Op::new("Tf", vec![Object::name(name), n(at)]));
                    current_font = Some(name.clone());
                }
                let w = match (own, &metrics) {
                    (true, Some(m)) => own_width(m, one),
                    _ => fallback_width(one),
                };
                let (tx, ty) = ((size - w).max(0.0) / 2.0, -(i as f64) * size);
                let m = [base[0], base[1], base[2], base[3], base[4] + base[0] * tx + base[2] * ty, base[5] + base[1] * tx + base[3] * ty];
                block_ops.push(Op::new("Tm", m.iter().map(|v| geometry::exact(*v)).collect()));
                block_ops.push(Op::new("Tj", vec![Object::String(PdfString::literal(bytes))]));
                i += 1;
            }
        }
    }
    for (i, line) in wrapped.iter().enumerate().filter(|_| !vertical) {
        let dx = offset(line, i);
        if i > 0 || dx != 0.0 {
            block_ops.push(Op::new("Td", vec![n(dx - x), n(if i > 0 { -lead } else { 0.0 })]));
        }
        x = dx;
        let spaces = line.matches(' ').count();
        let tw = if justify && i + 1 < wrapped.len() && spaces > 0 {
            (avail(i) - advance(line)).max(0.0) / kx / o_state.scale / spaces as f64
        } else {
            state.word_spacing
        };
        if tw != tw_set {
            block_ops.push(Op::new("Tw", vec![n(tw)]));
            tw_set = tw;
        }
        for (own, piece) in runs_of(line) {
            let (name, bytes) = match (own, &metrics) {
                (true, Some(m)) if !reuse => (&font_name, own_encode(m, &piece)),
                _ => (if own { &font_name } else { &show_font }, encode(&piece)),
            };
            let bytes = bytes.ok_or_else(|| EditError::Invalid(format!("\"{piece}\" can't be shown")))?;
            if mixed && current_font.as_deref() != Some(name.as_str()) {
                block_ops.push(Op::new("Tf", vec![Object::name(name), n(if *name == font_name { size } else { fsize })]));
                current_font = Some(name.clone());
            }
            block_ops.push(Op::new("Tj", vec![Object::String(PdfString::literal(bytes))]));
        }
        let w = (advance(line) + (tw - state.word_spacing) * spaces as f64 * o_state.scale * kx) / kx;
        underlines.push((dx, dx + w, -(i as f64) * lead - size * 0.12));
    }
    block_ops.push(Op::new("ET", vec![]));
    if style.underline == Some(true) {
        // In text space (the paragraph's text matrix), in its fill colour.
        let colour: Vec<Op> = state
            .fill
            .iter()
            .map(|f| match f.op.as_slice() {
                b"g" => Op::new("G", f.operands.clone()),
                b"rg" => Op::new("RG", f.operands.clone()),
                b"k" => Op::new("K", f.operands.clone()),
                b"cs" => Op::new("CS", f.operands.clone()),
                b"sc" => Op::new("SC", f.operands.clone()),
                _ => Op::new("SCN", f.operands.clone()),
            })
            .collect();
        block_ops.push(Op::new("q", vec![]));
        block_ops.push(Op::new("cm", o.tm.iter().map(|v| geometry::exact(*v)).collect()));
        block_ops.extend(colour);
        block_ops.push(Op::new("w", vec![n(size * 0.06)]));
        for (x0, x1, y) in underlines {
            block_ops.push(Op::new("m", vec![n(x0), n(y)]));
            block_ops.push(Op::new("l", vec![n(x1), n(y)]));
        }
        block_ops.push(Op::new("S", vec![]));
        block_ops.push(Op::new("Q", vec![]));
    }
    block_ops.push(Op::new("Q", vec![]));
    // The paragraph's operators go, and so does anything drawn in the same area (a fake-bold
    // second copy, an invisible text layer): the new text is all that may show.
    let mut drop = coincident_ops(&lines, &members);
    drop.extend(members.iter().flat_map(|l| l.ops.iter().copied()));
    // Text shown earlier in the same text object stays first: the paragraph then goes where it
    // was, between two halves of the text object, so it keeps its place in reading order.
    let start = first.ops.first().copied().unwrap_or(o.bt_op);
    let split = ops
        .get(o.bt_op..start)
        .unwrap_or_default()
        .iter()
        .enumerate()
        .any(|(i, op)| matches!(op.op.as_slice(), b"Tj" | b"TJ" | b"'" | b"\"") && !drop.contains(&(o.bt_op + i)));
    // What the text after the paragraph expects: the state at its BT (or where it was split).
    let after = if split { &o.state } else { &o.bt_state };
    block_ops.extend(after.ops().into_iter().filter(|op| !op.is("Tf") || after.font.is_some()));
    if split {
        block_ops.insert(0, Op::new("ET", vec![]));
        block_ops.push(Op::new("BT", vec![]));
        block_ops.push(Op::new("Tm", o.tlm.iter().map(|v| geometry::exact(*v)).collect()));
        // Text shown earlier on the line moved the text position past the line's start: move
        // there again (a TJ adjustment moves the text position but not the line matrix).
        if !vertical && let Some(adjust) = o.state.font.as_ref().and_then(|(_, size)| tm_adjust(o.tlm, o.tm, size * o.state.scale)) {
            block_ops.push(Op::new("TJ", vec![Object::Array(vec![Object::Real(adjust)])]));
        }
    }
    // The paragraph's operators go, but each still moves the text position as it did, so text
    // after it in the same text object stays where it was.
    let shown = interpret(doc, &ops, &fonts_res, &mut HashMap::new(), &mut Carry::new(), None);
    let mut placeholders: HashMap<usize, Vec<Op>> = HashMap::new();
    for s in shown.iter().filter(|s| drop.contains(&s.op)) {
        let upright = !vertical
            && fonts_res
                .get(&s.font)
                .and_then(|f| doc.resolve(f).as_dict().cloned())
                .is_some_and(|f| matches!(vertical_encoding(doc, &f), Ok(false)));
        if let Some(op) = ops.get(s.op) {
            placeholders.insert(s.op, advance_placeholder(op, s, upright));
        }
    }
    let at = if split { start } else { o.bt_op };
    let new_data = splice(&pieces, &ops, |i| {
        let mut insert = if i == at { std::mem::take(&mut block_ops) } else { Vec::new() };
        if drop.contains(&i) {
            insert.extend(placeholders.remove(&i).unwrap_or_default());
        }
        (insert, !drop.contains(&i))
    });
    let contents = rewritten_contents(doc, &streams, new_data);
    if new_font {
        res.set(b"Font".to_vec(), Object::Dict(fonts_res));
    }
    let page_ref = p.obj;
    doc.update_dict(page_ref, |d| {
        d.set(b"Contents".to_vec(), contents);
        if new_font {
            d.set(b"Resources".to_vec(), Object::Dict(res));
        }
    })?;
    Ok(LineEdit { substituted })
}

/// The TJ adjustment that moves the text position from `from` to `to` along the line (both text
/// matrices of one line), at `size` × horizontal scale. `None` when there is nothing to move.
fn tm_adjust(from: [f64; 6], to: [f64; 6], size: f64) -> Option<f64> {
    let dx = if from[0].abs() >= from[1].abs() && from[0].abs() > 1e-9 {
        (to[4] - from[4]) / from[0]
    } else if from[1].abs() > 1e-9 {
        (to[5] - from[5]) / from[1]
    } else {
        return None;
    };
    let adjust = -dx * 1000.0 / size;
    (size.abs() > 1e-9 && adjust.is_finite() && adjust.abs() > 1e-6).then_some(adjust)
}

/// What a removed show operator leaves: the line move `'` and `"` make, and (for horizontal
/// text) a TJ adjustment that moves the text position as far as its glyphs did, painting nothing.
fn advance_placeholder(op: &Op, s: &Shown, horizontal: bool) -> Vec<Op> {
    let mut v = Vec::new();
    if op.is("\"") {
        v.push(Op::new("Tw", vec![op.operands.first().cloned().unwrap_or(Object::Int(0))]));
        v.push(Op::new("Tc", vec![op.operands.get(1).cloned().unwrap_or(Object::Int(0))]));
    }
    if op.is("'") || op.is("\"") {
        v.push(Op::new("T*", vec![]));
    }
    let d = s.state.size * s.state.scale;
    let adjust = -s.advance * 1000.0 / d;
    if horizontal && d.abs() > 1e-9 && adjust.is_finite() && adjust.abs() > 1e-6 {
        v.push(Op::new("TJ", vec![Object::Array(vec![Object::Real(adjust)])]));
    }
    v
}

/// Existing paragraph indexes, excluding streams owned by an added-content item.
pub(crate) fn selectable_blocks(
    doc: &Document,
    page: usize,
    excluded: &std::collections::BTreeSet<pdfcraft_cos::ObjRef>,
) -> Result<Vec<(usize, TextBlock)>, EditError> {
    let p = page_dict(doc, page)?;
    let streams = content_streams(doc, &p.dict);
    let lines = text_lines(doc, page)?;
    Ok(group_blocks(&lines)
        .into_iter()
        .enumerate()
        .filter(|(_, b)| {
            !b.lines
                .iter()
                .filter_map(|i| lines.get(*i))
                .any(|l| streams.get(l.stream).and_then(|(o, _)| o.as_ref()).is_some_and(|r| excluded.contains(&r)))
        })
        .collect())
}

/// Detect vertical CMaps before moving horizontal text. A broken/cyclic embedded CMap is
/// refused rather than guessing which direction TJ advances its text matrix.
fn vertical_encoding(doc: &Document, font: &Dict) -> Result<bool, EditError> {
    if font.name(b"Subtype") != Some(b"Type0") {
        return Ok(false);
    }
    let mut next = font.get(b"Encoding").cloned();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..8 {
        let Some(o) = next.take() else { return Ok(false) };
        if let Some(r) = o.as_ref()
            && !seen.insert(r)
        {
            return Err(EditError::Invalid("the text encoding is cyclic".into()));
        }
        match &*doc.resolve(&o) {
            Object::Name(n) => return Ok(n.ends_with(b"-V")),
            Object::Stream(stream) => {
                if let Some(mode) = stream.dict.get(b"WMode") {
                    match mode.as_int() {
                        Some(1) => return Ok(true),
                        Some(0) => {}
                        _ => return Err(EditError::Invalid("the text writing mode is invalid".into())),
                    }
                }
                let bytes = stream
                    .decoded_within(8 * 1024 * 1024)
                    .map_err(|_| EditError::Invalid("the text encoding cannot be decoded within its size limit".into()))?;
                let ops = parse(&bytes).ops;
                if let Some(mode) = ops.iter().rev().find(|op| op.is("def") && op.name(0) == Some(b"WMode")) {
                    return match mode.num(1) {
                        Some(0.0) => Ok(false),
                        Some(1.0) => Ok(true),
                        _ => Err(EditError::Invalid("the text writing mode is invalid".into())),
                    };
                }
                next = stream
                    .dict
                    .get(b"UseCMap")
                    .cloned()
                    .or_else(|| ops.iter().rev().find(|op| op.is("usecmap")).and_then(|op| op.operands.first().cloned()));
            }
            _ => return Err(EditError::Invalid("the text encoding is invalid".into())),
        }
    }
    Err(EditError::Invalid("the text encoding is nested too deeply".into()))
}

/// Translate paragraphs together without re-encoding glyphs, changing fonts or reflowing.
/// Numeric TJ offsets and text rise temporarily move each selected show operation, then
/// restore both advances and rise. The PDF reader advances the original glyph bytes itself:
/// no approximate font metrics are used to position following, unselected text (§9.4.4).
pub(crate) fn translate_blocks(doc: &mut Document, page: usize, indexes: &[usize], offset: [f64; 2]) -> Result<(), EditError> {
    if indexes.is_empty() {
        return Ok(());
    }
    let p = page_dict(doc, page)?;
    let streams = content_streams(doc, &p.dict);
    let lines = text_lines(doc, page)?;
    let blocks = group_blocks(&lines);
    let mut selected = std::collections::BTreeSet::new();
    for index in indexes {
        let b = blocks.get(*index).ok_or_else(|| EditError::Invalid("a selected paragraph no longer exists".into()))?;
        for line in &b.lines {
            let l = lines.get(*line).ok_or_else(|| EditError::Invalid("a selected text line no longer exists".into()))?;
            selected.extend(l.ops.iter().copied());
        }
    }
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let fonts = res.get(b"Font").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let shown = interpret(doc, &ops, &fonts, &mut HashMap::new(), &mut Carry::new(), None);
    let mut patches = HashMap::new();
    // Keep full precision: a tiny rounded text-space change can be magnified by a CTM,
    // and restoring rise/spacing must not alter following unselected text.
    let n = Object::Real;
    for s in shown.into_iter().filter(|s| selected.contains(&s.op)) {
        if !(0..=3).contains(&s.state.render_mode) {
            return Err(EditError::Invalid("text used as a clipping path cannot be moved in a group".into()));
        }
        let font = fonts
            .get(&s.font)
            .map(|f| doc.resolve(f))
            .and_then(|f| f.as_dict().cloned())
            .ok_or_else(|| EditError::Invalid("a selected paragraph has no font".into()))?;
        if vertical_encoding(doc, &font)? {
            return Err(EditError::Invalid("vertical text cannot be moved in a group".into()));
        }
        let inverse = s.tm.then(&s.state.ctm).invert().ok_or_else(|| EditError::Invalid("a selected paragraph has no area".into()))?;
        let [a, b, c, d, _, _] = inverse.0;
        let (dx, dy) = (a * offset[0] + c * offset[1], b * offset[0] + d * offset[1]);
        let denominator = s.state.size * s.state.scale;
        let shift = if dx == 0.0 {
            0.0
        } else if denominator.abs() > 1e-12 {
            -1000.0 * dx / denominator
        } else {
            return Err(EditError::Invalid("a selected paragraph has no horizontal advance".into()));
        };
        let rise = s.state.rise + dy;
        if ![shift, rise, dx, dy].iter().all(|v| v.is_finite() && v.abs() <= 1e12) {
            return Err(EditError::Invalid("the paragraph move is too large".into()));
        }
        let original = ops.get(s.op).ok_or_else(|| EditError::Invalid("a selected text operation is missing".into()))?;
        let mut replacement = Vec::new();
        let show = if original.is("'") || original.is("\"") {
            if original.is("\"") {
                let spacing = original
                    .operands
                    .get(..2)
                    .filter(|a| a.iter().all(|o| o.as_f64().is_some()))
                    .ok_or_else(|| EditError::Invalid("a text operation has invalid spacing".into()))?;
                for (operator, operand) in ["Tw", "Tc"].into_iter().zip(spacing) {
                    replacement.push(Op::new(operator, vec![operand.clone()]));
                }
            }
            replacement.push(Op::new("T*", vec![]));
            Op::new("Tj", vec![original.operands.last().cloned().ok_or_else(|| EditError::Invalid("a text operation has no string".into()))?])
        } else {
            original.clone()
        };
        if dy != 0.0 {
            replacement.push(Op::new("Ts", vec![n(rise)]));
        }
        if shift != 0.0 {
            replacement.push(Op::new("TJ", vec![Object::Array(vec![n(shift)])]));
        }
        replacement.push(show);
        if shift != 0.0 {
            replacement.push(Op::new("TJ", vec![Object::Array(vec![n(-shift)])]));
        }
        if dy != 0.0 {
            replacement.push(Op::new("Ts", vec![n(s.state.rise)]));
        }
        patches.insert(s.op, replacement);
    }
    if patches.len() != selected.len() {
        return Err(EditError::Invalid("a selected text operation cannot be moved".into()));
    }
    let data = splice(&pieces, &ops, |i| patches.remove(&i).map_or((Vec::new(), true), |v| (v, false)));
    let contents = rewritten_contents(doc, &streams, data);
    doc.update_dict(p.obj, |d| d.set(b"Contents".to_vec(), contents))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraph_wrapping_keeps_ideographic_spaces() {
        let width = |s: &str| s.chars().count() as f64;
        assert_eq!(wrap("A　　B C", 4.0, width), ["A　　B", "C"]);
        assert_eq!(wrap("A\u{a0}B C", 3.0, width), ["A B", "C"]);
        assert_eq!(wrap("A\u{2028}B C", 3.0, width), ["A B", "C"]);
        assert_eq!(wrap(" \tA  B\r\nC ", 3.0, width), ["A B", "C"]);
    }

    #[test]
    fn fallback_face_moves_on_when_the_best_face_lacks_a_character() {
        static JPAN: &[&str] = &["Jpan"];
        let mincho = CraftFont { family: "Mincho", style: "Regular", scripts: JPAN, bytes: b"" };
        let gothic = CraftFont { family: "Gothic", style: "Regular", scripts: JPAN, bytes: b"" };
        let faces = [&mincho, &gothic];
        // Only the Gothic face has the Cyrillic letter.
        let has = |face: &CraftFont, ch: char| ch.is_ascii() || face.family == "Gothic";
        assert_eq!(fallback_face(&faces, &['a', 'ф'], has).map(|f| f.family), Some("Gothic"));
        // Characters the best face has keep it.
        assert_eq!(fallback_face(&faces, &['a', 'b'], has).map(|f| f.family), Some("Mincho"));
        // No face has them all: the best face stays, and names the missing glyph.
        assert_eq!(fallback_face(&faces, &['a', 'ф'], |_, ch| ch.is_ascii()).map(|f| f.family), Some("Mincho"));
        assert!(fallback_face(&[], &['a'], has).is_none());
    }
}
