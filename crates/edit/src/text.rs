//! Edit a PDF ▸ Edit text: the text lines already on a page, and replacing a line's text in place.
//!
//! A *line* is a run of compatible text-showing operators on the same baseline, read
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

mod arabic_forms;
#[cfg(test)]
mod fidelity_tests;
#[cfg(test)]
mod grouping_tests;
mod patch;
#[path = "text_regions.rs"]
mod regions;
#[cfg(test)]
mod rewrite_tests;
mod spacing;
mod structure;
#[cfg(test)]
mod writing_tests;
use regions::{group_blocks, rewrite_styled_block};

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
    /// The Japanese or Hebrew fallback face the font subsets, when the line is in one (see [`same_font`]).
    face: Option<String>,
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
    /// Explicit marked-content scope (when present); distinct scopes must not be guessed into one paragraph.
    scope: Option<usize>,
}

impl TextLine {
    /// Origin of the source baseline in PDF user space, independent of font ascent/descent.
    pub fn baseline(&self) -> [f64; 2] {
        [self.origin.x, self.origin.baseline]
    }

    /// Leading used when a single source run wraps into additional rows.
    pub fn wrap_leading(&self) -> f64 {
        if self.origin.state.leading > 0.0 { self.origin.state.leading * self.origin.k } else { self.size * 1.2 }
    }
}

/// An embedded sfnt source face, read only for the inline editor. Bytes stay in memory and
/// are never installed, copied into assets, or used as a font for another document.
#[derive(Clone, Debug)]
pub struct TextEditorFont {
    pub resource: String,
    pub face: String,
    pub bytes: Vec<u8>,
}

pub fn text_editor_fonts(doc: &Document, page: usize) -> Result<Vec<TextEditorFont>, EditError> {
    let p = page_dict(doc, page)?;
    let resources = p.dict.get(b"Resources").and_then(|o| doc.dict(o)).unwrap_or_default();
    let fonts = resources.get(b"Font").and_then(|o| doc.dict(o)).unwrap_or_default();
    let mut budget = 32_usize << 20;
    let mut result = Vec::new();
    for (name, font) in fonts.iter().take(128) {
        let Some(font) = doc.dict(font) else { continue };
        let Some(bytes) = pdfcraft_fonts::pdf::embedded_sfnt(doc, &font) else { continue };
        if bytes.len() > budget {
            continue;
        }
        budget -= bytes.len();
        result.push(TextEditorFont {
            resource: String::from_utf8_lossy(name).into_owned(),
            face: Metrics::from_dict(doc, &font).base_font.rsplit('+').next().unwrap_or_default().to_owned(),
            bytes,
        });
    }
    // The approved full face follows all source subsets in the editor's font stack. It can
    // display newly inserted glyphs before Apply without changing the source text's face.
    let source_faces: Vec<_> = result.iter().map(|p| p.face.clone()).collect();
    for face in source_faces {
        for full in pdfcraft_fonts::embedding::matching_faces(&face) {
            if full.bytes.len() > budget || result.iter().any(|p| p.resource == format!("PCApproved{}", full.name())) {
                continue;
            }
            budget -= full.bytes.len();
            result.push(TextEditorFont { resource: format!("PCApproved{}", full.name()), face: face.clone(), bytes: full.bytes.to_vec() });
        }
    }
    Ok(result)
}

/// Load an explicit full face into this page's resources. Nothing on the page is replaced;
/// the new resource can complete matching source subsets or be chosen in a text style.
pub fn register_text_font(doc: &mut Document, page: usize, bytes: &[u8]) -> Result<String, EditError> {
    pdfcraft_fonts::embedding::validate_document_input(bytes).map_err(EditError::Invalid)?;
    let (_, postscript) = pdfcraft_fonts::embedding::names(bytes).map_err(EditError::Invalid)?;
    let p = page_dict(doc, page)?;
    let mut resources = p.dict.get(b"Resources").and_then(|o| doc.dict(o)).unwrap_or_default();
    let mut fonts = resources.get(b"Font").and_then(|o| doc.dict(o)).unwrap_or_default();
    let name = pdfcraft_fonts::embedding::embed(doc, &mut fonts, bytes, &postscript).map_err(EditError::Invalid)?;
    resources.set(b"Font".to_vec(), Object::Dict(fonts));
    doc.update_dict(p.obj, |d| d.set(b"Resources".to_vec(), Object::Dict(resources)))?;
    Ok(name)
}

/// Read-only draft bounds, measured with the same PDF rewrite used by Apply/Save.
#[derive(Clone, Debug, PartialEq)]
pub struct TextEditLayout {
    pub source_rect: [f64; 4],
    pub draft_rect: Option<[f64; 4]>,
    pub overflow: bool,
}

pub fn text_edit_layout(doc: &Document, page: usize, block: usize, text: &str, style: &BlockStyle) -> Result<TextEditLayout, EditError> {
    let original = text_blocks(doc, page)?;
    let source = original.get(block).ok_or(EditError::Invalid("text block does not exist".into()))?;
    if text == source.editor_text && *style == BlockStyle::default() {
        return Ok(TextEditLayout { source_rect: source.rect, draft_rect: Some(source.rect), overflow: false });
    }
    // Subtract the untouched runs by value, rather than by operator offsets: a rewrite may
    // split BT/ET or add font resources. A multiset also handles coincident repeated text.
    let key =
        |line: &TextLine| (line.text.clone(), line.font.clone(), line.rect.map(f64::to_bits), line.size.to_bits(), line.color.map(f64::to_bits));
    let mut untouched = std::collections::BTreeMap::new();
    for (index, line) in text_lines(doc, page)?.iter().enumerate() {
        if !source.lines.contains(&index) {
            *untouched.entry(key(line)).or_insert(0_usize) += 1;
        }
    }
    let mut draft = doc.clone();
    rewrite_block(&mut draft, page, block, Some(text), style)?;
    let mut rect: Option<[f64; 4]> = None;
    for line in text_lines(&draft, page)? {
        if let Some(count) = untouched.get_mut(&key(&line))
            && *count > 0
        {
            *count -= 1;
            continue;
        }
        rect = Some(rect.map_or(line.rect, |r| [r[0].min(line.rect[0]), r[1].min(line.rect[1]), r[2].max(line.rect[2]), r[3].max(line.rect[3])]));
    }
    let overflow = rect
        .is_some_and(|r| r[0] < source.rect[0] - 0.5 || r[1] < source.rect[1] - 0.5 || r[2] > source.rect[2] + 0.5 || r[3] > source.rect[3] + 0.5);
    Ok(TextEditLayout { source_rect: source.rect, draft_rect: rect, overflow })
}

/// One text-showing operator of a line: its text, its box as drawn (user space: bottom-left,
/// bottom-right and top-left corners, from the font's descent to its ascent) and its operator.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShownWord {
    pub text: String,
    pub quad: [[f64; 2]; 3],
    pub op: usize,
    /// Where it starts: the text matrix and text line matrix (text space) and the CTM; its
    /// advance (text space) and the text space units one `TJ` thousandth is times 1000 (font
    /// size × horizontal scaling); the operators setting its text state (font, character and
    /// word spacing, horizontal scaling, rise). A scan edit rewrites invisible words with these
    /// and leaves the text state as it found it.
    pub tm: [f64; 6],
    pub tlm: [f64; 6],
    pub ctm: [f64; 6],
    pub advance: f64,
    pub unit: f64,
    pub state: Vec<Op>,
    /// Drawn invisibly by its rendering mode (3 or 7).
    pub invisible: bool,
}

impl ShownWord {
    fn of(s: &Shown) -> ShownWord {
        let mut state = TextState::of(&s.state).ops();
        state.retain(|o| matches!(o.op.as_slice(), b"Tf" | b"Tc" | b"Tw" | b"Tz" | b"Ts"));
        ShownWord {
            text: s.text.clone(),
            quad: s.quad,
            op: s.op,
            tm: s.tm.0,
            tlm: s.tlm.0,
            ctm: s.state.ctm.0,
            advance: s.advance,
            unit: s.state.size * s.state.scale,
            state,
            invisible: matches!(s.state.render_mode, 3 | 7),
        }
    }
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
        // A hair away from 100 is 100 (rounding of a measured fit): Acrobat draws any other
        // horizontal scaling unhinted, visibly heavier.
        let scale = self.scale * 100.0;
        v.push(Op::new("Tz", vec![n(if (scale - 100.0).abs() < 0.05 { 100.0 } else { scale })]));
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

/// An editable text region: adjacent runs on visual rows, followed by aligned rows.
/// A region may contain several source fonts, sizes, colours and weights.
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
    /// Counterclockwise baseline angle in page user space, in degrees.
    pub rotation: f64,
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
    /// Visual rows; each contains indexes into [`text_lines`], including mixed-style runs.
    pub rows: Vec<Vec<usize>>,
    /// Text for the inline editor, with a newline only between visual rows.
    pub editor_text: String,
    /// Byte ranges in `editor_text` and their source line indexes.
    pub spans: Vec<(std::ops::Range<usize>, usize)>,
}

impl TextBlock {
    /// Preserve styles outside the changed range; inserted characters inherit the surrounding
    /// source run. Byte ranges are always UTF-8 boundaries. Linear time, including large edits.
    pub fn edited_spans(&self, draft: &str) -> Vec<(std::ops::Range<usize>, usize)> {
        if self.editor_text.len() > 4_000_000 || draft.len() > 4_000_000 {
            return vec![(0..draft.len(), self.lines.first().copied().unwrap_or(0))];
        }
        let old: Vec<_> = self.editor_text.chars().collect();
        let new: Vec<_> = draft.char_indices().collect();
        let prefix = old.iter().zip(&new).take_while(|(a, (_, b))| *a == b).count();
        let suffix =
            old.iter().rev().zip(new.iter().rev()).take(old.len().min(new.len()).saturating_sub(prefix)).take_while(|(a, (_, b))| *a == b).count();
        let mut original = Vec::with_capacity(old.len());
        let mut span = 0;
        for (byte, _) in self.editor_text.char_indices() {
            while self.spans.get(span).is_some_and(|(r, _)| byte >= r.end) {
                span += 1;
            }
            original.push(self.spans.get(span).or_else(|| self.spans.last()).map_or(0, |(_, i)| *i));
        }
        let inherited = original.get(prefix.saturating_sub(1)).or_else(|| original.get(prefix)).copied().unwrap_or(0);
        let mut result: Vec<(std::ops::Range<usize>, usize)> = Vec::new();
        for (i, (byte, ch)) in new.iter().enumerate() {
            let source = if i < prefix {
                original.get(i).copied()
            } else if i >= new.len().saturating_sub(suffix) {
                original.get(old.len().saturating_sub(new.len() - i)).copied()
            } else {
                Some(inherited)
            }
            .unwrap_or(inherited);
            let end = byte.saturating_add(ch.len_utf8());
            if let Some((range, _)) = result.last_mut().filter(|(_, prev)| *prev == source) {
                range.end = end;
            } else {
                result.push((*byte..end, source));
            }
        }
        result
    }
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

    /// Paint position of the line's last text-showing operator: `(content-stream index,
    /// operator index in the page's joined stream)`. Lines paint in order of this tuple.
    /// (Lines from `text_lines` never come from form XObjects, so `stream` is always a
    /// page content-stream index and `ops` are indices into the joined operator list.)
    pub fn paint_pos(&self) -> (usize, usize) {
        (self.stream, self.ops.iter().max().copied().unwrap_or(0))
    }

    /// A line drawn by a form XObject paints where the page draws the form (`crate::forms`).
    pub(crate) fn paint_at(&mut self, stream: usize, op: usize) {
        (self.stream, self.ops) = (stream, vec![op]);
    }

    fn rotation(&self) -> f64 {
        let m = Matrix(self.origin.tm).then(&Matrix(self.origin.ctm)).0;
        m[1].atan2(m[0]).to_degrees()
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
    /// The Japanese or Hebrew fallback face the font subsets, when the font is one (see [`is_type3_fallback`]).
    face: Option<String>,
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
    let mut results: Vec<(Vec<Op>, bool)> = (0..ops.len()).map(&mut edit).collect();
    drop_emptied_text_objects(ops, &mut results);
    let mut edits = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let (insert, keep) = results.get_mut(i).map_or((Vec::new(), true), std::mem::take);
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

/// Text objects an edit left showing nothing (every show operator in them removed): their `BT` and
/// `ET` go, and so do the operators placing text in them (which mean nothing outside one); the text
/// state and colour they set stay, outside a text object, for what is drawn after. Text objects that
/// showed nothing before the edit stay as they were.
fn drop_emptied_text_objects(ops: &[Op], results: &mut [(Vec<Op>, bool)]) {
    let shows = |op: &Op| matches!(op.op.as_slice(), b"Tj" | b"TJ" | b"'" | b"\"");
    let places = |op: &Op| matches!(op.op.as_slice(), b"Td" | b"TD" | b"Tm" | b"T*");
    let mut open: Option<usize> = None;
    for (i, op) in ops.iter().enumerate() {
        if op.is("BT") {
            open = Some(i);
            continue;
        }
        if !op.is("ET") {
            continue;
        }
        let Some(bt) = open.take() else { continue };
        let inside = || (bt + 1..i).filter_map(|j| ops.get(j).zip(results.get(j)));
        let showed = inside().any(|(o, _)| shows(o));
        let still = inside().any(|(o, (insert, keep))| *keep && shows(o) || insert.iter().any(shows))
            || results.get(i).is_some_and(|(insert, _)| insert.iter().any(shows));
        if !showed || still {
            continue;
        }
        for j in [bt, i] {
            if let Some(r) = results.get_mut(j) {
                r.1 = false;
            }
        }
        for j in bt + 1..i {
            let (Some(o), Some(r)) = (ops.get(j), results.get_mut(j)) else { continue };
            r.0.retain(|x| !places(x));
            if places(o) {
                r.1 = false;
            }
        }
        if let Some(r) = results.get_mut(i) {
            r.0.retain(|x| !places(x));
        }
    }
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

/// The prefix of the names under which [`font_resources`] lists the fonts graphics states set.
const GS_FONT: &[u8] = b"PCgs.";

/// A resource dictionary's fonts by name, with the fonts its graphics states set (`/Font` in an
/// ExtGState, ISO 32000-2 §8.4.5) as `PCgs.<state name>`, their size as `/PCgsSize`. `gs` sets
/// them (see [`interpret`]); a rewrite that shows one writes it into the page's fonts by that name.
pub(crate) fn font_resources(doc: &Document, res: &Dict) -> Dict {
    let mut fonts = res.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    let states = res.get(b"ExtGState").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap_or_default();
    for (name, state) in states.iter().take(256) {
        let Some(state) = doc.resolve(state).as_dict().cloned() else { continue };
        let Some(entry) = state.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_array().cloned()) else { continue };
        let (Some(font), Some(size)) =
            (entry.first().and_then(|f| doc.resolve(f).as_dict().cloned()), entry.get(1).and_then(|s| doc.resolve(s).as_f64()))
        else {
            continue;
        };
        let mut font = font;
        font.set(b"PCgsSize".to_vec(), Object::Real(size));
        fonts.set([GS_FONT, name].concat(), Object::Dict(font));
    }
    fonts
}

fn fill_color(fill: &[Op]) -> [f64; 3] {
    let Some(op) = fill.iter().rev().find(|op| matches!(op.op.as_slice(), b"g" | b"rg" | b"k" | b"sc" | b"scn")) else {
        return [0.0, 0.0, 0.0];
    };
    let space = match op.op.as_slice() {
        b"sc" | b"scn" => match op.operands.len() {
            1 => b"g".as_slice(),
            3 => b"rg".as_slice(),
            4 => b"k".as_slice(),
            _ => return [0.0; 3],
        },
        other => other,
    };
    match space {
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
    extra_ops: Vec<usize>,
    /// Advance in text space, including spacing and TJ adjustments.
    advance: f64,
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
    bt: usize,
    font: Vec<u8>,
    base_font: String,
    face: Option<String>,
    size: f64,
    bold: bool,
    italic: bool,
    decodable: bool,
    scope: Option<usize>,
    /// Bottom-left, bottom-right and top-left corners of its box (user space).
    quad: [[f64; 2]; 3],
    /// Drawn invisibly (rendering mode 3 or 7).
    invisible: bool,
    /// In a font written vertically (`/WMode 1`): `advance` and `frame` run down the page.
    vertical: bool,
}

/// The graphics state carried from one of a page's content streams to the next: the streams
/// are one stream in pieces (§7.8.2), so a `cm` (AutoCAD scales the whole page in the first
/// stream), an unbalanced `q`, the font and the colour still apply in the streams after it.
struct Carry {
    ts: Ts,
    stack: Vec<Ts>,
    marked: Vec<Option<usize>>,
    /// Marked-content id → its block-level structure element ([`structure::mcid_blocks`]).
    blocks: Rc<HashMap<i64, u32>>,
}

impl Carry {
    fn new() -> Self {
        let ts = Ts {
            ctm: Matrix::IDENTITY,
            fill: Vec::new(),
            stroke: Vec::new(),
            line_width: None,
            font: None,
            face: None,
            size: 0.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            scale: 1.0,
            leading: 0.0,
            rise: 0.0,
            render_mode: 0,
        };
        Carry { ts, stack: Vec::new(), marked: Vec::new(), blocks: Rc::default() }
    }
}

/// A `Do` met while interpreting: its operator index, XObject name and the state there.
type Invocation = (usize, Vec<u8>, Ts);

fn interpret(
    doc: &Document,
    ops: &[Op],
    fonts_res: &Dict,
    cache: &mut HashMap<Vec<u8>, (Rc<Metrics>, Option<String>)>,
    carry: &mut Carry,
    mut invoked: Option<&mut Vec<Invocation>>,
    logical_text: bool,
) -> Vec<Shown> {
    let mut out: Vec<Shown> = Vec::new();
    let mut ts = carry.ts.clone();
    let mut at_bt = (0usize, ts.clone());
    let mut stack: Vec<Ts> = std::mem::take(&mut carry.stack);
    let (mut tm, mut tlm) = (Matrix::IDENTITY, Matrix::IDENTITY);
    let mut bt = 0usize;
    let mut marked = std::mem::take(&mut carry.marked);
    let mut actual: Vec<Option<(usize, usize, String)>> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        match op.op.as_slice() {
            b"BMC" | b"BDC" => {
                if marked.len() < 256 {
                    // Marked text paragraphs/headings are authoritative boundaries. Ignore
                    // artifacts and inner spans, which inherit their enclosing region.
                    let region = matches!(op.name(0), Some(b"P" | b"H" | b"H1" | b"H2" | b"H3" | b"H4" | b"H5" | b"H6" | b"LI" | b"TD" | b"TH"));
                    // Tagged content names its block in the structure tree (Chrome tags every
                    // block `/NonStruct`): that element is the region, whatever the tag.
                    let block = op
                        .operands
                        .get(1)
                        .and_then(Object::as_dict)
                        .and_then(|d| d.get(b"MCID"))
                        .and_then(Object::as_int)
                        .and_then(|mcid| carry.blocks.get(&mcid))
                        .and_then(|b| usize::try_from(*b).ok())
                        .map(|b| usize::MAX - b);
                    marked.push(if block.is_some() {
                        block
                    } else if region {
                        Some(i)
                    } else {
                        marked.last().copied().flatten()
                    });
                    let logical = op.operands.get(1).and_then(Object::as_dict).and_then(|d| d.get(b"ActualText")).and_then(|s| match s {
                        Object::String(s) if s.bytes.len() <= 4_000_000 => Some(s.to_text()),
                        _ => None,
                    });
                    actual.push(if logical_text { logical.map(|s| (out.len(), i, s)) } else { None });
                }
            }
            b"EMC" => {
                marked.pop();
                if let Some(Some((start, open, logical))) = actual.pop() {
                    let tail = out.split_off(start.min(out.len()));
                    let mut items = tail.into_iter();
                    if let Some(mut first) = items.next() {
                        for shown in items {
                            first.extra_ops.push(shown.op);
                            first.extra_ops.extend(shown.extra_ops);
                            first.rect = [
                                first.rect[0].min(shown.rect[0]),
                                first.rect[1].min(shown.rect[1]),
                                first.rect[2].max(shown.rect[2]),
                                first.rect[3].max(shown.rect[3]),
                            ];
                            first.frame.absorb(&shown.frame);
                        }
                        first.extra_ops.extend([open, i]);
                        first.text = logical;
                        first.start_x = first.rect[0];
                        first.advance = (first.rect[2] - first.rect[0]) / first.tm.then(&first.state.ctm).0[0].abs().max(1e-6);
                        out.push(first);
                    }
                }
            }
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
                    let (m, face) = cache.entry(name.to_vec()).or_insert_with(|| {
                        let dict = fonts_res.get(name).and_then(|f| doc.resolve(f).as_dict().cloned());
                        let metrics = dict.as_ref().map_or_else(|| Rc::new(Metrics::fallback()), |d| Metrics::shared(doc, d));
                        let face = dict.filter(is_type3_fallback).map(|_| metrics.base_font.clone());
                        (metrics, face)
                    });
                    ts.font = Some((name.to_vec(), m.clone()));
                    ts.face = face.clone();
                }
            }
            // A graphics state may set the font (ISO 32000-2 §8.4.5): `font_resources` lists it.
            b"gs" => {
                if let Some(state) = op.name(0) {
                    let name = [GS_FONT, state].concat();
                    if let Some(dict) = fonts_res.get(&name).and_then(|f| doc.resolve(f).as_dict().cloned()) {
                        ts.size = dict.get(b"PCgsSize").and_then(Object::as_f64).unwrap_or(ts.size);
                        let (m, face) = cache.entry(name.clone()).or_insert_with(|| (Metrics::shared(doc, &dict), None));
                        ts.font = Some((name, m.clone()));
                        ts.face = face.clone();
                    }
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
                let tm_start = tm;
                let start = trm0.apply(0.0, ts.rise);
                let mut text = String::new();
                let mut decodable = true;
                // How far the run goes along its direction (text space): to the right, or down
                // for a font written vertically (whose glyphs reach `across` either side).
                let vertical = m.vertical;
                let mut x_text = 0.0;
                let mut across: Option<(f64, f64)> = None;
                // Where the glyphs start and end (adjustments before the first or after the last one
                // move the text position, but nothing is drawn there).
                let mut ink: Option<(f64, f64)> = None;
                for p in &pieces {
                    match p {
                        Object::String(s) => {
                            let start = x_text;
                            for (code, len) in m.codes(&s.bytes) {
                                match m.text_of(code) {
                                    Some(t) => text.push_str(&t),
                                    None => decodable = false,
                                }
                                let spacing = ts.char_spacing + if m.is_space(code, len) { ts.word_spacing } else { 0.0 };
                                if vertical {
                                    // Down by the vertical advance; spacing moves up the page
                                    // (ISO 32000-2 §9.4.4: ty = w1 × Tfs + Tc + Tw).
                                    x_text += m.vertical_advance(code) * ts.size - spacing;
                                    let left = m.vertical_offset(code).0 * ts.size * ts.scale;
                                    let right = left + m.width(code) * ts.size * ts.scale;
                                    across = Some(across.map_or((left, right), |(a, b)| (a.min(left), b.max(right))));
                                } else {
                                    x_text += (m.width(code) * ts.size + spacing) * ts.scale;
                                }
                            }
                            if !s.bytes.is_empty() {
                                let (lo, hi) = (start.min(x_text), start.max(x_text));
                                ink = Some(ink.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
                            }
                        }
                        other => {
                            if let Some(n) = other.as_f64() {
                                // Vertical text moves down by a positive number (§9.4.3).
                                let dx = if vertical { n / 1000.0 * ts.size } else { -n / 1000.0 * ts.size * ts.scale };
                                // A large gap inside TJ reads as a space.
                                if dx > ts.size * 0.2 && !text.ends_with(' ') {
                                    text.push(' ');
                                }
                                x_text += dx;
                            }
                        }
                    }
                }
                tm = if vertical { Matrix([1.0, 0.0, 0.0, 1.0, 0.0, -x_text]) } else { Matrix([1.0, 0.0, 0.0, 1.0, x_text, 0.0]) }.then(&tm);
                // The box: from descent to ascent along the run, where its glyphs are (a TJ that ends
                // by moving back, to place what follows, draws nothing there).
                let (x0, x1) = match ink {
                    Some((a, b)) if b > a + 1e-9 && x_text >= 0.0 => (a, b),
                    _ => (0.0, x_text),
                };
                let (left, right) = across.unwrap_or((-0.5 * ts.size, 0.5 * ts.size));
                let frame = if vertical {
                    Frame::vertical(&trm0, ts.rise, x_text, left, right)
                } else {
                    Frame::new(&trm0, ts.rise, x_text, m.descent * ts.size, m.ascent * ts.size)
                };
                let corners = if vertical {
                    [trm0.apply(left, ts.rise - x0), trm0.apply(left, ts.rise - x1), trm0.apply(right, ts.rise - x0), trm0.apply(right, ts.rise - x1)]
                } else {
                    [
                        trm0.apply(x0, ts.rise + m.descent * ts.size),
                        trm0.apply(x1, ts.rise + m.descent * ts.size),
                        trm0.apply(x0, ts.rise + m.ascent * ts.size),
                        trm0.apply(x1, ts.rise + m.ascent * ts.size),
                    ]
                };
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
                    extra_ops: Vec::new(),
                    advance: x_text,
                    vertical,
                    tm: tm_start,
                    state: ts.clone(),
                    tlm,
                    bt_op: at_bt.0,
                    bt_state: at_bt.1.clone(),
                    text,
                    rect,
                    frame,
                    baseline: start.1,
                    start_x: start.0,
                    bt,
                    font: name,
                    base_font: m.base_font.clone(),
                    face: ts.face.clone(),
                    size: if size_user > 0.0 { size_user } else { ts.size },
                    bold: m.bold,
                    italic: m.italic,
                    decodable,
                    scope: marked.last().copied().flatten(),
                    quad: [[corners[0].0, corners[0].1], [corners[1].0, corners[1].1], [corners[2].0, corners[2].1]],
                    invisible: matches!(ts.render_mode, 3 | 7),
                });
            }
            _ => {}
        }
    }
    carry.ts = ts;
    carry.stack = stack;
    carry.marked = marked;
    out
}

/// The lines of text on a page (0-based), in content order.
///
/// Kept (on this thread, [`crate::memo`]) while the objects the page's lines were read from are
/// unchanged: asking again for the lines of a page that wasn't edited costs a copy, not a reading
/// of its content.
pub fn text_lines(doc: &Document, page: usize) -> Result<Vec<TextLine>, EditError> {
    crate::memo::kept(&crate::memo::LINES, doc, page, || read_text_lines(doc, page))
}

fn read_text_lines(doc: &Document, page: usize) -> Result<Vec<TextLine>, EditError> {
    let p = page_dict(doc, page)?;
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let fonts_res = font_resources(doc, &res);
    let mut cache = HashMap::new();
    let mut lines: Vec<TextLine> = Vec::new();
    let mut carry = Carry::new();
    carry.blocks = Rc::new(structure::mcid_blocks(doc, &p.dict));
    // The streams are one stream in pieces (§7.8.2), split between any two tokens: parse them
    // joined, so an operator whose operands end one piece still has them.
    let pieces = Pieces::join(&content_streams(doc, &p.dict).into_iter().map(|(_, d)| d).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let mut shown = interpret(doc, &ops, &fonts_res, &mut cache, &mut carry, None, true);
    // Text a later picture or filled shape paints over is hidden, as invisible text is (see `crate::scan::covered`).
    let covered = crate::scan::covered_runs(doc, page, &ops, &shown.iter().map(|s| (s.op, s.quad, s.invisible)).collect::<Vec<_>>());
    shown.iter_mut().zip(covered).for_each(|(s, c)| s.invisible |= c);
    let mut last: Option<(usize, usize, Frame, f64)> = None; // (piece, bt, previous run's frame, size)
    for s in shown {
        // A line belongs to one stream piece. Within it, PDF producers often put every word
        // in its own BT/ET: geometry and text state, not object boundaries, define a line.
        let si = ops.get(s.op).map_or(0, |op| pieces.pieces_of(op).0);
        // Runs continue a line when they sit on its baseline, measured in the line's own frame
        // (rotated, mirrored and sheared text have no page-space baseline). Producers often put
        // every word in its own BT/ET: a run of another text object joins when its transforms and
        // spacing match (`compatible_word`) and it is close.
        let run_gap = last.and_then(|(piece, bt, prev, size)| {
            let gap = geometry::continues(&prev, &s.frame, size)?;
            let same_object = bt == s.bt;
            (piece == si && (same_object || (gap < size * 1.5 && lines.last().is_some_and(|l| compatible_word(l, &s))))).then_some(gap)
        });
        // Recognised words each have their own size (their box's height): a line of them joins
        // when the sizes are close.
        let tolerance = |l: &TextLine| if l.invisible && s.invisible { l.size * 0.15 } else { 0.01 };
        let joins = run_gap.is_some()
            && lines.last().is_some_and(|l| l.scope == s.scope && l.invisible == s.invisible)
            && (s.text.trim().is_empty() || lines.last().is_some_and(|l| same_font(l, &s.font, s.face.as_deref())))
            && (s.text.trim().is_empty()
                || lines.last().is_some_and(|l| {
                    (s.size - l.size).abs() < tolerance(l) && s.bold == l.bold && s.italic == l.italic && fill_color(&s.state.fill) == l.color
                }));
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
            l.ops.extend(s.extra_ops.iter().copied());
            l.words.push(ShownWord::of(&s));
            l.decodable &= s.decodable;
            // Spaces may use a separate subset font; they do not change the visible style.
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
                vertical: s.vertical,
                face: s.face.clone(),
                angle: s.frame.angle(),
                advance_axis: s.frame.along,
                up_axis: s.frame.up,
                length: s.frame.length(),
                height: s.frame.height(),
                scanned: false,
                invisible: s.invisible,
                words: vec![ShownWord::of(&s)],
                stream: si,
                scope: s.scope,
                ops: std::iter::once(s.op).chain(s.extra_ops.iter().copied()).collect(),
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
/// its own, often in its own text object), right-to-left text put in logical order (content
/// streams draw it in visual order; the editor works in typing order), and characters fonts
/// stand in for (presentation forms, radicals) read as what they stand for.
fn finish_lines(lines: Vec<TextLine>) -> Vec<TextLine> {
    let mut lines = join_vertical_runs(join_rtl_runs(lines));
    for l in &mut lines {
        l.sync_geometry();
        if l.text.chars().any(crate::bidi::is_rtl) {
            let visual = crate::bidi::arabic_shared_forms(&l.text);
            l.rtl = crate::bidi::rtl_base(&visual);
            l.text = crate::bidi::to_logical(&visual);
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
        // Lines in a font written vertically are vertical already.
        !l.vertical && (1..=2).contains(&n) && t.chars().all(vertical_char) && l.rect[2] - l.rect[0] < size * 1.6 * n as f64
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
    // Vertical lines side by side are columns, not runs of one line; runs of two tagged blocks
    // (table cells, say) are two lines, and their words are not run together.
    let same_style = |a: &TextLine, b: &TextLine| {
        !a.vertical
            && !b.vertical
            && a.stream == b.stream
            && a.scope == b.scope
            && (a.size - b.size).abs() < a.size.max(1.0) * 0.05
            && a.color == b.color
    };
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

/// Joining independent text objects is safe only when they use the same text and graphics
/// transforms and spacing. In particular, a nearby rotated label isn't part of this line.
fn compatible_word(line: &TextLine, shown: &Shown) -> bool {
    let same = |a: &[f64], b: &[f64]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6);
    let (a, b) = (&line.origin.state, TextState::of(&shown.state));
    line.scope == shown.scope
        && same(&line.origin.tm[..4], &shown.tm.0[..4])
        && same(&line.origin.ctm, &shown.state.ctm.0)
        && same(&[a.char_spacing, a.word_spacing, a.scale, a.rise], &[b.char_spacing, b.word_spacing, b.scale, b.rise])
        && a.fill.len() == b.fill.len()
        && a.fill.iter().zip(&b.fill).all(|(a, b)| a.op == b.op && a.operands == b.operands)
}

/// The line `s` continues, or a new one: `last` is the previous run of the same stream
/// (`bt`, its frame, size).
fn add_shown(lines: &mut Vec<TextLine>, last: &mut Option<(usize, Frame, f64)>, s: Shown, stream: usize) {
    // `last`: (bt, the previous run's frame, size); runs join in the line's own frame, and runs of
    // another text object only when compatible and close (see `text_lines`).
    let run_gap = last.and_then(|(bt, prev, size)| {
        let gap = geometry::continues(&prev, &s.frame, size)?;
        (bt == s.bt || (gap < size * 1.5 && lines.last().is_some_and(|l| compatible_word(l, &s)))).then_some(gap)
    });
    let joins = run_gap.is_some()
        && lines.last().is_some_and(|l| l.scope == s.scope)
        && (s.text.trim().is_empty() || lines.last().is_some_and(|l| same_font(l, &s.font, s.face.as_deref())))
        && (s.text.trim().is_empty()
            || lines
                .last()
                .is_some_and(|l| (s.size - l.size).abs() < 0.01 && s.bold == l.bold && s.italic == l.italic && fill_color(&s.state.fill) == l.color));
    if joins && let Some(l) = lines.last_mut() {
        let gap = run_gap.unwrap_or(0.0);
        l.origin.frame.absorb(&s.frame);
        if gap > l.size * 0.2 && !l.text.ends_with(' ') && !s.text.starts_with(' ') {
            l.text.push(' ');
        }
        l.text.push_str(&s.text);
        l.rect = [l.rect[0].min(s.rect[0]), l.rect[1].min(s.rect[1]), l.rect[2].max(s.rect[2]), l.rect[3].max(s.rect[3])];
        l.ops.push(s.op);
        l.ops.extend(s.extra_ops.iter().copied());
        l.words.push(ShownWord::of(&s));
        l.decodable &= s.decodable;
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
            vertical: s.vertical,
            face: s.face.clone(),
            angle: s.frame.angle(),
            advance_axis: s.frame.along,
            up_axis: s.frame.up,
            length: s.frame.length(),
            height: s.frame.height(),
            scanned: false,
            invisible: s.invisible,
            words: vec![ShownWord::of(&s)],
            stream,
            scope: s.scope,
            ops: std::iter::once(s.op).chain(s.extra_ops.iter().copied()).collect(),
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
        let fonts_res = font_resources(w.doc, resources);
        let mut cache = HashMap::new();
        let mut invoked = Vec::new();
        let shown = interpret(w.doc, ops, &fonts_res, &mut cache, carry, Some(&mut invoked), true);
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
        let mut carry = Carry { ts: Ts { ctm: form.ctm, ..ts }, stack: Vec::new(), marked: Vec::new(), blocks: Rc::default() };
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

/// Text → the runs that show it: each run's font resource name and the bytes shown in that font.
type Encoder = Box<dyn Fn(&str) -> Option<Vec<(String, Vec<u8>)>>>;

/// The bytes that show `text` in `m`: as [`Metrics::encode`], else character by character with
/// what a PDF's ToUnicode may name instead of a character: an isolated Arabic form's letter (fonts
/// map the letter's nominal glyph to the letter itself), a form drawn by the same glyph, or a
/// radical standing for an ideograph.
fn own_encode(m: &Metrics, text: &str) -> Option<Vec<u8>> {
    if let Some(bytes) = m.encode(text) {
        return Some(bytes);
    }
    let single = |c: char| {
        let mut buf = [0u8; 4];
        m.encode(c.encode_utf8(&mut buf)).or_else(|| m.learned(c).map(<[u8]>::to_vec)).or_else(|| {
            let mut others = crate::bidi::isolated_letter(c).into_iter().chain(crate::bidi::same_glyph(c)).chain(crate::bidi::stand_ins_for(c));
            others.find_map(|other| m.encode(other.encode_utf8(&mut [0u8; 4])))
        })
    };
    // A subset may have a letter only inside a ligature glyph ("fi" in "figures"): such letters
    // are shown with that glyph, as the page shows them.
    if let Some(all) = text.chars().map(single).collect::<Option<Vec<_>>>() {
        return Some(all.concat());
    }
    let ligatures = m.ligatures();
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let lig = ligatures.iter().find(|(t, _)| rest.starts_with(t.as_str()) && t.chars().any(|l| single(l).is_none()));
        if let Some((t, bytes)) = lig {
            out.extend_from_slice(bytes);
            rest = rest.get(t.len()..).unwrap_or_default();
            continue;
        }
        out.extend(single(c)?);
        rest = rest.get(c.len_utf8()..).unwrap_or_default();
    }
    Some(out)
}

/// A standard font's width for `s` (its metrics, WinAnsi).
pub(crate) fn standard_width(family: crate::added::Family, bold: bool, s: &str, size: f64) -> f64 {
    pdfcraft_fonts::pdf::standard_text_width(family.base_font(bold, false), s, size)
}

/// Ideographs, kana and hangul: each is a word of its own for font fallback, since East Asian
/// text has no spaces and its characters sit together fine in two typefaces.
fn standalone(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3134F)
}

/// Text split for showing: runs in the line's own font (`true`) or in the fallback (`false`).
/// Whole words stay together: a word goes to the fallback when its own font lacks any of its
/// characters (an embedded subset usually holds only the glyphs the document used), so a word
/// never mixes two typefaces. Spaces take the line's font when it has one, even a subset without
/// a space glyph (they are then drawn as a move, see [`source_show`]).
fn font_runs(text: &str, own: Option<&Metrics>) -> Vec<(bool, String)> {
    let mut runs: Vec<(bool, String)> = Vec::new();
    let mut push = |own_font: bool, piece: &str| match runs.last_mut() {
        Some((f, t)) if *f == own_font => t.push_str(piece),
        _ => runs.push((own_font, piece.to_string())),
    };
    let fits = |piece: &str| own.is_some_and(|m| source_encodes(m, piece));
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

/// The `/Name` of the Type 3 fonts generated for Japanese text.
const JAPANESE_FONT_NAME: &str = "PCJapanese";
/// The `/Name` of the Type 3 fonts generated for Hebrew text.
const HEBREW_FONT_NAME: &str = "PCHebrew";

/// Whether `font` is one of those generated fonts (Japanese or Hebrew): a replacement longer than
/// one of them is split across several, which read back as one line (see [`same_font`]).
fn is_type3_fallback(font: &Dict) -> bool {
    font.name(b"Subtype") == Some(b"Type3")
        && font.name(b"Name").is_some_and(|n| n == JAPANESE_FONT_NAME.as_bytes() || n == HEBREW_FONT_NAME.as_bytes())
}

/// Whether a run shown in `font` (a resource name, and the Japanese or Hebrew fallback face it subsets, if
/// any) continues `line`: the same font resource, or another subset of the same face.
fn same_font(line: &TextLine, font: &[u8], face: Option<&str>) -> bool {
    line.font.as_bytes() == font || (line.face.is_some() && line.face.as_deref() == face)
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

/// The generated fonts for one replacement: one per run of at most `max_glyphs` unique characters,
/// in order of first appearance.
#[derive(Clone)]
pub(crate) struct Type3Fallback {
    /// The family its glyphs come from ("Shippori Mincho", "Calibri").
    pub(crate) family: String,
    /// What the edit reports as substituted ("Shippori Mincho Type3", "Calibri (installed)").
    pub(crate) label: String,
    /// The fonts' resource names in order; the first is `PCJp` (`PCHe` for Hebrew text).
    pub(crate) names: Vec<String>,
    /// Every unique character with its advance (em), in order of first appearance.
    pub(crate) widths: Vec<(char, f64)>,
    /// Where each character is shown: the index of its font in `names`, and its code there.
    pub(crate) codes: HashMap<char, (usize, u8)>,
}

/// One glyph of a generated font: its code there, its character, its glyph procedure and advance.
struct Type3Glyph {
    code: u8,
    ch: char,
    path: Vec<u8>,
    width: f64,
}

fn pdf_num(v: f64) -> String {
    if v.fract() == 0.0 { format!("{v:.0}") } else { format!("{v:.4}").trim_end_matches('0').trim_end_matches('.').to_string() }
}

fn type3_path(face: &CraftFont, ch: char) -> Result<(Vec<u8>, f64), EditError> {
    let glyph = japanese_glyph_from(face, ch).map_err(|e| match e {
        GlyphError::NoFont => no_japanese_font(),
        GlyphError::Missing => EditError::Invalid(format!("the {} fallback font has no glyph for U+{:04X}", face.family, ch as u32)),
        GlyphError::TooComplex => EditError::Invalid(format!("the {} fallback glyph U+{:04X} is too complex", face.family, ch as u32)),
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

/// This build has no Hebrew face to draw replacement text with.
fn no_hebrew_font() -> EditError {
    EditError::Invalid(
        "this text needs PdfCraft's Hebrew fallback font (Noto Sans Hebrew), which this build doesn't include \
         (to build it in, set CRAFT_FONTS_DIR to a craft-fonts checkout that has it)"
            .into(),
    )
}

/// The faces a Type 3 replacement may draw `text` with, best first. Text with Hebrew takes the
/// Hebrew face first (its Latin and digits too, so a line keeps one look), then the Japanese
/// faces for anything it lacks; other text takes the Japanese faces, as before.
fn type3_faces(text: &str, family: crate::added::Family, bold: bool) -> Result<(Vec<&'static CraftFont>, bool), EditError> {
    let japanese = pdfcraft_fonts::document_japanese_fonts_for_style(family == crate::added::Family::Times, bold);
    if !text.chars().any(crate::bidi::is_hebrew) {
        return Ok((japanese, false));
    }
    // Points are drawn on their letter with the font's positioning, which a one-glyph-per-
    // character Type 3 font can't do; refuse rather than print them beside the letter.
    if text.chars().any(crate::bidi::is_hebrew_mark) {
        return Err(EditError::Invalid("Hebrew points (niqqud) can't be written into a PDF yet; type the text without them".into()));
    }
    let hebrew = pdfcraft_fonts::document_hebrew_font(bold).ok_or_else(no_hebrew_font)?;
    Ok((std::iter::once(hebrew).chain(japanese).collect(), true))
}

fn type3_font(
    doc: &mut Document,
    fonts_res: &mut Dict,
    text: &str,
    family: crate::added::Family,
    bold: bool,
    max_glyphs: usize,
) -> Result<Type3Fallback, EditError> {
    // An embedded TrueType subset of the bundled face where one can be built (crate::fallback).
    if let Some(embedded) = crate::fallback::craft_subset(doc, fonts_res, text, family == crate::added::Family::Times, bold, max_glyphs)? {
        return Ok(embedded);
    }
    let (faces, hebrew) = type3_faces(text, family, bold)?;
    // Each unique character once, in order of first appearance.
    let mut chars = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for ch in text.chars() {
        if seen.insert(ch) {
            chars.push(ch);
        }
    }
    if chars.is_empty() {
        return Err(EditError::Invalid("replacement text is empty".into()));
    }
    // The faces differ in coverage (e.g. of Cyrillic), so use the best face that has every
    // character. When none has them all, the best face reports the character it lacks. Hebrew
    // text keeps the Hebrew face and takes each character it lacks from the next face that has it.
    let face = if hebrew { faces.first().copied() } else { fallback_face(&faces, &chars, |face, ch| japanese_glyph_from(face, ch).is_ok()) }
        .ok_or_else(no_japanese_font)?;
    let others: &[&CraftFont] = if hebrew { faces.get(1..).unwrap_or_default() } else { &[] };
    // Every outline is read before the document is touched, so a character that fails leaves it
    // as it was. Each font takes the next `per_font` characters; codes restart at 1 in each.
    let per_font = max_glyphs.clamp(1, MAX_TYPE3_GLYPHS);
    let mut glyphs = Vec::with_capacity(chars.len());
    for (i, ch) in chars.into_iter().enumerate() {
        // Hebrew text: the first face with the glyph, else the Hebrew face's error.
        let (path, width) = others.iter().fold(type3_path(face, ch), |found, f| found.or_else(|e| type3_path(f, ch).map_err(|_| e)))?;
        let code = u8::try_from((i % per_font).saturating_add(1))
            .map_err(|_| EditError::Invalid("replacement text has too many unique characters".into()))?;
        glyphs.push(Type3Glyph { code, ch, path, width });
    }
    let mut codes = HashMap::with_capacity(glyphs.len());
    let mut widths = Vec::with_capacity(glyphs.len());
    let mut names = Vec::new();
    let mut glyphs = glyphs.into_iter();
    loop {
        let group: Vec<Type3Glyph> = glyphs.by_ref().take(per_font).collect();
        if group.is_empty() {
            break;
        }
        for glyph in &group {
            codes.insert(glyph.ch, (names.len(), glyph.code));
            widths.push((glyph.ch, glyph.width));
        }
        names.push(add_type3_font(doc, fonts_res, face, hebrew, group));
    }
    Ok(Type3Fallback { family: face.family.to_string(), label: format!("{} Type3", face.family), names, widths, codes })
}

/// Adds one generated font whose codes 1 to `glyphs.len()` show `glyphs`, and returns its resource
/// name (`PCJp`, then `PCJp1`, ...; `PCHe`, ... for Hebrew text). Nothing here can fail: the
/// outlines were read already.
fn add_type3_font(doc: &mut Document, fonts_res: &mut Dict, face: &CraftFont, hebrew: bool, glyphs: Vec<Type3Glyph>) -> String {
    let last_char = glyphs.len();
    let mut charprocs = Dict::new();
    let mut widths = Vec::with_capacity(last_char);
    let mut differences = vec![Object::Int(1)];
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CMapType 2 def\n1 begincodespacerange\n<01> <FF>\nendcodespacerange\n",
    );
    cmap.push_str(&format!("{last_char} beginbfchar\n"));
    for glyph in glyphs {
        let glyph_name = format!("g{:02X}", glyph.code);
        let mut pd = Dict::new();
        pd.set(b"Length".to_vec(), glyph.path.len() as i64);
        let proc_ref = doc.add(Object::Stream(Stream::from_raw(pd, glyph.path)));
        charprocs.set(glyph_name.as_bytes().to_vec(), Object::Ref(proc_ref));
        differences.push(Object::name(&glyph_name));
        widths.push(Object::Real((glyph.width * 1000.0).round()));
        cmap.push_str(&format!("<{:02X}> <{}>\n", glyph.code, unicode_hex(glyph.ch)));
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
    font.set(b"Name".to_vec(), Object::name(if hebrew { HEBREW_FONT_NAME } else { JAPANESE_FONT_NAME }));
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
    font.set(b"LastChar".to_vec(), Object::Int(last_char as i64));
    font.set(b"Widths".to_vec(), Object::Array(widths));
    font.set(b"Encoding".to_vec(), Object::Dict(encoding));
    font.set(b"CharProcs".to_vec(), Object::Dict(charprocs));
    font.set(b"ToUnicode".to_vec(), Object::Ref(cmap_ref));
    let prefix = if hebrew { "PCHe" } else { "PCJp" };
    let mut name = String::from(prefix);
    let mut suffix = 0usize;
    while fonts_res.contains(name.as_bytes()) {
        suffix = suffix.saturating_add(1);
        name = format!("{prefix}{suffix}");
    }
    fonts_res.set(name.as_bytes().to_vec(), Object::Dict(font));
    name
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
    // Points are drawn on their letter with the font's positioning, which a one-glyph-per-
    // character Type 3 font can't do; refuse rather than print them beside the letter.
    if text.chars().any(crate::bidi::is_hebrew_mark) {
        return Err(EditError::Invalid("Hebrew points (niqqud) can't be written into a PDF yet; type the text without them".into()));
    }
    // An embedded TrueType subset of the face where one can be built (crate::fallback).
    if let Some(embedded) = crate::fallback::embedded_subset(doc, fonts_res, face, text, original)? {
        return Ok(embedded);
    }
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
    let mut codes = HashMap::with_capacity(chars.len());
    let mut advances = Vec::with_capacity(chars.len());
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
        codes.insert(*ch, (0, code));
        advances.push((*ch, g.advance));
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
    font.set(b"LastChar".to_vec(), Object::Int(advances.len() as i64));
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
    Ok(Type3Fallback { family: face.family.clone(), label: format!("{} ({source})", face.family), names: vec![name], widths: advances, codes })
}

/// The runs that show `text` in the fallback: consecutive characters in one font form one run, so
/// a font is switched only where the text moves to another font. `None` if a character has no code.
pub(crate) fn type3_encode(fallback: &Type3Fallback, text: &str) -> Option<Vec<(String, Vec<u8>)>> {
    let mut runs: Vec<(usize, Vec<u8>)> = Vec::new();
    for ch in text.chars() {
        let (font, code) = *fallback.codes.get(&ch)?;
        match runs.last_mut() {
            Some((last, bytes)) if *last == font => bytes.push(code),
            _ => runs.push((font, vec![code])),
        }
    }
    runs.into_iter().map(|(font, bytes)| Some((fallback.names.get(font)?.clone(), bytes))).collect()
}

/// A subset may contain all the letters but no space glyph: producers use another subset
/// or a positioning operator for spaces. Do the same instead of substituting the whole font.
fn source_encodes(metrics: &Metrics, text: &str) -> bool {
    text.split(' ').all(|word| own_encode(metrics, word).is_some())
}

fn source_space(doc: &Document, fonts: &Dict, metrics: &Metrics) -> f64 {
    let width = |m: &Metrics| m.encode(" ").map(|b| m.codes(&b).iter().map(|(c, _)| m.width(*c)).sum::<f64>());
    if let Some(w) = width(metrics) {
        return w;
    }
    let family = metrics.base_font.rsplit('+').next().unwrap_or(&metrics.base_font);
    for (_, font) in fonts.iter() {
        if let Some(dict) = doc.resolve(font).as_dict() {
            let m = Metrics::shared(doc, dict);
            if m.base_font.rsplit('+').next() == Some(family)
                && let Some(w) = width(&m)
            {
                return w;
            }
        }
    }
    0.33
}

fn source_width(metrics: &Metrics, text: &str, size: f64, space: f64, char_spacing: f64, word_spacing: f64) -> f64 {
    if let Some(bytes) = own_encode(metrics, text) {
        // PDF word spacing applies only to single-byte code 32, even for a Unicode space.
        return metrics
            .codes(&bytes)
            .iter()
            .map(|(c, len)| metrics.width(*c) * size + char_spacing + if metrics.is_space(*c, *len) { word_spacing } else { 0.0 })
            .sum();
    }
    let words: f64 = text
        .split(' ')
        .filter_map(|w| own_encode(metrics, w))
        .map(|b| metrics.codes(&b).iter().map(|(c, _)| metrics.width(*c) * size + char_spacing).sum::<f64>())
        .sum();
    words + text.matches(' ').count() as f64 * (space * size + char_spacing + word_spacing)
}

fn source_show(metrics: &Metrics, text: &str, size: f64, space: f64, char_spacing: f64, word_spacing: f64) -> Result<Vec<Op>, EditError> {
    // A space the font draws only inside `/ActualText ( )` spans (it has no meaning of its own) is
    // written the same way, so that the new words read apart as the page's do.
    let span_space = metrics.encode(" ").is_none().then(|| metrics.learned(' ')).flatten();
    if span_space.is_none()
        && let Some(bytes) = own_encode(metrics, text)
    {
        return Ok(vec![Op::new("Tj", vec![Object::String(PdfString::literal(bytes))])]);
    }
    let adjustment = -1000.0 * (space + (char_spacing + word_spacing) / size);
    if !adjustment.is_finite() {
        return Err(EditError::Invalid("the source font's space advance is invalid".into()));
    }
    let mut out = Vec::new();
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 {
            match span_space {
                Some(glyph) => {
                    let mut properties = Dict::new();
                    properties.set(b"ActualText".to_vec(), Object::String(PdfString::text(" ")));
                    out.push(Op::new("BDC", vec![Object::name("Span"), Object::Dict(properties)]));
                    out.push(Op::new("Tj", vec![Object::String(PdfString::literal(glyph.to_vec()))]));
                    // Its own advance: `source_width` measures the line with it.
                    out.push(Op::new("EMC", vec![]));
                }
                None => out.push(Op::new("TJ", vec![Object::Array(vec![pdfcraft_content::num(adjustment)])])),
            }
        }
        if !word.is_empty() {
            let bytes = own_encode(metrics, word).ok_or_else(|| EditError::Invalid("the source font cannot show the replacement text".into()))?;
            out.push(Op::new("Tj", vec![Object::String(PdfString::literal(bytes))]));
        }
    }
    Ok(out)
}

/// The code font resource `font` draws a space with inside `/ActualText ( )` spans, when the page
/// draws its spaces that way (a subset whose space glyph has no meaning of its own).
pub(crate) fn actual_text_space(ops: &[Op], font: &[u8]) -> Option<Vec<u8>> {
    let mut current: Option<&[u8]> = None;
    let mut in_space = false;
    for op in ops.iter().take(500_000) {
        match op.op.as_slice() {
            b"Tf" => current = op.operands.first().and_then(Object::as_name),
            b"BDC" => {
                in_space = op
                    .operands
                    .get(1)
                    .and_then(Object::as_dict)
                    .and_then(|d| d.get(b"ActualText"))
                    .and_then(Object::as_string)
                    .is_some_and(|t| t.to_text() == " ")
            }
            b"EMC" => in_space = false,
            b"Tj" if in_space && current == Some(font) => {
                return op.operands.first().and_then(Object::as_string).map(|t| t.bytes.clone()).filter(|b| (1..=4).contains(&b.len()));
            }
            _ => {}
        }
    }
    None
}

/// Teaches `m` (font resource `font`) the space the page draws inside `/ActualText` spans, when
/// its own mapping has none ([`actual_text_space`]).
pub(crate) fn learn_span_space(m: &mut Metrics, ops: &[Op], font: &[u8]) {
    if m.encode(" ").is_none()
        && let Some(glyph) = actual_text_space(ops, font)
    {
        m.learn(' ', glyph);
    }
}

/// Replace the text of line `line` (an index into [`text_lines`]) on `page` with `text`.
pub fn replace_line(doc: &mut Document, page: usize, line: usize, text: &str) -> Result<LineEdit, EditError> {
    replace_line_with_limit(doc, page, line, text, MAX_TYPE3_GLYPHS)
}

/// [`replace_line`] with the most unique characters one generated font may hold (tests lower it).
pub(crate) fn replace_line_with_limit(doc: &mut Document, page: usize, line: usize, text: &str, max_glyphs: usize) -> Result<LineEdit, EditError> {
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
    // A line with other runs after it on its row (the rest of a sentence drawn by operators placed
    // one after another) may grow only to where the next one starts; past that, the runs after it
    // move along, each drawn as it was.
    let blocks = group_blocks(&lines);
    let row_after = blocks.iter().find(|b| b.rows.iter().any(|r| r.last() != Some(&line) && r.contains(&line)));
    if let Some(b) = row_after {
        let crop = page_dict(doc, page)?.crop(doc);
        if let Some(limit) = line_limit(&lines, b, line, crop) {
            if let Some(edit) = patched_line(doc, page, &lines, line, &text, Some(limit))? {
                return Ok(edit);
            }
            if let Some(edit) = swapped_runs(doc, page, &lines, b, &[(line, text.clone(), limit)], crop)? {
                return Ok(edit);
            }
        }
    } else if let Some(edit) = patched_line(doc, page, &lines, line, &text, None)? {
        return Ok(edit);
    }
    if has_emoji(&text) {
        return Err(emoji_refused());
    }
    // A vertical line is rewritten as the paragraph it is, a character at a time down its column.
    if target.vertical
        && let Some(block) = group_blocks(&lines).iter().position(|b| b.lines.contains(&line))
    {
        return rewrite_block(doc, page, block, Some(&text), &BlockStyle::default());
    }
    // Typed in logical order; drawn left to right (right-to-left runs reversed, Arabic letters
    // joined), and read back in logical order.
    let shown = crate::bidi::display(&text);
    let p = page_dict(doc, page)?;
    let mut res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let mut fonts_res = font_resources(doc, &res);
    let streams = content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let first = target.ops.first().copied().filter(|i| *i < ops.len()).ok_or_else(|| EditError::Invalid("the page's content changed".into()))?;
    // The line's own font, when it can show every character (spaces may be drawn as moves).
    let font = fonts_res.get(target.font.as_bytes()).and_then(|f| doc.resolve(f).as_dict().cloned()).map(|d| {
        let mut m = Metrics::from_dict(doc, &d);
        learn_span_space(&mut m, &ops, target.font.as_bytes());
        m
    });
    let reused = font.as_ref().filter(|m| source_encodes(m, &shown));
    // Words the line's font can't show go to a fallback; the rest keep the font.
    let runs = font_runs(&shown, font.as_ref());
    let mixed = reused.is_none() && runs.iter().any(|(own, _)| *own) && runs.iter().any(|(own, _)| !own);
    let fallback_for = if mixed { fallback_text(&runs) } else { shown.clone() };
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
    let (char_spacing, word_spacing) = (target.origin.state.char_spacing, target.origin.state.word_spacing);
    let space = font.as_ref().map_or(0.33, |m| source_space(doc, &fonts_res, m));
    let mut width = 0.0;
    let after_quote = replacement.len();
    match reused {
        Some(m) => {
            width += source_width(m, &shown, size, space, char_spacing, word_spacing);
            replacement.extend(source_show(m, &shown, size, space, char_spacing, word_spacing)?);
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
                let name = fallback.names.first().cloned().ok_or_else(no_japanese_font)?;
                let widths = fallback.widths.clone();
                fallback_width = Box::new(move |s, at| s.chars().filter_map(|c| widths.iter().find(|x| x.0 == c)).map(|x| x.1 * at).sum());
                (name, Box::new(move |s: &str| type3_encode(&fallback, s)))
            } else if needs_type3(&fallback_for) {
                // Japanese, Hebrew and other text the standard fonts lack: generated Type 3 glyphs.
                let fallback = type3_font(doc, &mut fonts_res, &fallback_for, source_family(&target.base_font), target.bold, max_glyphs)?;
                substituted = Some(fallback.label.clone());
                let name = fallback.names.first().cloned().ok_or_else(no_japanese_font)?;
                let widths = fallback.widths.clone();
                fallback_width = Box::new(move |s, at| s.chars().filter_map(|c| widths.iter().find(|x| x.0 == c)).map(|x| x.1 * at).sum());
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
                let shown_in = substitute_name.clone();
                (substitute_name, Box::new(move |s: &str| Some(vec![(shown_in.clone(), pdfcraft_fonts::win_ansi(s))])))
            };
            let runs = if mixed { runs } else { vec![(false, shown.clone())] };
            // The font the next run is shown in (None until the replacement's first Tf).
            let mut current: Option<String> = None;
            for (own, piece) in &runs {
                match font.as_ref().filter(|_| *own) {
                    Some(m) => {
                        width += source_width(m, piece, size, space, char_spacing, word_spacing);
                        if current.as_deref() != Some(target.font.as_str()) {
                            replacement.push(Op::new("Tf", vec![Object::name(&target.font), pdfcraft_content::num(size)]));
                            current = Some(target.font.clone());
                        }
                        replacement.extend(source_show(m, piece, size, space, char_spacing, word_spacing)?);
                    }
                    None => {
                        width += fallback_width(piece, fallback_size) + piece.chars().count() as f64 * char_spacing;
                        let shown_runs = encode(piece).ok_or_else(|| EditError::Invalid(format!("\"{piece}\" can't be shown by {fallback_name}")))?;
                        for (name, bytes) in shown_runs {
                            if current.as_deref() != Some(name.as_str()) {
                                replacement.push(Op::new("Tf", vec![Object::name(&name), pdfcraft_content::num(fallback_size)]));
                                current = Some(name);
                            }
                            replacement.push(Op::new("Tj", vec![Object::String(PdfString::literal(bytes))]));
                        }
                    }
                }
            }
            if current.as_deref() != Some(target.font.as_str()) {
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
/// end past `limit` (along the line's baseline from where it starts, see [`geometry::Frame`]).
/// Copies of the line drawn over it with the same text (fake bold, a shadow, an outline) are
/// patched the same way; when one of them can't be, nothing is.
fn patched_line(
    doc: &mut Document,
    page: usize,
    lines: &[TextLine],
    index: usize,
    text: &str,
    limit: Option<f64>,
) -> Result<Option<LineEdit>, EditError> {
    patched_runs(doc, page, lines, &[(index, text, limit)], None)
}

/// Runs of a paragraph's rows that move along when the words before them on their row change
/// width ([`swapped_runs`]): the paragraph, and the page's crop box (how far a row may grow).
type Respace<'a> = (&'a TextBlock, [f64; 4]);

/// [`patched_line`] for several lines at once (`(index, new text, limit)`, each a different line):
/// every line is patched from the page as it is, and the edits go in together, so a word moved from
/// one line to another (drawn there in its own fonts) can't change what the others read as. `None`,
/// the document as it was, when one of them can't be patched.
fn patched_runs(
    doc: &mut Document,
    page: usize,
    lines: &[TextLine],
    changes: &[(usize, &str, Option<f64>)],
    respace: Option<Respace>,
) -> Result<Option<LineEdit>, EditError> {
    // Recognised text over a scan is edited by repainting the scan (crate::scan), never patched.
    let mut targets = Vec::with_capacity(changes.len());
    for &(index, text, limit) in changes {
        let Some(target) = lines.get(index).filter(|l| !l.scanned) else { return Ok(None) };
        // Other copies of the line drawn over it (fake bold, a shadow or an outline in another colour
        // or font): each is patched the same way, so they still read and look as one line.
        targets.push((target, line_copies(lines, index), text, limit));
    }
    let p = page_dict(doc, page)?;
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let fonts_res = font_resources(doc, &res);
    let streams = content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let shown = interpret(doc, &ops, &fonts_res, &mut HashMap::new(), &mut Carry::new(), None, false);
    let spacing = spacing::Spacing::observe(&ops, &shown);
    let line_fonts: Vec<Vec<u8>> = shown.iter().filter(|s| targets.iter().any(|t| t.0.ops.contains(&s.op))).map(|s| s.font.clone()).collect();
    let kerning = page_kerning(doc, &fonts_res, line_fonts.clone());
    let cx = patch::Context { spacing: &spacing, kerning: &kerning, push_along: respace.is_some() };
    let page_words = PageWords::of(&ops, &shown);
    // A word its run's font can't show is set in another subset of the same face on the page, else
    // (a word the page shows, moved here from another run) in the fonts the page shows it in, else
    // in the document's typeface installed here or its look-alike; the rest of the line stays.
    let before = doc.clone();
    let mut fonts_out = fonts_res.clone();
    let mut substituted: Option<String> = None;
    let outcome = {
        let doc = &mut *doc;
        let mut fallback = |s: &Shown, word: &str| -> Option<patch::WordFont> {
            let (_, m) = s.state.font.as_ref()?;
            // A word moved from another of the lines edited together keeps the fonts it had there.
            if let Some(moved) = page_words.word(s, word, Some(&line_fonts)) {
                return Some(moved);
            }
            let key = pdfcraft_fonts::embedding::face_key(&m.base_font);
            for (name, f) in fonts_res.iter().take(256) {
                let Some(dict) = doc.resolve(f).as_dict().cloned().filter(|_| name.as_slice() != s.font.as_slice()) else { continue };
                let other = Metrics::shared(doc, &dict);
                if pdfcraft_fonts::embedding::face_key(&other.base_font) != key || other.vertical != m.vertical {
                    continue;
                }
                let Some(bytes) = own_encode(&other, word) else { continue };
                let mut at = 0usize;
                let mut glyphs = Vec::new();
                for (code, len) in other.codes(&bytes) {
                    let em = if other.vertical { other.vertical_advance(code) } else { other.width(code) };
                    glyphs.push((bytes.get(at..at + len)?.to_vec(), em));
                    at += len;
                }
                let vertical = other.vertical;
                return Some(patch::WordFont {
                    vertical,
                    name: String::from_utf8_lossy(name).into_owned(),
                    size: s.state.size,
                    glyphs,
                    more: Vec::new(),
                });
            }
            if let Some(moved) = page_words.word(s, word, None) {
                return Some(moved);
            }
            // Colour emoji the page doesn't draw aren't set in an outline fallback (see `has_emoji`).
            if has_emoji(word) {
                return None;
            }
            // A vertical run takes the look-alike's glyphs in a font written vertically too.
            if s.vertical {
                let face = crate::fallback::face_for(&m.base_font, Some(m), m.bold, m.italic, word)?;
                let (name, glyphs) = vertical_fallback(doc, &mut fonts_out, &face, word).ok()?;
                substituted = Some(format!("{} (look-alike)", face.family));
                return Some(patch::WordFont { vertical: true, name, size: s.state.size, glyphs, more: Vec::new() });
            }
            let face = crate::fallback::face_for(&m.base_font, Some(m), m.bold, m.italic, word)?;
            let made = outline_type3(doc, &mut fonts_out, &face, word, Some(m)).ok()?;
            let [name] = made.names.as_slice() else { return None };
            let glyphs =
                word.chars().map(|c| Some((vec![made.codes.get(&c)?.1], made.widths.iter().find(|w| w.0 == c)?.1))).collect::<Option<Vec<_>>>()?;
            substituted = Some(made.label.clone());
            Some(patch::WordFont { vertical: false, name: name.clone(), size: s.state.size, glyphs, more: Vec::new() })
        };
        let mut all = Vec::new();
        for (target, copies, text, limit) in &targets {
            for line in std::iter::once(*target).chain(copies.iter().filter_map(|i| lines.get(*i))) {
                all.push((*target, *limit, line, patch::patch_line(line, text, &ops, &shown, &cx, &mut fallback)));
            }
        }
        all
    };
    let refuse = |doc: &mut Document| {
        *doc = before.clone();
        Ok(None)
    };
    let mut edits: HashMap<usize, Vec<Op>> = HashMap::new();
    // Where each changed line now ends (along its baseline from its start), by its first operator.
    let mut ends: HashMap<usize, f64> = HashMap::new();
    let by_op: HashMap<usize, &Shown> = shown.iter().map(|s| (s.op, s)).collect();
    for (target, limit, line, result) in outcome {
        let (mut line_edits, mut right) = match result {
            Err(_) => return refuse(doc),
            Ok(patch::Patch::Same) => continue,
            Ok(patch::Patch::Ops { edits, right }) => (edits, right),
        };
        // A copy may grow as far past its own end as the line may past its end.
        let limit = limit.map(|l| l - target.origin.frame.u[1] + line.origin.frame.u[1]);
        // A line spaced out to its column's edge (justified with word spaces of its own) takes
        // growth in those spaces, as a typesetter would, and still ends where it did (else at
        // least where it may reach); a line that can't is laid out again.
        let own_end = line.origin.frame.u[1];
        if let Some(r) = right
            && r > own_end + 0.01
            && patch::tighten_gaps(&mut line_edits, line, &ops, &by_op, r - own_end)
        {
            right = Some(own_end);
        }
        if let (Some(limit), Some(r)) = (limit, right)
            && r > limit
        {
            let excess = r - limit + 0.01;
            if !patch::tighten_gaps(&mut line_edits, line, &ops, &by_op, excess) {
                return refuse(doc);
            }
            right = Some(r - excess);
        }
        if std::ptr::eq(target, line)
            && let (Some(r), Some(first)) = (right, line.ops.first())
        {
            ends.insert(*first, r);
        }
        for (op, v) in line_edits {
            if edits.insert(op, v).is_some() {
                // Two copies (or lines) drawn by one operator can't be patched one by one.
                return refuse(doc);
            }
        }
    }
    if edits.is_empty() {
        return Ok(Some(LineEdit { substituted: None }));
    }
    if let Some((b, crop)) = respace {
        let changed: Vec<(usize, &str)> = changes.iter().map(|c| (c.0, c.1)).collect();
        let Some(shifts) = row_shifts(lines, b, crop, &changed, &ends, &ops) else { return refuse(doc) };
        for (li, dx) in shifts {
            let Some(line) = lines.get(li) else { return refuse(doc) };
            for &oi in line.ops.iter().filter(|oi| by_op.contains_key(oi)) {
                let (Some(s), Some(op)) = (by_op.get(&oi), ops.get(oi)) else { return refuse(doc) };
                let d = s.state.size * s.state.scale * s.frame.kx;
                let n = -dx * 1000.0 / d;
                if !n.is_finite() || d.abs() < 1e-9 {
                    return refuse(doc);
                }
                let mut shown_ops = edits.remove(&oi).unwrap_or_else(|| vec![op.clone()]);
                // `'` and `"` move to the next line first; the move goes after that.
                if let Some(first) = shown_ops.first().filter(|o| o.is("'") || o.is("\"")).cloned() {
                    let mut v = Vec::new();
                    if first.is("\"") {
                        v.push(Op::new("Tw", vec![first.operands.first().cloned().unwrap_or(Object::Int(0))]));
                        v.push(Op::new("Tc", vec![first.operands.get(1).cloned().unwrap_or(Object::Int(0))]));
                    }
                    v.push(Op::new("T*", vec![]));
                    v.push(Op::new("Tj", vec![first.operands.last().cloned().unwrap_or(Object::String(PdfString::literal(Vec::new())))]));
                    shown_ops.splice(0..1, v);
                }
                let at = shown_ops.iter().position(|o| !matches!(o.op.as_slice(), b"Tw" | b"Tc" | b"T*")).unwrap_or(shown_ops.len());
                shown_ops.insert(at, Op::new("TJ", vec![Object::Array(vec![Object::Real(n)])]));
                shown_ops.push(Op::new("TJ", vec![Object::Array(vec![Object::Real(-n)])]));
                edits.insert(oi, shown_ops);
            }
        }
    }
    let new_data = splice(&pieces, &ops, |i| match edits.remove(&i) {
        Some(v) => (v, false),
        None => (Vec::new(), true),
    });
    let contents = rewritten_contents(doc, &streams, new_data);
    let mut res = res;
    let fonts_added = fonts_out.len() != fonts_res.len();
    if fonts_added {
        res.set(b"Font".to_vec(), Object::Dict(fonts_out));
    }
    doc.update_dict(p.obj, |d| {
        d.set(b"Contents".to_vec(), contents);
        if fonts_added {
            d.set(b"Resources".to_vec(), Object::Dict(res));
        }
    })?;
    Ok(Some(LineEdit { substituted }))
}

/// Glyphs of a font as code bytes, each with its advance (em).
type CodedGlyphs = Vec<(Vec<u8>, f64)>;

/// `word` drawn with `face` (a look-alike or installed face, subset as its licence allows) in a font
/// written vertically (`Identity-V`, an em down the column a glyph, the face's vertical forms):
/// what a vertical run shows a word its own font lacks with. Its resource name in `fonts` and each
/// glyph's code bytes and advance down the column (em).
fn vertical_fallback(
    doc: &mut Document,
    fonts: &mut Dict,
    face: &pdfcraft_fonts::faces::Face,
    word: &str,
) -> Result<(String, CodedGlyphs), EditError> {
    use pdfcraft_fonts::subset::{Layout, Style, SubsetGlyph, embed_cid_vertical, subset_as};
    let gids = face.vertical_glyphs(word).ok_or_else(|| EditError::Invalid(format!("{} can't set \"{word}\" vertically", face.family)))?;
    let glyphs: Vec<SubsetGlyph> = gids
        .iter()
        .map(|g| face.plan_glyph(*g).map(SubsetGlyph::planned))
        .collect::<Option<_>>()
        .ok_or_else(|| EditError::Invalid(format!("{} lacks a glyph of \"{word}\"", face.family)))?;
    let subset = subset_as(&Style::of(face), Layout::Cid, &glyphs).map_err(|e| EditError::Invalid(e.to_string()))?;
    let texts: Vec<String> = word.chars().map(String::from).collect();
    let (font, _) = embed_cid_vertical(doc, &texts, &subset).map_err(|e| EditError::Invalid(e.to_string()))?;
    let mut name = String::from("PCEdVertical");
    let mut suffix = 0usize;
    while fonts.contains(name.as_bytes()) {
        suffix = suffix.saturating_add(1);
        name = format!("PCEdVertical{suffix}");
    }
    fonts.set(name.as_bytes().to_vec(), Object::Ref(font));
    let codes = (1..=gids.len()).map(|k| Some((u16::try_from(k).ok()?.to_be_bytes().to_vec(), 1.0))).collect::<Option<Vec<_>>>();
    Ok((name, codes.ok_or_else(|| EditError::Invalid("the word is too long".into()))?))
}

/// The words a page shows and the fonts it shows them in: a word moved from one run into another
/// (two words swapped between runs, say) keeps the glyphs it had, in the fonts it was drawn in.
struct PageWords {
    /// Every run's text, joined without separators (a word may span runs).
    text: String,
    /// For each font resource: its metrics, the sizes (user space) the page sets it at, and the
    /// code the page shows each character with.
    fonts: std::collections::BTreeMap<Vec<u8>, PageFont>,
}

/// A font as a page uses it: see [`PageWords::fonts`].
type PageFont = (Rc<Metrics>, Vec<f64>, HashMap<char, Vec<u8>>);

/// The most fonts one moved word is drawn in.
const MAX_WORD_FONTS: usize = 4;

impl PageWords {
    fn of(ops: &[Op], shown: &[Shown]) -> PageWords {
        let mut codes = patch::used_codes(ops, shown);
        let mut fonts = std::collections::BTreeMap::new();
        let mut text = String::new();
        for s in shown {
            if text.len() < 1 << 20 {
                text.push_str(&s.text);
            }
            if let Some((_, m)) = &s.state.font {
                let entry = fonts.entry(s.font.clone()).or_insert_with(|| (m.clone(), Vec::new(), codes.remove(&s.font).unwrap_or_default()));
                if entry.1.len() < 16 && !entry.1.iter().any(|z: &f64| (z - s.size).abs() < 0.01) {
                    entry.1.push(s.size);
                }
            }
        }
        PageWords { text, fonts }
    }

    /// `word` set in the fonts the page shows its characters with, for a run `host` whose font lacks
    /// some: only a word the page shows (so it was moved), in fonts written the same way that the
    /// page sets within half to twice the run's size; each stretch in the font that shows the most
    /// of it, the run's own font first, at the size the page sets that font nearest the run's (a
    /// moved word keeps its size). With `only`, just those fonts and the run's own, at any size
    /// the page sets them (a word moved between the lines edited together, a bullet and its text).
    fn word(&self, host: &Shown, word: &str, only: Option<&[Vec<u8>]>) -> Option<patch::WordFont> {
        if word.is_empty() || !self.text.contains(word) || host.size <= 0.0 {
            return None;
        }
        let (low, high) = if only.is_some() { (0.0, f64::INFINITY) } else { (0.5, 2.0) };
        let size_of = |(_, sizes, _): &PageFont| {
            sizes
                .iter()
                .copied()
                .filter(|z| *z >= host.size * low && *z <= host.size * high)
                .min_by(|a, b| (a - host.size).abs().total_cmp(&(b - host.size).abs()))
        };
        let fits = |f: &PageFont| f.0.vertical == host.vertical && size_of(f).is_some();
        let allowed = |name: &Vec<u8>| only.is_none_or(|only| only.contains(name));
        let chars: Vec<char> = word.chars().collect();
        let mut segments: Vec<patch::WordFont> = Vec::new();
        let mut at = 0usize;
        while at < chars.len() {
            let longest = |codes: &HashMap<char, Vec<u8>>| chars.get(at..).unwrap_or_default().iter().take_while(|c| codes.contains_key(c)).count();
            let own = self.fonts.get(&host.font).filter(|f| fits(f)).map(|f| (&host.font, longest(&f.2)));
            let best =
                self.fonts.iter().filter(|(name, f)| fits(f) && allowed(name)).map(|(name, f)| (name, longest(&f.2))).fold(own, |best, (name, n)| {
                    match best {
                        Some((_, b)) if b >= n => best,
                        _ => Some((name, n)),
                    }
                });
            let (name, n) = best.filter(|(_, n)| *n > 0)?;
            let font = self.fonts.get(name)?;
            let (m, size, codes) = (&font.0, size_of(font)?, &font.2);
            let mut glyphs = Vec::with_capacity(n);
            for c in chars.get(at..at + n)? {
                let bytes = codes.get(c)?.clone();
                let em = m.codes(&bytes).iter().map(|(code, _)| if m.vertical { m.vertical_advance(*code) } else { m.width(*code) }).sum();
                glyphs.push((bytes, em));
            }
            segments.push(patch::WordFont {
                vertical: m.vertical,
                name: String::from_utf8_lossy(name).into_owned(),
                size: host.state.size * size / host.size,
                glyphs,
                more: Vec::new(),
            });
            if segments.len() > MAX_WORD_FONTS {
                return None;
            }
            at += n;
        }
        let mut first = segments.remove(0);
        first.more = segments;
        Some(first)
    }
}

/// Patch several lines of a page, each `(index, new text, limit)` as [`patched_line`] does, all at
/// once ([`patched_runs`]). `None`, the document left as it was, when one of them can't be patched.
fn patched_lines(doc: &mut Document, page: usize, lines: &[TextLine], changes: &[(usize, String, f64)]) -> Result<Option<LineEdit>, EditError> {
    let changes: Vec<(usize, &str, Option<f64>)> = changes.iter().map(|(li, text, limit)| (*li, text.as_str(), Some(*limit))).collect();
    patched_runs(doc, page, lines, &changes, None)
}

/// [`patched_lines`] for `changes` to runs of paragraph `b` (see [`in_place_changes`]) with no
/// limit on how far each may grow, each run of a changed row moved along its baseline so that it
/// starts as far from the run before it as it did ([`row_shifts`]; a TJ adjustment before and after
/// its glyphs, so nothing else moves). `None`, the document as it was, when a row would then end
/// past where its last run may reach, or the paragraph's rows aren't upright left-to-right text.
fn swapped_runs(
    doc: &mut Document,
    page: usize,
    lines: &[TextLine],
    b: &TextBlock,
    changes: &[(usize, String, f64)],
    crop: [f64; 4],
) -> Result<Option<LineEdit>, EditError> {
    // Runs of one row run the same way (turned or mirrored rows too: the moves are along their
    // baseline).
    let plain = |row: &Vec<usize>| {
        let first = row.first().and_then(|i| lines.get(*i));
        row.iter()
            .filter_map(|i| lines.get(*i))
            .all(|l| !l.vertical && !l.rtl && !l.scanned && first.is_some_and(|f| f.origin.frame.parallel(&l.origin.frame)))
            && row.iter().all(|i| *i < lines.len())
    };
    if b.rtl || !b.rows.iter().all(plain) || changes.iter().any(|c| !b.rows.iter().any(|r| r.contains(&c.0))) {
        return Ok(None);
    }
    let unlimited: Vec<(usize, &str, Option<f64>)> = changes.iter().map(|(li, t, _)| (*li, t.as_str(), None)).collect();
    // A row goes on in runs grouped apart from it (pieces of a word that touch, "Ile" "-" "de"):
    // those move along too, or the moved runs would run over them.
    let mut b = b.clone();
    for row in b.rows.iter_mut().filter(|r| changes.iter().any(|c| r.contains(&c.0))) {
        let Some(&first) = row.first() else { continue };
        let Some(f0) = lines.get(first).map(|l| l.origin.frame) else { continue };
        let mut next = row.last().map_or(lines.len(), |l| l + 1);
        while let (Some(prev), Some(l)) = (row.last().and_then(|i| lines.get(*i)), lines.get(next)) {
            let (along, across) = prev.origin.frame.coords(l.origin.frame.origin);
            let gap = along - prev.origin.frame.u[1];
            let size = prev.size.max(l.size).max(1.0);
            if l.vertical || l.rtl || l.scanned || !f0.parallel(&l.origin.frame) || across.abs() > size * 0.2 || gap < -size * 0.2 || gap > size * 1.5
            {
                break;
            }
            row.push(next);
            next += 1;
        }
    }
    patched_runs(doc, page, lines, &unlimited, Some((&b, crop)))
}

/// How far each run of paragraph `b`'s rows that hold a changed run (`changed`: line index and new
/// text; `ends`: where each changed line now ends along its baseline from its start, by its first
/// operator) moves along its baseline so that it starts as far from the run before it as it did.
/// Runs left without text take no room. `None` when a row would end past where its last run may
/// reach.
fn row_shifts(
    lines: &[TextLine],
    b: &TextBlock,
    crop: [f64; 4],
    changed: &[(usize, &str)],
    ends: &HashMap<usize, f64>,
    ops: &[Op],
) -> Option<Vec<(usize, f64)>> {
    let mut shifts = Vec::new();
    for row in b.rows.iter().filter(|r| r.iter().any(|i| changed.iter().any(|c| c.0 == *i))) {
        let f0 = lines.get(*row.first()?)?.origin.frame;
        // Where the run before ended, before and after the edit (along the row's first run), and
        // how far its text position moved (which a run drawn on from it moves along with).
        let mut prev: Option<(f64, f64)> = None;
        let mut carried = 0.0;
        let mut last_run: Option<&TextLine> = None;
        // The row's runs with text: index, where each now starts and ends, and its size.
        let mut placed: Vec<(usize, f64, f64, f64)> = Vec::new();
        let mut old_end = f64::MIN;
        let mut last = *row.first()?;
        for &li in row {
            let l = lines.get(li)?;
            // Runs that go on from the row without being the paragraph's (pieces of a word grouped
            // apart, see `swapped_runs`) move only when the row would otherwise run over them.
            if !b.lines.contains(&li)
                && let Some((old, new)) = prev
                && new - old <= l.size.max(1.0) * 0.15
            {
                break;
            }
            last = li;
            let at = f0.coords(l.origin.frame.origin).0;
            let (os, oe) = (at + l.origin.frame.u[0], at + l.origin.frame.u[1]);
            let text = changed.iter().find(|c| c.0 == li).map_or(l.text.as_str(), |c| c.1);
            let moved_with = if last_run.is_some_and(|p| flows_on(p, l, ops)) { carried } else { 0.0 };
            let end_now = l.ops.first().and_then(|o| ends.get(o)).map_or(oe, |r| at + r);
            last_run = Some(l);
            carried = moved_with + (end_now - oe);
            if text.trim().is_empty() {
                continue;
            }
            let start_now = os + moved_with;
            let start = prev.map_or(start_now, |(old_end, new_end)| new_end + (os - old_end));
            if (start - start_now).abs() > 0.01 {
                shifts.push((li, start - start_now));
            }
            prev = Some((oe, start + (end_now + moved_with - start_now)));
            placed.push((li, start, start + (end_now + moved_with - start_now), l.size));
            old_end = old_end.max(oe);
        }
        // The row ends no further than its last run could reach.
        let (_, end) = prev?;
        let l = lines.get(last)?;
        let reach = f0.coords(l.origin.frame.origin).0 + line_limit(lines, b, last, crop)?;
        if end > reach + 0.5 {
            // A row spread across its column (forced justification: wide gaps between its runs)
            // takes the growth in its gaps and still ends where it did, each gap narrowed alike
            // but none below a space.
            let gaps = placed.len().saturating_sub(1);
            let overflow = end - old_end.min(reach);
            let per = overflow / gaps.max(1) as f64;
            let room = placed.windows(2).all(|w| matches!(w, [a, b] if b.1 - a.2 - per >= a.3.max(b.3) * 0.25));
            if gaps == 0 || !per.is_finite() || !room {
                return None;
            }
            for (k, run) in placed.iter().enumerate().skip(1) {
                shifts.push((run.0, -per * k as f64));
            }
        }
    }
    // A run moved twice (along with a grown run, then into a justified row's gaps) moves by both.
    let mut merged: Vec<(usize, f64)> = Vec::new();
    for (li, d) in shifts {
        match merged.iter_mut().find(|m| m.0 == li) {
            Some(m) => m.1 += d,
            None => merged.push((li, d)),
        }
    }
    Some(merged)
}

/// The pair kerning of fonts `names` (resources in `fonts`): from the embedded program when it
/// kerns, else from the same font installed on this computer (embedded subsets usually drop their
/// kerning tables). Patching uses it only where the page's own spacing agrees with it.
pub(super) fn page_kerning(doc: &Document, fonts: &Dict, names: impl IntoIterator<Item = Vec<u8>>) -> patch::Kerning {
    let mut out: patch::Kerning = HashMap::new();
    let mut tried = std::collections::HashSet::new();
    for name in names {
        if tried.len() >= 32 || !tried.insert(name.clone()) {
            continue;
        }
        let Some(dict) = fonts.get(&name).and_then(|f| doc.resolve(f).as_dict().cloned()) else { continue };
        let m = Metrics::shared(doc, &dict);
        if let Some(k) = pdfcraft_fonts::kerning::CodeKerning::of(doc, &dict, &m) {
            out.insert(name, Box::new(move |a, b| k.pair(&m, a, b)));
            continue;
        }
        let installed = pdfcraft_fonts::faces::face_for_descriptor(&m.base_font, m.weight, m.italic_angle, m.flags, "")
            .filter(|f| f.source == pdfcraft_fonts::faces::Source::Installed || f.is_metric_compatible())
            .and_then(|f| f.kerning());
        if let Some(k) = installed {
            let one = |m: &Metrics, code: u32| {
                let t = m.text_of(code)?;
                let mut chars = t.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => Some(c),
                    _ => None,
                }
            };
            out.insert(name, Box::new(move |a, b| one(&m, a).zip(one(&m, b)).map_or(0.0, |(a, b)| k.chars(a, b))));
        }
    }
    out
}

/// A paragraph token: whether it is a space, its text, the line it comes from (`None` when it
/// spans or joins lines) and its character range in the paragraph's text.
type BlockToken = (bool, String, Option<usize>, usize, usize);

/// A character of a paragraph's text, with the run (line) it comes from and its place in that
/// run's text (`None` for spaces added between runs and rows).
type BlockChar = (char, Option<(usize, usize)>);

/// A paragraph edit that changes words of one line only: that line's index, its new text and how
/// far right it may then reach (the paragraph's right edge; a one-line paragraph may grow to the
/// page's margin). `None` when the change crosses lines (it is then rewrapped).
fn one_line_change(lines: &[TextLine], b: &TextBlock, new: &str, crop: [f64; 4]) -> Option<(usize, String, f64)> {
    let (text, old) = block_tokens(lines, b)?;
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
    let middle: String = new_tokens.get(pre..new_tokens.len() - suf)?.iter().map(|t| t.1.as_str()).collect();
    // Where in the run's own text the change goes.
    let (li, from, to) = match (changed.first(), changed.last()) {
        (Some(f), Some(l)) => {
            let owner = f.2?;
            if changed.iter().any(|t| t.2 != Some(owner)) {
                return None;
            }
            let start = text.get(f.3)?.1?.1;
            let end = text.get(l.4.checked_sub(1)?)?.1?.1 + 1;
            (owner, start, end)
        }
        // Typed between two tokens: at the end of the run before, else the start of the one after.
        _ => {
            let at = pre.checked_sub(1).and_then(|i| old.get(i)).map_or(0, |t| t.4);
            match at.checked_sub(1).and_then(|i| text.get(i)).and_then(|c| c.1) {
                Some((li, ci)) => (li, ci + 1, ci + 1),
                None => {
                    let (li, ci) = text.get(at)?.1?;
                    (li, ci, ci)
                }
            }
        }
    };
    let l = lines.get(li)?;
    let chars: Vec<char> = l.text.chars().collect();
    let line_text = format!("{}{middle}{}", chars.get(..from)?.iter().collect::<String>(), chars.get(to..)?.iter().collect::<String>());
    Some((li, line_text, line_limit(lines, b, li, crop)?))
}

/// A paragraph edit that replaces words in place, each by the word in its place in the new text
/// (two words of different runs swapped, say), every changed word inside one run: each changed
/// run's index, its new text and how far right it may then reach (see [`one_line_change`]).
/// `None` unless the old and new text have their words and spaces in the same places.
fn in_place_changes(lines: &[TextLine], b: &TextBlock, new: &str, crop: [f64; 4], ops: &[Op]) -> Option<Vec<(usize, String, f64)>> {
    let (text, old) = block_tokens(lines, b)?;
    let new_tokens = patch::text_tokens(new);
    if old.len() != new_tokens.len() || old.iter().zip(&new_tokens).any(|(a, n)| a.0 != n.0) {
        return None;
    }
    // Per run: (first character, end, new word), in order.
    let mut per_line: std::collections::BTreeMap<usize, Vec<(usize, usize, String)>> = std::collections::BTreeMap::new();
    for (a, n) in old.iter().zip(&new_tokens) {
        if a.0 || a.1 == n.1 {
            continue;
        }
        let Some(owner) = a.2 else {
            // A word drawn in adjacent runs ("докум" and "." in another font): each run takes as
            // many characters of the new word as it showed (never splitting a letter from its
            // marks), the last one the rest.
            let mut parts: Vec<(usize, usize, usize)> = Vec::new();
            for c in text.get(a.3..a.4)? {
                let (li, ci) = c.1?;
                if let Some((l, _, end)) = parts.last_mut()
                    && *l == li
                    && *end == ci
                {
                    *end = ci + 1;
                } else if parts.iter().any(|p| p.0 == li) {
                    return None;
                } else {
                    parts.push((li, ci, ci + 1));
                }
            }
            let new_chars: Vec<char> = n.1.chars().collect();
            let mut taken = 0usize;
            let count = parts.len();
            for (k, (li, from, to)) in parts.into_iter().enumerate() {
                let mut until = if k + 1 == count { new_chars.len() } else { (taken + (to - from)).min(new_chars.len()) };
                while new_chars
                    .get(until)
                    .is_some_and(|c| rides_on(*c) || until.checked_sub(1).and_then(|p| new_chars.get(p)).is_some_and(|p| joins_emoji(*p, *c)))
                {
                    until += 1;
                }
                let piece: String = new_chars.get(taken..until.max(taken)).unwrap_or_default().iter().collect();
                taken = until.max(taken);
                per_line.entry(li).or_default().push((from, to, piece));
            }
            continue;
        };
        let start = text.get(a.3)?.1?.1;
        let end = text.get(a.4.checked_sub(1)?)?.1?.1 + 1;
        per_line.entry(owner).or_default().push((start, end, n.1.clone()));
    }
    let mut out = Vec::new();
    for (li, words) in per_line {
        let chars: Vec<char> = lines.get(li)?.text.chars().collect();
        let mut line_text = String::new();
        let mut at = 0usize;
        let mut words = words;
        words.sort_by_key(|w| w.0);
        for (from, to, word) in words {
            line_text.extend(chars.get(at..from)?);
            line_text.push_str(&word);
            at = to;
        }
        line_text.extend(chars.get(at..)?);
        // A run the next one on its row flows on from may grow as far as the row may (the next
        // runs move along); one followed by text placed where it is only to its own end.
        let row = b.rows.iter().find(|r| r.contains(&li))?;
        let next = row.iter().skip_while(|i| **i != li).nth(1).and_then(|i| lines.get(*i));
        let limit = match (next, row.last().and_then(|i| lines.get(*i).map(|l| (*i, l)))) {
            (Some(n), Some((last, l))) if flows_on(lines.get(li)?, n, ops) => {
                lines.get(li)?.origin.frame.coords(l.origin.frame.origin).0 + line_limit(lines, b, last, crop)?
            }
            _ => line_limit(lines, b, li, crop)?,
        };
        out.push((li, line_text, limit));
    }
    Some(out)
}

/// Whether `new` has the words of `old` in another order (and no other change).
fn reordered(old: &str, new: &str) -> bool {
    fn sorted(s: &str) -> Vec<&str> {
        let mut w: Vec<&str> = s.split_whitespace().collect();
        w.sort_unstable();
        w
    }
    old.split_whitespace().ne(new.split_whitespace()) && sorted(old) == sorted(new)
}

/// Whether `c` continues the emoji `prev` belongs to (one grapheme cluster: a zero-width joiner
/// and what it joins, a variation selector, a skin tone, a keycap, a flag's second letter or a tag).
pub(crate) fn joins_emoji(prev: char, c: char) -> bool {
    let regional = |x: char| matches!(u32::from(x), 0x1F1E6..=0x1F1FF);
    matches!(u32::from(c), 0x200D | 0xFE0F | 0x20E3 | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F)
        || u32::from(prev) == 0x200D
        || regional(prev) && regional(c)
}

/// Whether `text` holds colour emoji (pictographs, or the joiners, selectors and flags that make
/// their sequences). They are drawn by the page's own emoji fonts (often Type 3 pictures) and can't
/// be set again in an outline fallback without losing their colour and their sequences.
pub(crate) fn has_emoji(text: &str) -> bool {
    text.chars().any(|c| matches!(u32::from(c), 0x1F000..=0x1FAFF | 0x200D | 0xFE0F | 0xE0020..=0xE007F))
}

/// The error for an edit that would set colour emoji again (see [`has_emoji`]).
fn emoji_refused() -> EditError {
    EditError::Invalid(
        "colour emoji can't be set again in an outline font without losing their colour and sequences; change the words around them, or retype them line by line".into(),
    )
}

/// Combining marks (accents, Arabic and Hebrew points, Indic signs, Thai and Lao vowels and tones)
/// that belong with the letter before them.
fn rides_on(c: char) -> bool {
    matches!(
        u32::from(c),
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06ED
            | 0x0900..=0x0903
            | 0x093A..=0x094F
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x0EB1
            | 0x0EB4..=0x0EBC
            | 0x0EC8..=0x0ECD
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE20..=0xFE2F
    )
}

/// Whether run `b` is drawn on from where run `a` ends: the same text object, and no operator
/// placing text between them.
fn flows_on(a: &TextLine, b: &TextLine, ops: &[Op]) -> bool {
    let (Some(&end), Some(&start)) = (a.ops.iter().max(), b.ops.iter().min()) else { return false };
    a.origin.bt_op == b.origin.bt_op
        && start > end
        && ops.get(end + 1..=start).is_some_and(|between| !between.iter().any(|op| patch::positions(op) || op.is("'") || op.is("\"")))
}

/// Paragraph `b`'s text as [`group_blocks`] builds it, each character with the run (line) it
/// comes from and its place in that run's text (`None` for spaces group_blocks adds between runs
/// and rows), and its words and spaces ([`BlockToken`]). `None` when it doesn't read as `b.text`.
fn block_tokens(lines: &[TextLine], b: &TextBlock) -> Option<(Vec<BlockChar>, Vec<BlockToken>)> {
    let mut text: Vec<BlockChar> = Vec::new();
    for (r, row) in b.rows.iter().enumerate() {
        let mut row_chars: Vec<BlockChar> = Vec::new();
        for (k, &li) in row.iter().enumerate() {
            let l = lines.get(li)?;
            if k > 0
                && let Some(prev) = row.get(k - 1).and_then(|p| lines.get(*p))
                && !row_chars.last().is_some_and(|c| c.0.is_whitespace())
                && !l.text.starts_with(char::is_whitespace)
                && l.rect[0] - prev.rect[2] > l.size * 0.12
            {
                row_chars.push((' ', None));
            }
            row_chars.extend(l.text.chars().enumerate().map(|(ci, c)| (c, Some((li, ci)))));
        }
        let first = row_chars.iter().position(|c| !paragraph_separator(c.0)).unwrap_or(row_chars.len());
        let last = row_chars.iter().rposition(|c| !paragraph_separator(c.0)).map_or(first, |l| l + 1);
        let row_chars = row_chars.get(first..last.max(first)).unwrap_or_default();
        if r > 0 {
            if text.last().is_some_and(|c| c.0 == '-') {
                // The word joined across the rows belongs to neither (its characters come from
                // both runs), but each character keeps its place: retyped in place, each row
                // takes its share of the new word and keeps its hyphen.
                text.pop();
            } else {
                text.push((' ', None));
            }
        }
        text.extend_from_slice(row_chars);
    }
    if text.iter().map(|c| c.0).collect::<String>() != b.text {
        return None;
    }
    // Words and spaces with the run they come from (`None` when they span runs or join them).
    let mut old: Vec<BlockToken> = Vec::new();
    for (i, (c, at)) in text.iter().enumerate() {
        let (space, owner) = (c.is_whitespace(), at.map(|a| a.0));
        match old.last_mut() {
            Some(t) if t.0 == space => {
                t.1.push(*c);
                if t.2 != owner {
                    t.2 = None;
                }
                t.4 = i + 1;
            }
            _ => old.push((space, c.to_string(), owner, i, i + 1)),
        }
    }
    Some((text, old))
}

/// How far right run `li` of paragraph `b` may reach after an edit, along its own baseline from
/// where it starts.
fn line_limit(lines: &[TextLine], b: &TextBlock, li: usize, crop: [f64; 4]) -> Option<f64> {
    let l = lines.get(li)?;
    // A run may reach a little past the paragraph's edge (less than a sixth of an em) before the
    // paragraph is rewrapped, a one-line paragraph to the page's margin, and a run with another
    // after it on its row only a little past its own end. Measured along the run's own baseline
    // (it may be turned).
    let lf = l.origin.frame;
    let slack = (l.size * 0.15).max(0.5);
    let last_in_row = b.rows.iter().any(|row| row.last() == Some(&li));
    let limit = if !last_in_row {
        lf.u[1] + slack
    } else if b.rows.len() == 1 {
        lf.u[1].max(lf.u[0] + geometry::room_to_grow(&lf, false, [0.0, 0.0], crop)) + slack
    } else {
        let mut pf = lines.get(*b.lines.first()?)?.origin.frame;
        for m in b.lines.iter().skip(1).filter_map(|i| lines.get(*i)) {
            pf.absorb(&m.origin.frame);
        }
        let edge = lf.coords(pf.point(pf.u[1], 0.0)).0;
        edge.max(lf.u[1]) + slack
    };
    Some(limit)
}

/// Replace word `word` (0-based, counting the line's words as [`TextLine::text`] separates them
/// with spaces) of line `line` on `page` with `text`. On a scan only that word is repainted
/// (and the rest of its line, when the new word doesn't fit before the next one); elsewhere the
/// line is rewritten with the word changed.
pub fn replace_word(doc: &mut Document, page: usize, line: usize, word: usize, text: &str) -> Result<LineEdit, EditError> {
    let lines = text_lines(doc, page)?;
    let target = lines.get(line).ok_or_else(|| EditError::Invalid(format!("page {} has no line {}", page + 1, line + 1)))?;
    if target.scanned {
        return crate::scan::edit_scanned(doc, page, line, Some(word), text, &BlockStyle::default());
    }
    // The word is replaced where it stands: the spaces around it and the line's leading and
    // trailing spaces (a run ending in a space before the next run on its row) stay.
    let spans: Vec<(usize, usize)> = {
        let mut out = Vec::new();
        let mut start = None;
        for (i, c) in target.text.char_indices().chain(std::iter::once((target.text.len(), ' '))) {
            match (c.is_whitespace(), start) {
                (false, None) => start = Some(i),
                (true, Some(s)) => {
                    out.push((s, i));
                    start = None;
                }
                _ => {}
            }
        }
        out
    };
    let count = spans.len();
    let &(from, to) = spans.get(word).ok_or_else(|| EditError::Invalid(format!("line {} has {count} words, not {}", line + 1, word + 1)))?;
    let new = format!("{}{text}{}", target.text.get(..from).unwrap_or_default(), target.text.get(to..).unwrap_or_default());
    replace_line(doc, page, line, &new)
}

/// Which of a line's drawn words ([`TextLine::words`]) make up each of its space-separated
/// words ([`TextLine::text`] split at spaces): a word may be drawn in pieces.
pub(crate) fn word_groups(line: &TextLine) -> Vec<std::ops::Range<usize>> {
    let one_each = || (0..line.words.len()).map(|i| i..i + 1).collect();
    let text: Vec<char> = line.text.chars().collect();
    let mut at = 0usize;
    let mut groups: Vec<std::ops::Range<usize>> = Vec::new();
    // Whether a space comes before the next word. It carries over operators that draw only
    // spaces: `(Hello) Tj ( ) Tj (World) Tj` is two words.
    let mut spaced = true;
    for (i, w) in line.words.iter().enumerate() {
        let piece: Vec<char> = w.text.trim().chars().collect();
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
        spaced = false;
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
        // Only copies of the members (the same text drawn over them: fake bold, shadows) go with
        // them: other text under or over them (a text box over body text) stays.
        let covered = members.iter().any(|m| m.text.trim() == l.text.trim() && shared_area(m, l) > 0.5);
        if covered {
            drop.extend(l.ops.iter().copied());
        }
    }
    drop
}

/// How much of the smaller of two lines' boxes the other covers: their own (frame-aligned) boxes,
/// as [`geometry::overlap`] measures them; for vertical lines (whose frames run along the line's
/// advance) their bounding boxes.
fn shared_area(a: &TextLine, b: &TextLine) -> f64 {
    if !(a.vertical || b.vertical) {
        return geometry::overlap(&a.origin.frame, &b.origin.frame);
    }
    let (ra, rb) = (a.rect, b.rect);
    let w = (ra[2].min(rb[2]) - ra[0].max(rb[0])).max(0.0);
    let h = (ra[3].min(rb[3]) - ra[1].max(rb[1])).max(0.0);
    let smaller = ((ra[2] - ra[0]) * (ra[3] - ra[1])).min((rb[2] - rb[0]) * (rb[3] - rb[1]));
    if smaller > 1e-9 && (w * h).is_finite() { w * h / smaller } else { 0.0 }
}

/// The other lines drawn over line `index` with the same text: a fake-bold second copy, a shadow,
/// an outline in another colour or font. They start less than half an em away, and their own boxes
/// cover more than half of the smaller one, as in [`coincident_ops`].
fn line_copies(lines: &[TextLine], index: usize) -> Vec<usize> {
    let Some(target) = lines.get(index) else { return Vec::new() };
    let text = target.text.trim();
    lines
        .iter()
        .enumerate()
        .filter(|(i, l)| {
            // Drawn from nearly the same place (fake bold and shadows are offset by a fraction of an
            // em): runs of the same text set side by side in columns are not copies.
            let (dx, dy) = (l.origin.x - target.origin.x, l.origin.baseline - target.origin.baseline);
            *i != index && !l.scanned && l.text.trim() == text && dx.hypot(dy) < target.size.max(1.0) * 0.5 && shared_area(target, l) > 0.5
        })
        .map(|(i, _)| i)
        .collect()
}

/// The paragraphs on a page (0-based).
pub fn text_blocks(doc: &Document, page: usize) -> Result<Vec<TextBlock>, EditError> {
    crate::memo::kept(&crate::memo::BLOCKS, doc, page, || Ok(group_blocks(&text_lines(doc, page)?)))
}

/// Remove a paragraph's glyphs for a temporary editor background. Numeric TJ adjustments
/// preserve the text matrix, so unselected text positioned relative to it stays in place.
/// Call this on a clone: it is a preview operation, not a document edit.
pub fn clear_block(doc: &mut Document, page: usize, block: usize) -> Result<(), EditError> {
    let lines = text_lines(doc, page)?;
    let blocks = group_blocks(&lines);
    let target = blocks.get(block).ok_or_else(|| EditError::Invalid("the paragraph no longer exists".into()))?;
    let members: Vec<&TextLine> = target.lines.iter().filter_map(|i| lines.get(*i)).collect();
    let mut drops = coincident_ops(&lines, &members);
    drops.extend(target.lines.iter().filter_map(|i| lines.get(*i)).flat_map(|l| l.ops.iter().copied()));
    let p = page_dict(doc, page)?;
    let res = p.dict.get(b"Resources").and_then(|r| doc.resolve(r).as_dict().cloned()).unwrap_or_default();
    let fonts = font_resources(doc, &res);
    let streams = content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let shown = interpret(doc, &ops, &fonts, &mut HashMap::new(), &mut Carry::new(), None, false);
    let mut patches = HashMap::new();
    for s in shown.into_iter().filter(|s| drops.contains(&s.op)) {
        if s.state.render_mode >= 4 {
            return Err(EditError::Invalid("text used as a clipping path cannot be previewed for editing".into()));
        }
        // A number moves vertical text down, horizontal text back (§9.4.3).
        let denominator = if s.vertical { -s.state.size } else { s.state.size * s.state.scale };
        let adjustment = if denominator != 0.0 { -1000.0 * s.advance / denominator } else { 0.0 };
        if !adjustment.is_finite() || (denominator == 0.0 && s.advance != 0.0) {
            return Err(EditError::Invalid("the paragraph's text advance cannot be previewed".into()));
        }
        let mut replacement = Vec::new();
        if let Some(op) = ops.get(s.op) {
            if op.is("\"") {
                replacement.push(Op::new("Tw", vec![op.operands.first().cloned().unwrap_or(Object::Int(0))]));
                replacement.push(Op::new("Tc", vec![op.operands.get(1).cloned().unwrap_or(Object::Int(0))]));
            }
            if op.is("'") || op.is("\"") {
                replacement.push(Op::new("T*", vec![]));
            }
        }
        replacement.push(Op::new("TJ", vec![Object::Array(vec![pdfcraft_content::num(adjustment)])]));
        patches.insert(s.op, replacement);
    }
    let data = splice(&pieces, &ops, |i| patches.remove(&i).map_or((Vec::new(), true), |v| (v, false)));
    let contents = rewritten_contents(doc, &streams, data);
    doc.update_dict(p.obj, |d| d.set(b"Contents".to_vec(), contents))?;
    Ok(())
}

/// The paragraphs on a page as a reader sees them, including text drawn by form XObjects
/// (Export to Word, HTML and RTF). Read-only: indexes into this list are not
/// [`text_blocks`] indexes, so they can't be passed to [`replace_block`] or [`rewrite_block`].
pub fn reading_blocks(doc: &Document, page: usize) -> Result<Vec<TextBlock>, EditError> {
    let lines = reading_lines(doc, page)?;
    Ok(regions::group_reading_blocks(&lines))
}

/// [`reading_blocks`] with each paragraph's lines (Export a PDF ▸ exact layout places them).
pub fn reading_paragraphs(doc: &Document, page: usize) -> Result<Vec<(TextBlock, Vec<TextLine>)>, EditError> {
    let lines = reading_lines(doc, page)?;
    Ok(regions::group_reading_blocks(&lines)
        .into_iter()
        .map(|b| {
            let members = b.lines.iter().filter_map(|&i| lines.get(i).cloned()).collect();
            (b, members)
        })
        .collect())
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

/// The soft hyphen: where a word may be broken, shown only at a break.
const SOFT_HYPHEN: char = '\u{ad}';

/// What a line of a paragraph shows: its soft hyphens left out, and a hyphen at its end when it
/// breaks at one.
/// `word` without the soft hyphens that can't be hyphenation points: at its start or end, or
/// next to a space (pdf.js issue 7855 has one before a no-break space and one ending a word; a
/// line that wrapped after it was drawn ending in a hyphen, which the line's fonts couldn't show).
fn inner_soft_hyphens(word: &str) -> String {
    let chars: Vec<char> = word.chars().collect();
    chars
        .iter()
        .enumerate()
        .filter(|(i, c)| {
            **c != SOFT_HYPHEN || {
                let before = i.checked_sub(1).and_then(|j| chars.get(j));
                let after = chars.get(i + 1);
                before.is_some_and(|b| !b.is_whitespace() && *b != SOFT_HYPHEN) && after.is_some_and(|a| !a.is_whitespace())
            }
        })
        .map(|(_, c)| *c)
        .collect()
}

fn visible_soft(line: &str) -> String {
    if !line.contains(SOFT_HYPHEN) {
        return line.to_string();
    }
    let mut out: String = line.chars().filter(|c| *c != SOFT_HYPHEN).collect();
    if line.ends_with(SOFT_HYPHEN) {
        out.push('-');
    }
    out
}

/// [`wrap_widths`], also breaking a word that doesn't fit at its last soft hyphen that lets the
/// line fit (when `hyphenate`): that line then ends with the soft hyphen, which `advance` (and the
/// drawing) take as a hyphen. A word that can't be broken to fit starts a line of its own.
fn wrap_soft(text: &str, first: f64, width: f64, hyphenate: bool, advance: impl Fn(&str) -> f64) -> Vec<String> {
    if !hyphenate || !text.contains(SOFT_HYPHEN) {
        return wrap_widths(text, first, width, advance);
    }
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    let join = |line: &str, word: &str| if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
    for word in text.split(paragraph_separator).filter(|word| !word.is_empty()) {
        let mut word = word.to_string();
        // Each pass places the word, breaks a piece off it, or ends the line: a bounded number.
        for _ in 0..word.len().saturating_mul(2).saturating_add(2) {
            let limit = if out.is_empty() { first } else { width };
            let candidate = join(&line, &word);
            if advance(&candidate) <= limit {
                line = candidate;
                word.clear();
                break;
            }
            // The longest piece up to a soft hyphen that still fits.
            let piece = word
                .char_indices()
                .filter(|(_, c)| *c == SOFT_HYPHEN)
                .map(|(at, c)| at + c.len_utf8())
                .rev()
                .find(|&end| word.get(..end).is_some_and(|head| advance(&join(&line, head)) <= limit));
            match piece {
                Some(end) => {
                    let (head, tail) = (word.get(..end).unwrap_or_default().to_string(), word.get(end..).unwrap_or_default().to_string());
                    out.push(join(&line, &head));
                    line.clear();
                    word = tail;
                    if word.is_empty() {
                        break;
                    }
                }
                None if line.is_empty() => {
                    line = std::mem::take(&mut word);
                    break;
                }
                None => out.push(std::mem::take(&mut line)),
            }
        }
        if !word.is_empty() {
            line = join(&line, &word);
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
    /// Disjoint UTF-8 ranges in the replacement, each preserving unspecified source style.
    pub ranges: Vec<RangeStyle>,
    /// Explicit page font resource (from register_text_font or the page font inventory).
    pub resource: Option<String>,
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
    /// On a scan: draw the new letters into the scan or as outlines over it (`None`: automatic,
    /// see [`crate::scan::ScanInk`]).
    pub scan_ink: Option<crate::scan::ScanInk>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RangeStyle {
    pub range: std::ops::Range<usize>,
    pub family: Option<(crate::added::Family, bool, bool)>,
    pub resource: Option<String>,
    pub size: Option<f64>,
    pub color: Option<[f64; 3]>,
    pub underline: Option<bool>,
    pub char_spacing: Option<f64>,
    pub scale: Option<f64>,
}

/// Rewrite paragraph `block` with new text (or its own) and formatting, rewrapped to its width.
pub fn rewrite_block(doc: &mut Document, page: usize, block: usize, text: Option<&str>, style: &BlockStyle) -> Result<LineEdit, EditError> {
    rewrite_block_with_limit(doc, page, block, text, style, MAX_TYPE3_GLYPHS)
}

/// [`rewrite_block`] with the most unique characters one generated font may hold (tests lower it).
pub(crate) fn rewrite_block_with_limit(
    doc: &mut Document,
    page: usize,
    block: usize,
    text: Option<&str>,
    style: &BlockStyle,
    max_glyphs: usize,
) -> Result<LineEdit, EditError> {
    edit_block(doc, page, block, text, style, max_glyphs, true)
}

/// [`rewrite_block_with_limit`]; `patch` lets words changed without a change of style be patched
/// in place (else the paragraph is laid out again).
fn edit_block(
    doc: &mut Document,
    page: usize,
    block: usize,
    text: Option<&str>,
    style: &BlockStyle,
    max_glyphs: usize,
    patch: bool,
) -> Result<LineEdit, EditError> {
    let lines = text_lines(doc, page)?;
    let blocks = group_blocks(&lines);
    let b = blocks.get(block).cloned().ok_or_else(|| EditError::Invalid(format!("page {} has no paragraph {}", page + 1, block + 1)))?;
    // The paragraph's own text in its own style changes nothing, on a scan too.
    let words = |s: &str| s.split(paragraph_separator).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    if *style == BlockStyle::default() && text.is_some_and(|t| t == b.editor_text || !t.contains('\n') && words(t) == words(&b.text)) {
        return Ok(LineEdit { substituted: None });
    }
    if b.scanned {
        // Words replaced one for one (swapped across runs too): each repainted where it stands.
        if *style == BlockStyle::default()
            && let Some(target) = text.filter(|t| !t.contains('\n')).and_then(|t| crate::scan::word_changes(&lines, &b, &words(t)))
        {
            return crate::scan::edit(doc, page, &lines, target, "", style);
        }
        // Words changed on one line only: only those are repainted (the word, else its line), and
        // the paragraph's other lines and words stay as they are in the scan.
        if *style == BlockStyle::default()
            && let Some(new) = text.filter(|t| !t.contains('\n'))
            && let Some((target, new)) = scanned_change(doc, page, &lines, &b, &words(new))?
        {
            return crate::scan::edit(doc, page, &lines, target, &new, style);
        }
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
    // Explicit row breaks (`\n`) are laid out by the styled path.
    // The editor's text keeps the paragraph's rows: with as many rows as before, the words are
    // what changed (each row keeps its break), and they are patched in place as typed ones are.
    let rows_kept = |t: &str| !t.contains('\n') || t.split('\n').count() == b.editor_text.split('\n').count();
    if patch
        && *style == BlockStyle::default()
        && let Some(new) = text.filter(|t| rows_kept(t))
    {
        let new = words(new);
        let crop = page_dict(doc, page)?.crop(doc);
        let before = doc.clone();
        // A patch can move runs apart (or together) past where the page's runs are grouped into
        // lines and paragraphs: a word set wider in a table cell, say. The paragraph should still
        // read as one afterwards; when it doesn't, it is laid out again instead if that keeps it
        // one paragraph in its own fonts, and the patch stays otherwise (it changes the least).
        let keeps =
            |doc: &Document| -> Result<bool, EditError> { Ok(group_blocks(&text_lines(doc, page)?).iter().any(|after| words(&after.text) == new)) };
        let settle = |doc: &mut Document, edit: LineEdit| -> Result<LineEdit, EditError> {
            if keeps(doc)? {
                return Ok(edit);
            }
            let mut again = before.clone();
            match edit_block(&mut again, page, block, text, style, max_glyphs, false) {
                Ok(laid_out) if laid_out.substituted.is_none() && keeps(&again)? => {
                    *doc = again;
                    Ok(laid_out)
                }
                _ => Ok(edit),
            }
        };
        if let Some((index, line_text, limit)) = one_line_change(&lines, &b, &new, crop) {
            // Words of a line put in another order: the operators placed after a changed one move
            // along with it, so the line keeps its gaps and its length (two words swapped between
            // operators placed one after another).
            if reordered(&b.text, &new)
                && let Some(edit) = swapped_runs(doc, page, &lines, &b, &[(index, line_text.clone(), limit)], crop)?
            {
                return settle(doc, edit);
            }
            if let Some(edit) = patched_line(doc, page, &lines, index, &line_text, Some(limit))? {
                return settle(doc, edit);
            }
            // A run that grew past its end with other runs after it on its row (a word typed
            // before a run of emoji in their own font): the runs after it move along, each drawn
            // as it was.
            if !reordered(&b.text, &new)
                && b.rows.iter().any(|row| row.len() > 1 && row.contains(&index))
                && let Some(edit) = swapped_runs(doc, page, &lines, &b, &[(index, line_text.clone(), limit)], crop)?
            {
                return settle(doc, edit);
            }
        }
        // Words replaced in place in several runs (two words of different runs swapped): each run
        // is patched with its own words, keeping its style; when one can't be, nothing changes.
        if let Some(changes) = {
            let streams = content_streams(doc, &page_dict(doc, page)?.dict);
            let ops = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>()).parse().ops;
            in_place_changes(&lines, &b, &new, crop, &ops).filter(|c| c.len() > 1)
        } {
            // The runs after a changed one on its row move along as its width changes, so the
            // row still reads in order (two words of different widths swapped between runs placed
            // one after another); when the row can't take that, each run is patched in its place.
            if let Some(edit) = swapped_runs(doc, page, &lines, &b, &changes, crop)? {
                return settle(doc, edit);
            }
            if let Some(edit) = patched_lines(doc, page, &lines, &changes)? {
                return settle(doc, edit);
            }
        }
    }
    // Laid out again, every character is set anew: colour emoji would lose their colour and
    // sequences (see `has_emoji`).
    if has_emoji(text.unwrap_or(&b.text)) {
        return Err(emoji_refused());
    }
    let members: Vec<&TextLine> = b.lines.iter().map(|i| &lines[*i]).collect();
    let first = members.first().copied().ok_or_else(|| EditError::Invalid("the paragraph has no source runs".into()))?;
    let p = page_dict(doc, page)?;
    let mut res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let mut fonts_res = font_resources(doc, &res);
    let registered_face = fonts_res.iter().any(|(name, _)| name.starts_with(b"PCFull"));
    let draft = text.unwrap_or(&b.text);
    // Hebrew is written back in drawing order (and with the Hebrew fallback face) by the
    // single-style path below; the styled region path does not reorder right-to-left runs.
    let hebrew = draft.chars().any(crate::bidi::is_hebrew);
    if hebrew && (!style.ranges.is_empty() || style.resource.is_some()) {
        return Err(EditError::Invalid(
            "formatting part of right-to-left (Hebrew) text, or choosing a document font for it, isn't supported yet".into(),
        ));
    }
    // Other right-to-left text (Arabic) and vertical text are written by the single-style path
    // too (reordered, Arabic letters joined with presentation forms, a character at a time down a
    // column), unless the paragraph's complete source face can shape every row: then the styled
    // path shapes it with the face's own OpenType tables.
    let right_to_left = b.rtl || draft.chars().any(crate::bidi::is_rtl);
    let shaped_by_source = right_to_left
        && !b.vertical
        && draft.lines().all(|row| {
            row.trim().is_empty()
                || matches!(
                    regions::shape_source(doc, &fonts_res, &first.font, row, (&first.base_font, first.bold, first.italic)),
                    Ok(Some(regions::Shaped::Source(..)))
                )
        });
    if !hebrew
        && (!(right_to_left || b.vertical) || shaped_by_source)
        && (!style.ranges.is_empty()
            || style.resource.is_some()
            || (text.is_some_and(|draft| {
                draft.contains('\n')
                    || pdfcraft_fonts::source_shaping::required(draft)
                    || !pdfcraft_fonts::embedding::matching_faces(&b.base_font).is_empty()
            }) || registered_face
                || b.rows.iter().any(|row| row.len() > 1)
                || members.iter().any(|line| line.font != first.font || line.size != first.size || line.color != first.color))
                && style.family.is_none()
                && style.bold.is_none())
    {
        // Typed as one line of words (no row breaks): the rows that keep their words keep their
        // breaks, so only the rows that changed are laid out again.
        let rowed = text.filter(|t| !t.contains('\n') && b.editor_text.contains('\n')).map(|t| with_rows(&b.editor_text, t));
        return rewrite_styled_block(doc, page, &b, &lines, rowed.as_deref().or(text), style);
    }
    let streams = content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let text = draft.split(paragraph_separator).filter(|word| !word.is_empty()).map(inner_soft_hyphens).collect::<Vec<_>>().join(" ");
    let o = &first.origin;
    let (font_name, old_size) = o.state.font.clone().ok_or_else(|| EditError::Invalid("the paragraph has no font".into()))?;
    let vertical = members.iter().all(|l| l.vertical);
    // The codes the page shows each character with in the paragraph's font: a subset font certainly
    // has those glyphs, whatever its widths table or ToUnicode ranges leave out.
    let shown_runs = interpret(doc, &ops, &fonts_res, &mut HashMap::new(), &mut Carry::new(), None, false);
    let first_codes: HashMap<char, Vec<u8>> = patch::used_codes(&ops, &shown_runs).remove(font_name.as_bytes()).unwrap_or_default();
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
    let mut metrics = fonts_res.get(font_name.as_bytes()).and_then(|f| doc.resolve(f).as_dict().cloned()).map(|d| Metrics::from_dict(doc, &d));
    // Arabic letters take the forms their new neighbours need with the codes the page draws those
    // forms with in this font (its ToUnicode may name every form as the bare letter).
    if let Some(m) = metrics.as_mut().filter(|_| draft.chars().any(crate::bidi::is_rtl)) {
        for (form, bytes) in arabic_forms::learned_forms(&lines, &ops, &shown_runs, &font_name) {
            m.learn(form, bytes);
        }
    }
    if let Some(m) = metrics.as_mut() {
        learn_span_space(m, &ops, font_name.as_bytes());
    }
    let metrics = metrics;
    // Typed in logical order; each line is drawn in display order (right-to-left runs reversed,
    // Arabic letters joined).
    // Soft hyphens (U+00AD) are never drawn inside a line: a line that breaks at one ends in a
    // hyphen instead (see [`wrap_soft`]).
    let shown_of = |s: &str| crate::bidi::display(&visible_soft(s));
    let shown_text = shown_of(&text);
    let soft = text.contains(SOFT_HYPHEN);
    let own_style = style.family.is_none() && style.bold.is_none();
    // A vertical column may also show what the page shows in its font (a subset's codes).
    let reuse = own_style
        && metrics
            .as_ref()
            .is_some_and(|m| source_encodes(m, &shown_text) || vertical && shown_text.chars().all(|c| first_codes.contains_key(&c) || c == ' '));
    let space = metrics.as_ref().map_or(0.33, |m| source_space(doc, &fonts_res, m));
    // With the paragraph's own style, words its font can't show go to a fallback and the rest
    // keep the font; a chosen family or weight sets the whole paragraph in it.
    let own_metrics = metrics.as_ref().filter(|_| own_style);
    let mixed = !reuse && own_metrics.is_some() && font_runs(&shown_text, own_metrics).iter().any(|(own, _)| *own);
    let fallback_for = if mixed { fallback_text(&font_runs(&shown_text, own_metrics)) } else { shown_text.clone() };
    // The chosen style also determines the real Japanese fallback outlines and advances.
    let (family, bold, italic) = style.family.unwrap_or((source_family(&b.base_font), b.bold, b.italic));
    let bold = style.bold.unwrap_or(bold);
    let std_width = move |s: &str, size: f64| -> f64 { pdfcraft_fonts::pdf::standard_text_width(family.base_font(bold, italic), s, size) };
    let [dx, dy] = style.offset.unwrap_or([0.0, 0.0]);
    if !(dx.is_finite() && dy.is_finite()) {
        return Err(EditError::Invalid("the paragraph can't be moved that far".into()));
    }
    // Right-to-left text is right-aligned unless an alignment is asked for, and a single
    // right-to-left line keeps its right edge as it grows.
    let rtl = b.rtl || crate::bidi::rtl_base(&text);
    let anchored_right = rtl && style.width.is_none() && members.len() == 1;
    // A paragraph keeps its width (or takes the one asked for); a single row grows to the right
    // (to the left when right-to-left), up to the page's margin.
    let width = match style.width {
        // Capped at the largest page PDF allows (14 400 pt).
        Some(w) if w.is_finite() => w.clamp(size * k, 14_400.0),
        Some(_) => return Err(EditError::Invalid("the paragraph's width must be a number".into())),
        // Measured along the paragraph's own baseline (rotated paragraphs included); a
        // right-to-left line grows backwards.
        None if anchored_right => bf.length().max(size * k).max(geometry::room_to_grow(&bf, true, [dx, dy], p.crop(doc))),
        None if b.rows.len() == 1 => bf.length().max(size * k).max(geometry::room_to_grow(&bf, false, [dx, dy], p.crop(doc))),
        None => bf.length().max(size * k),
    };
    if !width.is_finite() {
        return Err(EditError::Invalid("the paragraph's width must be a number".into()));
    }
    let align = style.align.or(rtl.then_some(crate::added::Align::Right));
    // Where a right-aligned line ends, from the paragraph's start along its baseline (user space).
    let right_edge = if anchored_right { bf.u[1].max(0.0) } else { width };
    // The move and the width are checked here, before the fallback fonts are written: a refused
    // paragraph leaves the document as it was. The move is in page space, so it is taken back through
    // the CTM's linear part into the space the paragraph is drawn in.
    let movement = if dx != 0.0 || dy != 0.0 {
        let c = o.ctm;
        let back = Matrix([c[0], c[1], c[2], c[3], 0.0, 0.0])
            .invert()
            .ok_or_else(|| EditError::Invalid("the paragraph is drawn in a space it can't be moved in".into()))?;
        Some(back.apply(dx, dy))
    } else {
        None
    };
    // The fallback: the document's own typeface (installed) or its look-alike, else generated
    // Type 3 glyphs (Japanese, Hebrew), else a standard font.
    // One face for a text in one script; a face per script, combined, for a mixed one.
    let face = if !reuse && own_style { crate::fallback::face_for(&b.base_font, metrics.as_ref(), b.bold, b.italic, &fallback_for) } else { None };
    let type3 = match face {
        Some(face) => Some(outline_type3(doc, &mut fonts_res, &face, &fallback_for, metrics.as_ref())?),
        None if !reuse && needs_type3(&fallback_for) => Some(type3_font(doc, &mut fonts_res, &fallback_for, family, bold, max_glyphs)?),
        None => None,
    };
    // A standard fallback for the paragraph's own style is sized to match its capitals.
    let own_cap = fonts_res.get(font_name.as_bytes()).and_then(|f| doc.resolve(f).as_dict().cloned()).and_then(|d| cap_height(doc, &d));
    let fsize = if own_style && type3.is_none() { matched_size(size, own_cap, standard_cap_height(family)) } else { size };
    // Width in text space of a piece in the paragraph's own font, and in the fallback.
    let own_width = |m: &Metrics, s: &str| -> f64 { source_width(m, s, size, space, o_state.char_spacing, o_state.word_spacing) };
    let fallback_width = |s: &str| -> f64 {
        match &type3 {
            Some(fallback) => {
                // Each character's count in `s`, from one pass over `s`.
                let mut counts: HashMap<char, usize> = HashMap::new();
                for c in s.chars() {
                    let count = counts.entry(c).or_insert(0);
                    *count = count.saturating_add(1);
                }
                fallback.widths.iter().map(|(ch, width)| counts.get(ch).copied().unwrap_or(0) as f64 * width * size).sum::<f64>()
                    + s.chars().count() as f64 * o_state.char_spacing
            }
            None => std_width(s, fsize) + s.chars().count() as f64 * o_state.char_spacing + s.matches(' ').count() as f64 * o_state.word_spacing,
        }
    };
    // How a line is shown: its runs, own font (`true`) or fallback, in display order.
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
        // The first line keeps at least an em to start in.
        (-rest).min((width - size * k).max(width * 0.8))
    } else {
        0.0
    };
    // A line may break at a soft hyphen when the font that draws the paragraph has a hyphen.
    let hyphen = soft && !rtl && if reuse { metrics.as_ref().is_some_and(|m| source_encodes(m, "-")) } else { !mixed && fallback_for.contains('-') };
    let wrapped = if vertical { vec![text.clone()] } else { wrap_soft(&text, width - indent + 0.5, width + 0.5, hyphen, advance) };
    let mut substituted = None;
    // A font a graphics state set is written into the page's fonts when the paragraph shows it.
    let new_font = !reuse || fonts_res.iter().any(|(name, _)| name.starts_with(GS_FONT));
    let (show_font, encode): (String, Encoder) = if let Some(m) = metrics.clone().filter(|_| reuse) {
        let name = font_name.clone();
        (font_name.clone(), Box::new(move |s: &str| own_encode(&m, s).map(|bytes| vec![(name.clone(), bytes)])))
    } else if let Some(fallback) = type3.clone() {
        substituted = Some(fallback.label.clone());
        let first = fallback.names.first().cloned().ok_or_else(no_japanese_font)?;
        (first, Box::new(move |s: &str| type3_encode(&fallback, s)))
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
        let shown = name.clone();
        (name, Box::new(move |s: &str| Some(vec![(shown.clone(), pdfcraft_fonts::win_ansi(s))])))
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
    // Moved: a translation inside that state.
    if let Some((ax, ay)) = movement {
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
    // Measured along the paragraph's own baseline, in text space (`kx`: user space per unit). A first
    // line that starts right of the others (`indent`) has that much less room.
    let avail = |i: usize| if i == 0 { width - indent } else { width };
    let offset = |line: &str, i: usize| -> f64 {
        let free = (avail(i) - advance(line)).max(0.0) / kx;
        let start = if i == 0 { 0.0 } else { -indent / kx };
        start
            + match align {
                Some(crate::added::Align::Center) => free / 2.0,
                // A right-to-left line anchored at its right edge may start left of the old box.
                Some(crate::added::Align::Right) if anchored_right => (right_edge - advance(line)) / kx,
                Some(crate::added::Align::Right) => free,
                // A justified right-to-left paragraph ends its last line at the right edge.
                Some(crate::added::Align::Justify) if rtl => free,
                _ => 0.0,
            }
    };
    // Justify: word spacing (single-byte code 32 only) so each line but the last fills the width.
    let single_byte = if reuse || mixed { metrics.as_ref().is_some_and(|m| !m.composite) } else { true };
    let justify = align == Some(crate::added::Align::Justify) && single_byte;
    let mut x = 0.0;
    let mut tw_set = state.word_spacing;
    let mut current_font = state.font.as_ref().map(|(f, _)| f.clone());
    let mut underlines: Vec<(f64, f64, f64)> = Vec::new(); // (x0, x1, y) in text space
    if vertical {
        // Down the column from where its first character was, each centred across the column;
        // the text matrix is set for every character. A font written vertically places its
        // glyphs itself (the text position is the top of the glyph's box, its centre across) and
        // they go down by their vertical advances; other glyphs (a column of characters drawn one
        // at a time, a fallback face) are set a step apart, the column's own step when it shows
        // one, else an em.
        let base = o.tm;
        let own_vertical = metrics.as_ref().is_some_and(|m| m.vertical);
        let step = first
            .words
            .get(1)
            .zip(Matrix(base).invert())
            .map(|(w, inv)| {
                let p = inv.apply(w.tm[4], w.tm[5]);
                p.0.hypot(p.1)
            })
            .filter(|s| s.is_finite() && *s > size * 0.5 && *s < size * 4.0 && !own_vertical)
            .unwrap_or(size);
        let codes_of =
            |m: &Metrics, c: char| -> Option<Vec<u8>> { first_codes.get(&c).cloned().or_else(|| own_encode(m, c.encode_utf8(&mut [0u8; 4]))) };
        let mut i = 0usize;
        let mut down = 0.0;
        for (own, piece) in runs_of(&text) {
            for c in piece.chars() {
                let mut buf = [0u8; 4];
                let one: &str = c.encode_utf8(&mut buf);
                let (shows, w) = match metrics.as_ref().filter(|_| own) {
                    Some(m) => {
                        let bytes = codes_of(m, c).ok_or_else(|| EditError::Invalid(format!("\"{c}\" can't be shown")))?;
                        let w = m.codes(&bytes).iter().map(|(code, _)| m.width(*code) * size).sum::<f64>();
                        (vec![(font_name.clone(), bytes)], w)
                    }
                    None => (encode(one).ok_or_else(|| EditError::Invalid(format!("\"{c}\" can't be shown")))?, fallback_width(one)),
                };
                let in_own = own && metrics.is_some();
                let (tx, ty) = if own_vertical && in_own {
                    (0.0, -down)
                } else if own_vertical {
                    // A horizontal glyph in a vertical column: centred, its baseline where a
                    // vertical font's default origin would put it.
                    (-w / 2.0, -down - 0.88 * size)
                } else {
                    ((size - w).max(0.0) / 2.0, -(i as f64) * step)
                };
                down += match metrics.as_ref().filter(|m| in_own && m.vertical) {
                    Some(m) => {
                        let bytes = shows.first().map(|s| s.1.clone()).unwrap_or_default();
                        m.codes(&bytes).iter().map(|(code, _)| m.vertical_advance(*code) * size).sum::<f64>() - o_state.char_spacing
                    }
                    None => size,
                };
                let m = [base[0], base[1], base[2], base[3], base[4] + base[0] * tx + base[2] * ty, base[5] + base[1] * tx + base[3] * ty];
                // The matrix is kept to full precision: rounding a turned matrix would turn the text.
                block_ops.push(Op::new("Tm", m.iter().map(|v| geometry::exact(*v)).collect()));
                for (name, bytes) in shows {
                    let at = if name == font_name { size } else { fsize };
                    if current_font.as_deref() != Some(name.as_str()) {
                        block_ops.push(Op::new("Tf", vec![Object::name(&name), n(at)]));
                        current_font = Some(name);
                    }
                    block_ops.push(Op::new("Tj", vec![Object::String(PdfString::literal(bytes))]));
                }
                i += 1;
            }
        }
    }
    for (i, line) in wrapped.iter().enumerate().filter(|_| !vertical) {
        let spaces = line.matches(' ').count();
        let stretched = justify && i + 1 < wrapped.len() && spaces > 0;
        // Stretched lines get their own word spacing; others keep the paragraph's.
        let tw = if stretched { (avail(i) - advance(line)).max(0.0) / kx / o_state.scale / spaces as f64 } else { state.word_spacing };
        // A stretched line fills the width from the left edge.
        let dx = if stretched { if i == 0 { 0.0 } else { -indent / kx } } else { offset(line, i) };
        if i > 0 || dx != 0.0 {
            block_ops.push(Op::new("Td", vec![n(dx - x), n(if i > 0 { -lead } else { 0.0 })]));
        }
        x = dx;
        if tw != tw_set {
            block_ops.push(Op::new("Tw", vec![n(tw)]));
            tw_set = tw;
        }
        // What a line with soft hyphens reads, which its glyphs don't show: the hyphens, and the
        // hyphen it breaks at (as `text_lines` reads a hyphenated row, and as browsers write it).
        let logical = line.contains(SOFT_HYPHEN).then(|| if line.ends_with(SOFT_HYPHEN) { format!("{line}-") } else { line.clone() });
        if let Some(t) = &logical {
            let mut properties = Dict::new();
            properties.set(b"ActualText".to_vec(), Object::String(PdfString::text(t)));
            block_ops.push(Op::new("BDC", vec![Object::name("Span"), Object::Dict(properties)]));
        }
        for (own, piece) in runs_of(line) {
            match metrics.as_ref().filter(|_| own) {
                Some(m) => {
                    if current_font.as_deref() != Some(font_name.as_str()) {
                        block_ops.push(Op::new("Tf", vec![Object::name(&font_name), n(size)]));
                        current_font = Some(font_name.clone());
                    }
                    block_ops.extend(source_show(m, &piece, size, space, o_state.char_spacing, tw)?);
                }
                None => {
                    for (font, bytes) in encode(&piece).ok_or_else(|| EditError::Invalid(format!("\"{piece}\" can't be shown")))? {
                        if current_font.as_deref() != Some(font.as_str()) {
                            block_ops.push(Op::new("Tf", vec![Object::name(&font), n(fsize)]));
                            current_font = Some(font);
                        }
                        block_ops.push(Op::new("Tj", vec![Object::String(PdfString::literal(bytes))]));
                    }
                }
            }
        }
        if logical.is_some() {
            block_ops.push(Op::new("EMC", vec![]));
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
    // Clipping text (render modes 4 to 7) adds to the clip at the end of its text object, and
    // two text objects' clips intersect: the paragraph is written inside its own text object,
    // where it was, never in a `q`/`Q` of its own (which would undo its clip).
    let clips = (4..=7).contains(&o_state.render) && !vertical;
    if clips {
        let open = block_ops.iter().position(|op| op.is("BT"));
        let close = block_ops.iter().rposition(|op| op.is("ET"));
        if let (Some(open), Some(close)) = (open, close)
            && open < close
        {
            let mut inner: Vec<Op> = block_ops.drain(..).skip(open + 1).take(close - open - 1).collect();
            if let Some((ax, ay)) = movement
                && let Some(tm) = inner.iter_mut().find(|op| op.is("Tm"))
            {
                let mut m = o.tm;
                m[4] += ax;
                m[5] += ay;
                *tm = Op::new("Tm", m.iter().map(|v| geometry::exact(*v)).collect());
            }
            inner.extend(o.state.ops());
            inner.push(Op::new("Tm", o.tlm.iter().map(|v| geometry::exact(*v)).collect()));
            if let Some(adjust) = o.state.font.as_ref().and_then(|(_, size)| tm_adjust(o.tlm, o.tm, size * o.state.scale)) {
                inner.push(Op::new("TJ", vec![Object::Array(vec![Object::Real(adjust)])]));
            }
            block_ops = inner;
        }
    }
    // What the text after the paragraph expects: the state at its BT (or where it was split).
    let after = if split { &o.state } else { &o.bt_state };
    if !clips {
        block_ops.extend(after.ops().into_iter().filter(|op| !op.is("Tf") || after.font.is_some()));
    }
    if split && !clips {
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
    let shown = interpret(doc, &ops, &fonts_res, &mut HashMap::new(), &mut Carry::new(), None, false);
    let mut placeholders: HashMap<usize, Vec<Op>> = HashMap::new();
    for s in shown.iter().filter(|s| drop.contains(&s.op)) {
        // The writing mode must be known for the move to go the right way.
        let upright = fonts_res.get(&s.font).and_then(|f| doc.resolve(f).as_dict().cloned()).is_some_and(|f| vertical_encoding(doc, &f).is_ok());
        if let Some(op) = ops.get(s.op) {
            placeholders.insert(s.op, advance_placeholder(op, s, upright));
        }
    }
    let at = if split || clips { start } else { o.bt_op };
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

/// A change to scanned paragraph `b` (to read `new`, its words separated by single spaces) that
/// touches one line only: the word it changes when it replaces one word by one, with the new word,
/// else that line, with its new text. `None` when it crosses lines (the paragraph is rewrapped).
fn scanned_change(
    doc: &Document,
    page: usize,
    lines: &[TextLine],
    b: &TextBlock,
    new: &str,
) -> Result<Option<(crate::scan::Target, String)>, EditError> {
    let crop = page_dict(doc, page)?.crop(doc);
    let Some((li, line_text, _)) = one_line_change(lines, b, new, crop) else { return Ok(None) };
    let Some(line) = lines.get(li) else { return Ok(None) };
    let old: Vec<&str> = line.text.split_whitespace().collect();
    let now: Vec<&str> = line_text.split_whitespace().collect();
    if old.len() == now.len() {
        let changed: Vec<(usize, &str)> = old.iter().zip(&now).enumerate().filter(|(_, (a, b))| a != b).map(|(i, (_, b))| (i, *b)).collect();
        if let [(k, word)] = changed.as_slice()
            && let Some(words) = crate::scan::word_range(line, *k)
        {
            return Ok(Some((crate::scan::Target::Word { line: li, words }, (*word).to_string())));
        }
    }
    Ok(Some((crate::scan::Target::Line(li), line_text)))
}

/// `draft` (a paragraph's words separated by single spaces) laid onto `editor` (the paragraph's
/// rows, separated by newlines): the common start and end keep `editor`'s own characters, row
/// breaks included, and only the middle that differs is taken from `draft`. Any two runs of
/// whitespace match.
fn with_rows(editor: &str, draft: &str) -> String {
    let old: Vec<char> = editor.chars().collect();
    let new: Vec<char> = draft.chars().collect();
    let same = |a: char, b: char| a == b || paragraph_separator(a) && paragraph_separator(b);
    // Common start: whitespace runs on either side match each other.
    let (mut i, mut j) = (0usize, 0usize);
    while let (Some(&a), Some(&b)) = (old.get(i), new.get(j)) {
        if paragraph_separator(a) && paragraph_separator(b) {
            while old.get(i).is_some_and(|c| paragraph_separator(*c)) {
                i += 1;
            }
            while new.get(j).is_some_and(|c| paragraph_separator(*c)) {
                j += 1;
            }
        } else if same(a, b) {
            i += 1;
            j += 1;
        } else {
            break;
        }
    }
    // Common end, not overlapping the start.
    let (mut k, mut l) = (old.len(), new.len());
    let space_before = |v: &[char], at: usize| at.checked_sub(1).and_then(|p| v.get(p)).is_some_and(|c| paragraph_separator(*c));
    while k > i && l > j {
        let (Some(&a), Some(&b)) = (old.get(k - 1), new.get(l - 1)) else { break };
        if paragraph_separator(a) && paragraph_separator(b) {
            while k > i && space_before(&old, k) {
                k -= 1;
            }
            while l > j && space_before(&new, l) {
                l -= 1;
            }
        } else if same(a, b) {
            k -= 1;
            l -= 1;
        } else {
            break;
        }
    }
    let mut out: String = old.get(..i).unwrap_or_default().iter().collect();
    out.extend(new.get(j..l).unwrap_or_default());
    out.extend(old.get(k..).unwrap_or_default());
    out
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
    // A number moves vertical text down, horizontal text back (§9.4.3).
    let d = if s.vertical { -s.state.size } else { s.state.size * s.state.scale };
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
    let fonts = font_resources(doc, &res);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let shown = interpret(doc, &ops, &fonts, &mut HashMap::new(), &mut Carry::new(), None, false);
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

    #[test]
    fn hebrew_and_japanese_fallback_shards_are_recognized_as_ours() {
        static HEBR: &[&str] = &["Hebr"];
        let face = CraftFont { family: "FakeHebrew", style: "Regular", scripts: HEBR, bytes: b"" };
        let glyph = |code, ch| Type3Glyph { code, ch, path: b"0 0 0 0 0 0 d1\nf\n".to_vec(), width: 0.5 };
        let mut doc = Document::new_empty();
        let mut fonts = Dict::new();
        // A replacement split across two Hebrew fonts, then one Japanese font.
        let he = add_type3_font(&mut doc, &mut fonts, &face, true, vec![glyph(1, 'א')]);
        let he1 = add_type3_font(&mut doc, &mut fonts, &face, true, vec![glyph(1, 'ב')]);
        let jp = add_type3_font(&mut doc, &mut fonts, &face, false, vec![glyph(1, 'あ')]);
        assert_eq!([he.as_str(), he1.as_str(), jp.as_str()], ["PCHe", "PCHe1", "PCJp"]);
        for name in [&he, &he1, &jp] {
            let font = fonts.get(name.as_bytes()).and_then(Object::as_dict).cloned().unwrap_or_default();
            assert!(is_type3_fallback(&font), "{name} isn't recognized as a generated fallback font");
        }
        // Someone else's Type 3 font is not ours.
        let mut other = Dict::new();
        other.set(b"Subtype".to_vec(), Object::name("Type3"));
        other.set(b"Name".to_vec(), Object::name("PCHebrewX"));
        assert!(!is_type3_fallback(&other));
    }
}
