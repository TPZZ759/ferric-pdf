//! Edit a line by patching the operators that show it. Words that stay keep their glyph codes,
//! their kerning and every text-state operator around them (spacing, scaling, rise, render mode,
//! colour, font and size, which may change from run to run); only the strings that change are
//! rewritten, new words take the style of the run they are typed into, and every other operator
//! of the page stays byte for byte. An unchanged line changes nothing.
//!
//! Vertical lines are patched too: in a font written vertically (`/WMode 1`) advances run down
//! the column, and a column retyped with as many characters keeps every glyph in its place
//! ([`patch_slots`]). A word moved here from another run may be drawn in the fonts it was drawn in
//! ([`WordFont::more`]), and spaces drawn on their own that a longer word runs over go to its end.
//!
//! A patch is refused (`None`, and the caller rewrites the line instead) when the line runs right
//! to left and needs shaping, when a new word needs a glyph no font of its run (or the page, for a
//! moved word) has, when the text it reads would not round-trip, or when a longer run would run
//! into text placed after it.

use std::collections::HashMap;
use std::ops::Range;

use pdfcraft_content::Op;
use pdfcraft_cos::{Object, PdfString};

use super::spacing::{self, Spacing};
use super::{Shown, TextLine, own_encode};
use crate::geometry::{self, Frame};

/// What patching a line does.
pub(super) enum Patch {
    /// The new text is the line's own: nothing changes.
    Same,
    /// New operators for some of the page's operators (by index), and where the line then ends
    /// (along its baseline from where the line starts, in user-space lengths).
    Ops { edits: HashMap<usize, Vec<Op>>, right: Option<f64> },
}

#[derive(Clone, Debug)]
enum Kind {
    /// A glyph: its code's bytes in a string operand.
    Glyph(Vec<u8>),
    /// A TJ adjustment (the original operand, kept as written).
    Number(Object),
    /// The gap between two operators of the line, read as a space.
    Join,
    /// Text typed in, shown in the run of operator `op`.
    New,
    /// A font switch inside an operator (`Tf`): a word its run's font can't show is set in
    /// another one, then the run's font comes back.
    Font(String, f64),
}

#[derive(Clone, Debug)]
struct Unit {
    /// The operator it belongs to (for a join, the one it precedes).
    op: usize,
    kind: Kind,
    text: String,
    /// Advance in text space (scaled horizontally), for glyphs and numbers.
    adv: f64,
    /// Where it starts along the line's baseline (user-space length from the line's start), for
    /// the units the line showed.
    x: f64,
    /// Drawn inside an `/ActualText` span: what it reads comes from the span, so its glyphs can't
    /// change and new text can't go into its operator.
    locked: bool,
    /// The span's marked-content operators (`BDC`, `EMC`), for a unit inside one.
    span: Option<(usize, usize)>,
    /// The edit (a run of deleted and inserted words between kept ones) it belongs to.
    region: Option<usize>,
    /// Its index in the line's units, for units the line showed.
    src: Option<usize>,
}

impl Unit {
    fn new(op: usize, kind: Kind, text: String, adv: f64) -> Unit {
        Unit { op, kind, text, adv, x: 0.0, locked: false, span: None, region: None, src: None }
    }

    fn is_space(&self) -> bool {
        matches!(self.kind, Kind::Join) || !self.text.is_empty() && self.text.chars().all(char::is_whitespace)
    }

    fn is_kern(&self) -> bool {
        matches!(self.kind, Kind::Number(_)) && self.text.is_empty()
    }
}

/// The run state at an operator: font, size, spacing and scaling.
struct Run<'a> {
    shown: &'a Shown,
}

impl Run<'_> {
    /// How far `bytes` move the text position along the run (down it, for a font written
    /// vertically: spacing then moves it back up, as `interpret` reads it).
    fn advance(&self, bytes: &[u8]) -> f64 {
        let ts = &self.shown.state;
        let Some((_, m)) = &ts.font else { return 0.0 };
        let spacing = |c: u32, l: usize| ts.char_spacing + if m.is_space(c, l) { ts.word_spacing } else { 0.0 };
        if self.shown.vertical {
            return m.codes(bytes).iter().map(|(c, l)| m.vertical_advance(*c) * ts.size - spacing(*c, *l)).sum();
        }
        m.codes(bytes).iter().map(|(c, l)| (m.width(*c) * ts.size + spacing(*c, *l)) * ts.scale).sum()
    }

    /// The text-space unit of a `TJ` number along the run: a number moves horizontal text back,
    /// vertical text on down the page (ISO 32000-2 §9.4.3).
    fn number_unit(&self) -> f64 {
        let ts = &self.shown.state;
        if self.shown.vertical { -ts.size / 1000.0 } else { ts.size * ts.scale / 1000.0 }
    }

    fn number_advance(&self, n: f64) -> f64 {
        -n * self.number_unit()
    }

    /// The `TJ` number that moves the text position by `user` along the baseline (user space).
    fn number_for(&self, user: f64) -> Option<f64> {
        let d = self.number_unit() * 1000.0 * self.shown.frame.kx;
        let n = -user * 1000.0 / d;
        (d.abs() > 1e-9 && n.is_finite()).then_some(n)
    }
}

/// Operators that move the text position to a new place (the operators after them don't flow on
/// from the ones before).
pub(super) fn positions(op: &Op) -> bool {
    matches!(op.op.as_slice(), b"Td" | b"TD" | b"Tm" | b"T*" | b"'" | b"\"" | b"BT" | b"ET")
}

/// Whether the next operator after `oi` that shows text (in the same text object) is drawn on
/// from where `oi` ends: no operator placing text comes between them.
fn flows_on_after(ops: &[Op], oi: usize) -> bool {
    let rest = ops.get(oi.saturating_add(1)..).unwrap_or_default();
    rest.iter().find(|op| positions(op) || op.is("Tj") || op.is("TJ")).is_some_and(|op| op.is("Tj") || op.is("TJ"))
}

fn marked_content(op: &Op) -> bool {
    matches!(op.op.as_slice(), b"BDC" | b"BMC" | b"EMC")
}

/// Glyphs and numbers of one show operator, as `interpret` reads them: a TJ number that moves
/// on by more than a fifth of the size reads as a space (unless the run's text already ends in one).
fn op_units(oi: usize, op: &Op, run: &Run, out: &mut Vec<Unit>) -> Option<()> {
    let ts = &run.shown.state;
    let (_, m) = ts.font.as_ref()?;
    let pieces: Vec<Object> = match op.op.as_slice() {
        b"TJ" => op.operands.first().and_then(Object::as_array).cloned().unwrap_or_default(),
        _ => op.operands.last().cloned().into_iter().collect(),
    };
    let mut text = String::new();
    for p in &pieces {
        match p {
            Object::String(s) => {
                let mut at = 0usize;
                for (code, len) in m.codes(&s.bytes) {
                    let bytes = s.bytes.get(at..at.checked_add(len)?)?.to_vec();
                    at += len;
                    // A code without a meaning shows a glyph but reads as nothing (as in text_lines).
                    // Characters that stand in for others (ligatures, presentation forms) read as
                    // what they stand for, as text_lines reads them.
                    let t = m.text_of(code).map(|t| crate::bidi::normalize(&t)).unwrap_or_default();
                    text.push_str(&t);
                    let adv = run.advance(&bytes);
                    out.push(Unit::new(oi, Kind::Glyph(bytes), t, adv));
                }
            }
            other => {
                let n = other.as_f64()?;
                let adv = run.number_advance(n);
                let space = adv > ts.size * 0.2 && !text.ends_with(' ');
                if space {
                    text.push(' ');
                }
                out.push(Unit::new(oi, Kind::Number(other.clone()), if space { " ".into() } else { String::new() }, adv));
            }
        }
    }
    Some(())
}

/// The line's show operators inside an `/ActualText` span (between a marked-content operator the
/// line took in and its `EMC`), with the span's text for the first of them.
fn actual_text_ops(line: &TextLine, ops: &[Op]) -> HashMap<usize, (Option<String>, (usize, usize))> {
    let mut marks: Vec<usize> = line.ops.iter().copied().filter(|i| ops.get(*i).is_some_and(marked_content)).collect();
    marks.sort_unstable();
    let mut out = HashMap::new();
    let mut open: Option<usize> = None;
    for i in marks {
        if ops.get(i).is_some_and(|o| o.is("EMC")) {
            let Some(o) = open.take() else { continue };
            let actual = ops.get(o).and_then(|op| op.operands.get(1)).and_then(Object::as_dict).and_then(|d| match d.get(b"ActualText") {
                Some(Object::String(t)) => Some(t.to_text()),
                _ => None,
            });
            let mut inside: Vec<usize> =
                line.ops.iter().copied().filter(|k| *k > o && *k < i && ops.get(*k).is_some_and(|op| !marked_content(op))).collect();
            inside.sort_unstable();
            for (n, k) in inside.into_iter().enumerate() {
                out.insert(k, (if n == 0 { Some(actual.clone().unwrap_or_default()) } else { None }, (o, i)));
            }
        } else {
            open = Some(i);
        }
    }
    out
}

/// A line's units, in order, with the gaps `text_lines` reads as spaces between its operators.
fn line_units(line: &TextLine, ops: &[Op], shown: &HashMap<usize, &Shown>) -> Option<Vec<Unit>> {
    let mut units = Vec::new();
    let mut text = String::new();
    let mut last: Option<(Frame, f64)> = None; // the previous run's frame and size
    let locked = actual_text_ops(line, ops);
    // As text_lines reads it: recognised (invisible) text draws a word per operator, so any gap is
    // a space there.
    let space = if line.invisible { line.size * 0.05 } else { line.size * 0.2 };
    for &oi in &line.ops {
        let op = ops.get(oi)?;
        let Some(s) = shown.get(&oi).copied() else {
            // The marked-content operators of an `/ActualText` span the line was read through.
            if marked_content(op) {
                continue;
            }
            return None;
        };
        if let Some((prev, size)) = last {
            let gap = geometry::continues(&prev, &s.frame, size).unwrap_or(0.0);
            if gap > space && !text.ends_with(' ') && !s.text.starts_with(' ') {
                units.push(Unit::new(oi, Kind::Join, " ".into(), 0.0));
                text.push(' ');
            }
        }
        let before = units.len();
        op_units(oi, op, &Run { shown: s }, &mut units)?;
        let mut x = line.origin.frame.coords(s.frame.origin).0;
        // An /ActualText span reads as its text (on its first operator), not as its glyphs.
        let span = locked.get(&oi);
        for (n, u) in units.get_mut(before..).unwrap_or_default().iter_mut().enumerate() {
            if let Some((actual, marks)) = span {
                u.span = Some(*marks);
                u.text = match actual {
                    Some(t) if n == 0 => t.clone(),
                    _ => String::new(),
                };
                u.locked = true;
            }
            text.push_str(&u.text);
            u.x = x;
            x += u.adv * s.frame.kx;
        }
        last = Some((s.frame, s.size.max(1.0)));
    }
    for (i, u) in units.iter_mut().enumerate() {
        u.src = Some(i);
    }
    Some(units)
}

/// A word as a line draws it: each glyph's code bytes and what it reads as.
pub(super) type DrawnWord = Vec<(Vec<u8>, String)>;

/// The words of `line` as it draws them (left to right, as the page places them): each word's
/// glyphs, their code bytes and what each reads as. `None` when the line's operators can't be read.
pub(super) fn line_words(line: &TextLine, ops: &[Op], shown: &HashMap<usize, &Shown>) -> Option<Vec<DrawnWord>> {
    let mut words: Vec<DrawnWord> = vec![Vec::new()];
    for u in line_units(line, ops, shown)? {
        match u.kind {
            Kind::Glyph(bytes) if !u.locked && !u.text.trim().is_empty() => {
                if let Some(w) = words.last_mut() {
                    w.push((bytes, u.text));
                }
            }
            _ if u.is_space() || u.locked => words.push(Vec::new()),
            _ => {}
        }
    }
    words.retain(|w| !w.is_empty());
    Some(words)
}

/// Words and the spaces between them: unit ranges, whether it is a space, and its text.
fn unit_tokens(units: &[Unit]) -> Vec<(Range<usize>, bool, String)> {
    let mut out: Vec<(Range<usize>, bool, String)> = Vec::new();
    for (i, u) in units.iter().enumerate() {
        let space = u.is_space();
        match out.last_mut() {
            // Kerning joins whatever it follows, and so do the rest of an /ActualText span's glyphs
            // (the span reads as its first one) and glyphs that read as nothing (codes without a
            // meaning): no word typed in can match them, so on their own they would go.
            Some(t) if u.is_kern() || u.text.is_empty() && (u.locked || matches!(u.kind, Kind::Glyph(_))) || t.1 == space => {
                t.0.end = i + 1;
                t.2.push_str(&u.text);
            }
            _ => out.push((i..i + 1, space && !u.is_kern(), u.text.clone())),
        }
    }
    out
}

pub(super) fn text_tokens(s: &str) -> Vec<(bool, String)> {
    let mut out: Vec<(bool, String)> = Vec::new();
    for c in s.chars() {
        let space = c.is_whitespace();
        match out.last_mut() {
            Some(t) if t.0 == space => t.1.push(c),
            _ => out.push((space, c.to_string())),
        }
    }
    out
}

/// How a sequence of old tokens becomes the new ones.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Keep(usize),
    Delete(usize),
    Insert(usize),
}

/// A shortest edit script between two token lists (spaces match any spaces). Long lists use the
/// common prefix and suffix only.
fn diff(a: &[(bool, &str)], b: &[(bool, &str)]) -> Vec<Step> {
    let eq = |x: &(bool, &str), y: &(bool, &str)| x.0 == y.0 && (x.0 || x.1 == y.1);
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && eq(&a[pre], &b[pre]) {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && eq(&a[a.len() - 1 - suf], &b[b.len() - 1 - suf]) {
        suf += 1;
    }
    let (am, bm) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let mut steps: Vec<Step> = (0..pre).map(Step::Keep).collect();
    if am.len().saturating_mul(bm.len()) <= 250_000 {
        // Longest common subsequence of the middles.
        let (n, m) = (am.len(), bm.len());
        let mut t = vec![0u32; (n + 1) * (m + 1)];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                t[i * (m + 1) + j] =
                    if eq(&am[i], &bm[j]) { t[(i + 1) * (m + 1) + j + 1] + 1 } else { t[(i + 1) * (m + 1) + j].max(t[i * (m + 1) + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && eq(&am[i], &bm[j]) {
                steps.push(Step::Keep(pre + i));
                i += 1;
                j += 1;
            } else if j < m && (i == n || t[i * (m + 1) + j + 1] >= t[(i + 1) * (m + 1) + j]) {
                steps.push(Step::Insert(pre + j));
                j += 1;
            } else {
                steps.push(Step::Delete(pre + i));
                i += 1;
            }
        }
    } else {
        steps.extend((pre..a.len() - suf).map(Step::Delete));
        steps.extend((pre..b.len() - suf).map(Step::Insert));
    }
    steps.extend((a.len() - suf..a.len()).map(Step::Keep));
    steps
}

/// A word typed in: its place in the edit's units, its region, its glyph codes, its units' range
/// once encoded, and whether the font's kerning set it.
type NewWord = (usize, usize, Vec<Vec<u8>>, Range<usize>, bool);

/// Pair kerning of the page's fonts by resource name: codes → adjustment in em (see
/// [`pdfcraft_fonts::kerning`]).
pub(super) type Kerning = HashMap<Vec<u8>, Box<dyn Fn(u32, u32) -> f64>>;

/// A word set in another font than its run's (that font lacks a glyph of it): the font's
/// resource name and size, and each glyph's code bytes and advance in em.
pub(super) struct WordFont {
    /// Whether the font is written vertically (only such a font can stand in a vertical run).
    pub(super) vertical: bool,
    pub(super) name: String,
    pub(super) size: f64,
    pub(super) glyphs: Vec<(Vec<u8>, f64)>,
    /// The rest of the word, in further fonts (a word moved here keeps the fonts it was drawn in).
    pub(super) more: Vec<WordFont>,
}

/// Finds a font for a word its run (`Shown`) can't show; `None` when there is none.
pub(super) type WordFallback<'a> = &'a mut dyn FnMut(&Shown, &str) -> Option<WordFont>;

/// What a patch sets new glyphs by: the page's own spacing and its fonts' kerning.
pub(super) struct Context<'a> {
    pub(super) spacing: &'a Spacing,
    pub(super) kerning: &'a Kerning,
    /// Whether runs placed after a word that changed width move along with it (keeping their gap)
    /// instead of refusing the patch: the caller moves the rest of the row too.
    pub(super) push_along: bool,
}

/// Patch `line` (one of `text_lines`) to read `new`. `ops` are the page's operators (its streams
/// parsed joined) and `shown` what `interpret` read from them. `Err` says why it can't be patched.
pub(super) fn patch_line(
    line: &TextLine,
    new: &str,
    ops: &[Op],
    shown: &[Shown],
    cx: &Context,
    fallback: WordFallback,
) -> Result<Patch, &'static str> {
    let by_op: HashMap<usize, &Shown> = shown.iter().map(|s| (s.op, s)).collect();
    // A vertical line retyped with as many characters: each glyph keeps its place (a column of
    // characters each placed on its own, the page's own spacing between them). Otherwise only a
    // line in a font written vertically is patched, as horizontal lines are.
    if line.vertical {
        let slots = patch_slots(line, new, ops, shown, &by_op);
        if slots.is_ok() || !line.ops.iter().filter_map(|oi| by_op.get(oi)).all(|s| s.vertical) {
            return slots;
        }
    }
    // Right-to-left text is compared and patched as drawn (display order, see `bidi`). Scripts
    // whose letters join (Arabic) and Hebrew points need shaping: those lines are rewritten.
    let bidi = line.rtl || line.text.chars().any(crate::bidi::is_rtl) || new.chars().any(crate::bidi::is_rtl);
    let joined = |s: &str| s.chars().any(|c| crate::bidi::is_rtl(c) && !crate::bidi::is_hebrew(c) || crate::bidi::is_hebrew_mark(c));
    if bidi && (joined(&line.text) || joined(new)) {
        return Err("right-to-left text that needs shaping");
    }
    let (line_text, new_visual) =
        if bidi { (crate::bidi::to_visual(&line.text), crate::bidi::to_visual(new)) } else { (line.text.clone(), new.to_owned()) };
    let new = new_visual.as_str();
    // Below, any space matches any space and a new one is set as a plain space (a glyph or a gap).
    // A different space the line doesn't have (an ideographic or a no-break space) would read back
    // as a plain one and lose its width: that line is rewritten instead.
    if new.chars().any(|c| c.is_whitespace() && c != ' ' && !line_text.contains(c)) {
        return Err("a space other than the plain one");
    }
    let units = line_units(line, ops, &by_op).ok_or("the line's operators can't be read")?;
    let old: String = units.iter().map(|u| u.text.as_str()).collect();
    if old != line_text {
        return Err("the line's text doesn't round-trip");
    }
    let old_tokens = unit_tokens(&units);
    let new_tokens = text_tokens(new);
    let a: Vec<(bool, &str)> = old_tokens.iter().map(|t| (t.1, t.2.as_str())).collect();
    let b: Vec<(bool, &str)> = new_tokens.iter().map(|t| (t.0, t.1.as_str())).collect();
    let steps = diff(&a, &b);
    if steps.iter().all(|s| matches!(s, Step::Keep(_))) {
        return Ok(Patch::Same);
    }
    let tokens = Tokens { units: &units, old: &old_tokens, new: &new_tokens };
    let first = patch_steps(line, ops, shown, cx, &mut *fallback, &by_op, &tokens, &steps);
    // Words rearranged (two swapped): the shortest edit script keeps one of them and moves the
    // other into a run it wasn't in, which may not fit there. Set word for word in place instead,
    // each word in the run of the one it replaces.
    let result = match (first, in_place(&a, &b)) {
        (Err(e), Some(again)) if again != steps => patch_steps(line, ops, shown, cx, fallback, &by_op, &tokens, &again).map_err(|_| e),
        (result, _) => result,
    };
    // A word drawn a glyph per placed operator (kerned by moves) and retyped with as many letters,
    // whose new letters set together don't fit before what follows: each new letter takes the
    // place of the old one, and nothing else moves.
    match result {
        Err(e) if !bidi => patch_slots(line, new, ops, shown, &by_op).map_err(|_| e),
        result => result,
    }
}

/// A line's units with its old words and spaces, and the new ones.
struct Tokens<'a> {
    units: &'a [Unit],
    old: &'a [(Range<usize>, bool, String)],
    new: &'a [(bool, String)],
}

/// The edit script that replaces each token by the one in its place (`None` unless both lists
/// have their words and spaces in the same places).
fn in_place(a: &[(bool, &str)], b: &[(bool, &str)]) -> Option<Vec<Step>> {
    if a.len() != b.len() || a.iter().zip(b).any(|(x, y)| x.0 != y.0) {
        return None;
    }
    let mut steps = Vec::new();
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        if x.0 || x.1 == y.1 {
            steps.push(Step::Keep(i));
        } else {
            steps.push(Step::Delete(i));
            steps.push(Step::Insert(i));
        }
    }
    Some(steps)
}

/// [`patch_line`] with the edit script `steps` from the line's tokens to the new ones.
#[allow(clippy::too_many_arguments)]
fn patch_steps(
    line: &TextLine,
    ops: &[Op],
    shown: &[Shown],
    cx: &Context,
    fallback: WordFallback,
    by_op: &HashMap<usize, &Shown>,
    tokens: &Tokens,
    steps: &[Step],
) -> Result<Patch, &'static str> {
    let (units, old_tokens, new_tokens) = (tokens.units, tokens.old, tokens.new);
    // The units the line will show, in order.
    let mut seq: Vec<Unit> = Vec::new();
    let mut deleted: Vec<Range<usize>> = Vec::new();
    // Which edit (a run of deleted and inserted tokens between kept ones) each deleted unit was in.
    let mut deleted_region: HashMap<usize, usize> = HashMap::new();
    // Where the words being replaced started: text typed in their place goes there.
    let mut replaced: Option<usize> = None;
    // Adjustments after the last glyph of a replaced word: they place what follows, so they go
    // after the text typed in its place.
    let mut trail: Vec<Unit> = Vec::new();
    let mut region = 0usize;
    let mut in_region = false;
    // /ActualText spans deleted whole.
    let mut gone_spans: Vec<(usize, usize)> = Vec::new();
    for step in steps {
        if matches!(step, Step::Keep(_)) {
            replaced = None;
            seq.append(&mut trail);
            if in_region {
                region += 1;
                in_region = false;
            }
        } else {
            in_region = true;
        }
        match *step {
            Step::Keep(i) => seq.extend(old_tokens.get(i).map(|t| t.0.clone()).into_iter().flatten().filter_map(|u| units.get(u).cloned())),
            Step::Delete(i) => {
                let range = old_tokens.get(i).ok_or("bad edit script")?.0.clone();
                let token = units.get(range.clone()).unwrap_or_default();
                // A gap between operators is where the second one was placed: it can't be removed.
                if token.iter().any(|u| matches!(u.kind, Kind::Join)) {
                    return Err("a gap between two runs would go");
                }
                // Adjustments that read as nothing (a TJ that starts by moving the text) position
                // what follows: they stay.
                if token.iter().all(Unit::is_kern) {
                    seq.extend(token.iter().cloned());
                    continue;
                }
                // What an /ActualText span reads can't be changed glyph by glyph; a span the word
                // holds whole goes with it (its marked-content operators too).
                for span in token.iter().filter_map(|u| u.span) {
                    let inside = |u: &&Unit| u.span == Some(span) && matches!(u.kind, Kind::Glyph(_));
                    if units.iter().filter(inside).any(|u| u.src.is_none_or(|s| !range.contains(&s))) {
                        return Err("an /ActualText span would change");
                    }
                    if !gone_spans.contains(&span) {
                        gone_spans.push(span);
                    }
                }
                if replaced.is_none() {
                    replaced = token.iter().find(|u| matches!(u.kind, Kind::Glyph(_))).map(|u| u.op);
                }
                // Adjustments before its first glyph or after its last one stay.
                let first = token.iter().position(|u| !u.is_kern()).unwrap_or(0);
                let last = token.iter().rposition(|u| !u.is_kern()).map_or(token.len(), |l| l + 1);
                seq.extend(token.get(..first).unwrap_or_default().iter().cloned());
                trail.extend(token.get(last..).unwrap_or_default().iter().cloned());
                let gone = range.start + first..range.start + last.max(first);
                deleted_region.extend(gone.clone().map(|u| (u, region)));
                deleted.push(gone);
            }
            Step::Insert(j) => {
                let text = new_tokens.get(j).ok_or("bad edit script")?.1.clone();
                let mut u = Unit::new(replaced.unwrap_or(usize::MAX), Kind::New, text, 0.0);
                u.region = Some(region);
                seq.push(u);
            }
        }
    }
    seq.append(&mut trail);
    // Text typed before the words it replaces are deleted goes where they started too.
    let mut region_host: HashMap<usize, usize> = HashMap::new();
    let mut gone: Vec<(usize, usize)> = deleted_region.iter().map(|(u, r)| (*u, *r)).collect();
    gone.sort_unstable();
    for (u, r) in gone {
        if let Some(unit) = units.get(u).filter(|x| matches!(x.kind, Kind::Glyph(_))) {
            region_host.entry(r).or_insert(unit.op);
        }
    }
    for u in seq.iter_mut().filter(|u| matches!(u.kind, Kind::New) && u.op == usize::MAX) {
        if let Some(h) = u.region.and_then(|r| region_host.get(&r)) {
            u.op = *h;
        }
    }
    // New text goes where the words it replaces started, else in the run it is typed after (after a
    // gap between operators, the run that starts there); at the very start, the first run. Never into
    // an /ActualText span that stays (one replaced whole loses its /ActualText, see below).
    let mut host = units.iter().find(|u| !u.locked).map(|u| u.op);
    for u in &mut seq {
        if matches!(u.kind, Kind::New) {
            if u.op == usize::MAX {
                u.op = host.ok_or("every run of the line is an /ActualText span")?;
            }
            host = Some(u.op);
        } else if !u.locked {
            host = Some(u.op);
        }
    }
    // For each span replaced whole that held exactly the words of one edit, that edit's new text.
    let mut span_text: HashMap<(usize, usize), String> = HashMap::new();
    for span in &gone_spans {
        let mine = |x: &Unit| x.span == Some(*span) && matches!(x.kind, Kind::Glyph(_));
        let regions: Vec<usize> = units.iter().filter(|x| mine(x)).filter_map(|x| x.src.and_then(|s| deleted_region.get(&s)).copied()).collect();
        let Some(&r) = regions.first() else { continue };
        let exact = regions.iter().all(|x| *x == r)
            && units.iter().filter(|x| matches!(x.kind, Kind::Glyph(_)) && x.src.and_then(|s| deleted_region.get(&s)) == Some(&r)).all(mine);
        if exact {
            let new: String = seq.iter().filter(|u| matches!(u.kind, Kind::New) && u.region == Some(r)).map(|u| u.text.as_str()).collect();
            span_text.insert(*span, new.trim().to_string());
        }
    }
    // Spaces typed in: a space glyph when the line draws its spaces as glyphs, else a TJ gap the
    // size of the line's own word gaps.
    let glyph_spaces = units.iter().any(|u| matches!(u.kind, Kind::Glyph(_)) && u.text == " ");
    let mut gaps: Vec<f64> = units.iter().filter(|u| matches!(u.kind, Kind::Number(_)) && u.text == " ").filter_map(number).collect();
    gaps.sort_by(f64::total_cmp);
    let gap = gaps.get(gaps.len() / 2).copied();
    // Letters typed in are tracked like the words they replace (else like the line's words): the
    // average TJ adjustment between two glyphs of a word, when the page's own spacing and the
    // font's kerning say nothing about the pair.
    let word_ranges: Vec<Range<usize>> = old_tokens
        .iter()
        .filter(|t| !t.1 && t.2.chars().any(char::is_alphabetic) && t.2.chars().all(char::is_alphanumeric))
        .map(|t| t.0.clone())
        .collect();
    let tracking = average_tracking(units, &deleted).or_else(|| average_tracking(units, &word_ranges)).unwrap_or(0.0);
    // Line operators that don't flow on from the one before (placed with Td, Tm, ...).
    let mut placed: Vec<usize> = Vec::new();
    let mut prev_op: Option<usize> = None;
    for &oi in line.ops.iter().filter(|oi| by_op.contains_key(oi)) {
        if prev_op.is_some_and(|p| ops.get(p + 1..oi).unwrap_or_default().iter().any(positions)) {
            placed.push(oi);
        }
        prev_op = Some(oi);
    }
    // Encode the new text in its run's font.
    // A character is shown with the code the line itself shows it with, else the one the page
    // first shows it with in that font, else the font's own: a font may have two glyphs for one
    // character (Chrome's synthetic small capitals map capital glyphs to lowercase letters).
    let mut by_font = used_codes(ops, shown);
    for u in units.iter().filter(|u| !u.locked) {
        let (Kind::Glyph(bytes), Some(s)) = (&u.kind, by_op.get(&u.op)) else { continue };
        let mut chars = u.text.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            by_font.entry(s.font.clone()).or_default().insert(c, bytes.clone());
        }
    }
    let used: HashMap<usize, &HashMap<char, Vec<u8>>> = line.ops.iter().filter_map(|oi| Some((*oi, by_font.get(&by_op.get(oi)?.font)?))).collect();
    // Extra adjustment between the new glyphs of an operator, to make a word fit before text placed
    // after it (another attempt, once per operator).
    let mut squeeze: HashMap<usize, f64> = HashMap::new();
    // A word made of the glyphs of the word it replaces (retyped, rearranged) takes the room that word
    // took: its advances are the same, and what the page shows of its spacing (rounded positions)
    // can't tell the new pairs apart. The extra adjustment per pair, per new word (by its place in
    // `seq`), found in a second attempt.
    // Words their run's font can't show, set in another font (found once, before the attempts).
    let mut other_font: HashMap<usize, WordFont> = HashMap::new();
    for (si, u) in seq.iter().enumerate() {
        if !matches!(u.kind, Kind::New) || u.text.chars().all(char::is_whitespace) {
            continue;
        }
        let Some(s) = by_op.get(&u.op).copied() else { continue };
        let Some((_, m)) = s.state.font.as_ref() else { continue };
        if encode(m, used.get(&u.op), &u.text).is_none() {
            let word = fallback(s, &u.text)
                .filter(|w| w.vertical == s.vertical && w.more.iter().all(|m| m.vertical == s.vertical))
                .ok_or("the run's font lacks a glyph")?;
            other_font.insert(si, word);
        }
    }
    let mut same_room: HashMap<usize, f64> = HashMap::new();
    let mut evened = false;
    for _ in 0..8 {
        let mut encoded: Vec<Unit> = Vec::with_capacity(seq.len());
        // New glyph pairs per operator (what a squeeze is spread over).
        let mut new_pairs: HashMap<usize, usize> = HashMap::new();
        // Per new word: its place in `seq`, its region, its glyph codes, its units' range in
        // `encoded`, and whether the font's kerning set it.
        let mut words: Vec<NewWord> = Vec::new();
        for (si, u) in seq.iter().enumerate() {
            if !matches!(u.kind, Kind::New) {
                encoded.push(u.clone());
                continue;
            }
            let run = Run { shown: by_op.get(&u.op).ok_or("a run without its state")? };
            let (_, m) = run.shown.state.font.as_ref().ok_or("a run without a font")?;
            let begin = encoded.len();
            let mut push = |kind: Kind, text: String, adv: f64| {
                let mut n = Unit::new(u.op, kind, text, adv);
                n.region = u.region;
                encoded.push(n);
            };
            if u.text.chars().all(char::is_whitespace) {
                let as_glyph = (glyph_spaces || gap.is_none()).then(|| encode(m, used.get(&u.op), " ")).flatten();
                match as_glyph {
                    Some(bytes) => {
                        for _ in u.text.chars() {
                            push(Kind::Glyph(bytes.clone()), " ".into(), run.advance(&bytes));
                        }
                    }
                    None => {
                        let n = gap.unwrap_or(-250.0);
                        push(Kind::Number(pdfcraft_content::num(n)), " ".into(), run.number_advance(n));
                    }
                }
                continue;
            }
            if let Some(word) = other_font.get(&si) {
                // Set in the other font at its size, then the run's own font again.
                let ts = &run.shown.state;
                let own = ts.font.as_ref().map(|(name, _)| String::from_utf8_lossy(name).into_owned()).unwrap_or_default();
                let mut n = 0usize;
                for segment in std::iter::once(word).chain(&word.more) {
                    push(Kind::Font(segment.name.clone(), segment.size), String::new(), 0.0);
                    for (g, em) in &segment.glyphs {
                        if n > 0 && tracking.abs() >= 0.5 {
                            push(
                                Kind::Number(pdfcraft_content::num(tracking)),
                                String::new(),
                                run.number_advance(tracking) * segment.size / ts.size.max(1e-9),
                            );
                        }
                        let adv =
                            if run.shown.vertical { em * segment.size - ts.char_spacing } else { (em * segment.size + ts.char_spacing) * ts.scale };
                        push(Kind::Glyph(g.clone()), String::new(), adv);
                        n += 1;
                    }
                }
                push(Kind::Font(own, ts.size), String::new(), 0.0);
                continue;
            }
            let bytes = encode(m, used.get(&u.op), &u.text).ok_or("the run's font lacks a glyph")?;
            let key = spacing::font_size(run.shown);
            let kern = cx.kerning.get(&run.shown.font).filter(|_| !run.shown.vertical);
            let kern_tracking = kern.and_then(|k| cx.spacing.follows_kerning(&key, &|a, b| k(a, b)));
            let extra = squeeze.get(&u.op).copied().unwrap_or(0.0) + same_room.get(&si).copied().unwrap_or(0.0);
            let mut glyphs: Vec<Vec<u8>> = Vec::new();
            // One unit per code, so advances add up per run.
            let mut at = 0usize;
            let mut prev: Option<u32> = None;
            for (code, len) in m.codes(&bytes) {
                let g = bytes.get(at..at + len).ok_or("bad encoding")?.to_vec();
                at += len;
                if let Some(a) = prev {
                    let kerned = || Some(-kern?(a, code) * 1000.0 + kern_tracking?);
                    // The page's own setting of this very pair, else the font's kerning when the page
                    // follows it and the font kerns the pair (what the page sets after the first glyph
                    // of the pair elsewhere says nothing about a kerned pair), else what the page sets
                    // after the first glyph, else the font's kerning, else the tracking.
                    let kerns_pair = kern.is_some_and(|k| k(a, code).abs() * 1000.0 >= 5.0) && kern_tracking.is_some();
                    let n = cx
                        .spacing
                        .pair(&key, a, code)
                        .or_else(|| kerned().filter(|_| kerns_pair))
                        .or_else(|| cx.spacing.after(&key, a))
                        .or_else(kerned)
                        .unwrap_or(tracking)
                        + extra;
                    *new_pairs.entry(u.op).or_insert(0) += 1;
                    if n.abs() >= 0.5 {
                        push(Kind::Number(pdfcraft_content::num(n)), String::new(), run.number_advance(n));
                    }
                }
                prev = Some(code);
                glyphs.push(g.clone());
                push(Kind::Glyph(g.clone()), String::new(), run.advance(&g));
            }
            if let Some(r) = u.region {
                words.push((si, r, glyphs, begin..encoded.len(), kern_tracking.is_some()));
            }
        }
        if !evened {
            evened = true;
            for (si, r, glyphs, range, kerned) in &words {
                // One word replacing one word of the same font, with the same glyphs.
                if *kerned || words.iter().filter(|w| w.1 == *r).count() != 1 {
                    continue;
                }
                let gone: Vec<&Unit> = units.iter().filter(|x| x.src.and_then(|s| deleted_region.get(&s)) == Some(r)).collect();
                let gone_glyphs: Vec<&Unit> = gone.iter().copied().filter(|x| matches!(x.kind, Kind::Glyph(_))).collect();
                let host = seq.get(*si).map(|u| u.op);
                let (Some(first), Some(last), Some(host)) = (gone_glyphs.first(), gone_glyphs.last(), host) else { continue };
                if gone.iter().any(|x| by_op.get(&x.op).map(|s| &s.font) != by_op.get(&host).map(|s| &s.font)) || gone.iter().any(|x| x.is_space()) {
                    continue;
                }
                let mut a: Vec<&[u8]> =
                    gone_glyphs.iter().filter_map(|x| if let Kind::Glyph(b) = &x.kind { Some(b.as_slice()) } else { None }).collect();
                let mut b: Vec<&[u8]> = glyphs.iter().map(Vec::as_slice).collect();
                a.sort_unstable();
                b.sort_unstable();
                let pairs = glyphs.len().saturating_sub(1);
                if a != b || pairs == 0 {
                    continue;
                }
                let Some(s) = by_op.get(&host) else { continue };
                let kx_last = by_op.get(&last.op).map_or(s.frame.kx, |l| l.frame.kx);
                let old_width = last.x + last.adv * kx_last - first.x;
                let new_width: f64 = encoded.get(range.clone()).unwrap_or_default().iter().map(|x| x.adv).sum::<f64>() * s.frame.kx;
                let Some(n) = (Run { shown: s }).number_for(old_width - new_width) else { continue };
                let per_pair = -n / pairs as f64;
                if per_pair.abs() >= 0.05 && per_pair.abs() <= 50.0 {
                    same_room.insert(*si, -per_pair);
                }
            }
            if !same_room.is_empty() {
                continue;
            }
        }
        // A word replacing glyphs at the start of an operator placed after the one its new text went
        // into (a word drawn in two pieces, "T", a move, then "ypography is the art"): what is left of
        // that operator would stay where the word's second piece was, so the move placing it goes
        // to the new word's end (user space, along the line).
        let mut moves: Vec<(usize, f64)> = Vec::new();
        for &b_op in &placed {
            let Some(first) = units.iter().find(|u| u.op == b_op && u.src.is_some_and(|s| deleted_region.contains_key(&s))) else { continue };
            let (Some(src), Some(r)) = (first.src, first.src.and_then(|s| deleted_region.get(&s)).copied()) else { continue };
            let new_text: Vec<&Unit> = encoded.iter().filter(|u| u.region == Some(r) && u.src.is_none()).collect();
            if new_text.is_empty() || new_text.iter().any(|u| u.op == b_op) {
                continue;
            }
            // Only glyphs at the operator's start went (the move shifts all of it), and some are left.
            let glyph = |u: &&Unit| u.op == b_op && matches!(u.kind, Kind::Glyph(_));
            if units.iter().filter(glyph).any(|u| u.src.is_some_and(|s| s < src))
                || !units.iter().filter(glyph).any(|u| u.src.is_some_and(|s| s > src && !deleted_region.contains_key(&s)))
            {
                continue;
            }
            let Some(start) = units.iter().find(|u| u.src.and_then(|s| deleted_region.get(&s)) == Some(&r)) else { continue };
            let host_kx = new_text.first().and_then(|u| by_op.get(&u.op)).map_or(1.0, |s| s.frame.kx);
            let new_end = start.x + new_text.iter().map(|u| u.adv).sum::<f64>() * host_kx;
            if (new_end - first.x).abs() > 1e-3 {
                moves.push((b_op, new_end - first.x));
            }
        }
        // Rebuild each operator whose units changed.
        let mut per_op: HashMap<usize, Vec<&Unit>> = HashMap::new();
        for u in &encoded {
            if !matches!(u.kind, Kind::Join) {
                per_op.entry(u.op).or_default().push(u);
            }
        }
        let mut edits: HashMap<usize, Vec<Op>> = HashMap::new();
        let mut advances: HashMap<usize, Option<f64>> = HashMap::new();
        // Each operator's advance as the page shows it.
        let mut olds: HashMap<usize, f64> = HashMap::new();
        let mut leads: HashMap<usize, f64> = HashMap::new();
        // Operators that show only spaces: nothing is drawn there for a word to run into.
        let mut blank: std::collections::HashSet<usize> = std::collections::HashSet::new();
        for &oi in line.ops.iter().filter(|oi| by_op.contains_key(oi)) {
            let now: Vec<&Unit> = per_op.remove(&oi).unwrap_or_default();
            if !now.is_empty() && now.iter().all(|u| u.is_space() || u.is_kern()) {
                blank.insert(oi);
            }
            leads.insert(oi, now.iter().take_while(|u| matches!(u.kind, Kind::Number(_))).map(|u| u.adv).sum());
            let before: Vec<&Unit> = units.iter().filter(|u| u.op == oi && !matches!(u.kind, Kind::Join)).collect();
            let old: f64 = before.iter().map(|u| u.adv).sum();
            olds.insert(oi, old);
            // An operator whose glyphs all went to the new word's (a word drawn a glyph per placed
            // operator, retyped into its first) while the text after it flows on from where it ended:
            // it keeps its advance as a move, so that text stays where it was.
            let glyph = |u: &&Unit| matches!(u.kind, Kind::Glyph(_));
            if !now.iter().any(glyph)
                && before.iter().any(glyph)
                && flows_on_after(ops, oi)
                && ops.get(oi).is_some_and(|op| op.is("Tj") || op.is("TJ"))
                && let Some(s) = by_op.get(&oi).filter(|s| !s.vertical)
                && let Some(n) = (Run { shown: s }).number_for(old * s.frame.kx)
            {
                advances.insert(oi, Some(old));
                blank.insert(oi);
                edits.insert(oi, vec![Op::new("TJ", vec![Object::Array(vec![Object::Real(n)])])]);
                continue;
            }
            advances.insert(oi, (!now.is_empty()).then(|| now.iter().map(|u| u.adv).sum()));
            if same_units(&before, &now) {
                continue;
            }
            edits.insert(oi, rebuild(ops.get(oi).ok_or("an operator went missing")?, &now));
        }
        if !per_op.is_empty() {
            return Err("text went to a run outside the line");
        }
        // A span replaced whole: when it tags its content (an /MCID the structure tree refers to,
        // or any other property) it stays around the new text. Its /ActualText then reads the new
        // words when the span held exactly the words they replace (a ligature or replacement
        // span), and goes otherwise; a span that only carried /ActualText goes.
        for (open, close) in &gone_spans {
            match ops.get(*open).and_then(|op| retagged(op, span_text.get(&(*open, *close)).map(String::as_str))) {
                Some(kept) => {
                    edits.insert(*open, vec![kept]);
                }
                None => {
                    edits.insert(*open, Vec::new());
                    edits.insert(*close, Vec::new());
                }
            }
        }
        let mut moved: HashMap<usize, f64> = HashMap::new();
        for (b_op, by) in moves {
            if move_run(ops, by_op, b_op, by, &mut edits).is_some() {
                moved.insert(b_op, by);
            }
        }
        match fits(line, ops, by_op, (&olds, &advances), &leads, (&moved, &blank, cx.push_along)) {
            // A right-to-left line keeps its right edge: one that would end elsewhere is laid out
            // again (from the right).
            Ok((right, _)) if line.rtl && (right - line.origin.frame.u[1]).abs() > line.size.max(1.0) * 0.05 => {
                return Err("a right-to-left line would move its right edge");
            }
            Ok((right, overrun)) => {
                // Spaces drawn on their own that a longer word now runs over go to its end.
                for (oi, by) in overrun {
                    let (Some(s), Some(op)) = (by_op.get(&oi), ops.get(oi)) else { continue };
                    let Some(n) = (Run { shown: s }).number_for(by) else { return Err("a space can't be moved") };
                    let mut v = edits.remove(&oi).unwrap_or_else(|| vec![op.clone()]);
                    if v.iter().any(|o| matches!(o.op.as_slice(), b"'" | b"\"" | b"T*")) {
                        return Err("a space can't be moved");
                    }
                    v.insert(0, Op::new("TJ", vec![Object::Array(vec![Object::Real(n)])]));
                    v.push(Op::new("TJ", vec![Object::Array(vec![Object::Real(-n)])]));
                    edits.insert(oi, v);
                }
                return Ok(Patch::Ops { edits, right: Some(right) });
            }
            Err((grown, overflow)) => {
                // A word a little too long for its place (rounded advances, kerning the page doesn't
                // show) is set a little tighter: at most a twentieth of an em per pair, a quarter of
                // an em in all.
                let pairs = new_pairs.get(&grown).copied().unwrap_or(0);
                let per_pair = by_op.get(&grown).and_then(|s| Run { shown: s }.number_for(-overflow)).map(|n| n / pairs.max(1) as f64);
                match per_pair {
                    Some(n) if !squeeze.contains_key(&grown) && pairs > 0 && n <= 50.0 && overflow <= line.size * 0.25 => {
                        squeeze.insert(grown, n + 0.01);
                    }
                    _ => return Err("a run would grow into text placed after it"),
                }
            }
        }
    }
    Err("a run would grow into text placed after it")
}

/// Patch a column of characters each drawn where it is (a vertical line in a horizontal font, a
/// character or two per operator): the new text has a character for each of the line's, spaces
/// where it has them, and each glyph is replaced in place by the code the page (or the font)
/// shows its new character with. Everything else stays: no glyph moves.
fn patch_slots(line: &TextLine, new: &str, ops: &[Op], shown: &[Shown], by_op: &HashMap<usize, &Shown>) -> Result<Patch, &'static str> {
    let units = line_units(line, ops, by_op).ok_or("the line's operators can't be read")?;
    let old: String = units.iter().map(|u| u.text.as_str()).collect();
    if old != line.text {
        return Err("the line's text doesn't round-trip");
    }
    let (old_chars, new_chars): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    if old_chars.len() != new_chars.len() || old_chars.iter().zip(&new_chars).any(|(a, b)| a.is_whitespace() != b.is_whitespace()) {
        return Err("a column drawn a character at a time keeps its number of characters");
    }
    if old_chars == new_chars {
        return Ok(Patch::Same);
    }
    let mut by_font = used_codes(ops, shown);
    // Each character of the line is one glyph (or a space a number reads as).
    let mut at = 0usize;
    let mut out: Vec<Unit> = Vec::with_capacity(units.len());
    for u in &units {
        let n = u.text.chars().count();
        let mut unit = u.clone();
        if let (Kind::Glyph(bytes), 1) = (&u.kind, n) {
            let (Some(&was), Some(&now)) = (old_chars.get(at), new_chars.get(at)) else { return Err("bad text") };
            if was != now {
                let s = by_op.get(&u.op).ok_or("a run without its state")?;
                let (_, m) = s.state.font.as_ref().ok_or("a run without a font")?;
                let code = by_font.entry(s.font.clone()).or_default().get(&now).cloned();
                let code = code.or_else(|| own_encode(m, now.encode_utf8(&mut [0u8; 4]))).ok_or("the run's font lacks a glyph")?;
                let run = Run { shown: s };
                // A glyph of another width would move the ones after it in its operator.
                let later = units.iter().any(|x| x.op == u.op && x.src > u.src && matches!(x.kind, Kind::Glyph(_)));
                if later && (run.advance(&code) - run.advance(bytes)).abs() > s.state.size.abs() * 0.02 {
                    return Err("a glyph of another width would move its neighbours");
                }
                unit.kind = Kind::Glyph(code);
            }
        } else if n > 1 || matches!(u.kind, Kind::Glyph(_)) && n == 0 && u.locked {
            return Err("a glyph that reads as several characters");
        }
        at += n;
        out.push(unit);
    }
    let mut edits: HashMap<usize, Vec<Op>> = HashMap::new();
    for &oi in line.ops.iter().filter(|oi| by_op.contains_key(oi)) {
        let before: Vec<&Unit> = units.iter().filter(|u| u.op == oi && !matches!(u.kind, Kind::Join)).collect();
        let now: Vec<&Unit> = out.iter().filter(|u| u.op == oi && !matches!(u.kind, Kind::Join)).collect();
        if !same_units(&before, &now) {
            edits.insert(oi, rebuild(ops.get(oi).ok_or("an operator went missing")?, &now));
        }
    }
    Ok(Patch::Ops { edits, right: None })
}

/// Marked-content operator `op` (`BDC`) for a span whose words were all replaced: its `/ActualText`
/// set to `actual` (the new words, when the span held exactly the replaced ones), else removed.
/// `None` when nothing else is left to mark (no tag reference, no other property).
fn retagged(op: &Op, actual: Option<&str>) -> Option<Op> {
    if !op.is("BDC") {
        return None;
    }
    match op.operands.get(1) {
        Some(Object::Dict(d)) => {
            let mut d = d.clone();
            d.remove(b"ActualText");
            if d.is_empty() {
                return None;
            }
            if let Some(text) = actual.filter(|t| !t.is_empty()) {
                d.set(b"ActualText".to_vec(), Object::String(PdfString::text(text)));
            }
            Some(Op::new("BDC", vec![op.operands.first().cloned().unwrap_or_else(|| Object::name("Span")), Object::Dict(d)]))
        }
        // A named property list in the resources: kept as it is.
        Some(Object::Name(_)) => Some(op.clone()),
        _ => None,
    }
}

/// The average TJ adjustment between two neighbouring glyphs inside `ranges` of `units` when most
/// neighbours have one (tracking), else 0 (pair kerning, or none); `None` without neighbours.
fn average_tracking(units: &[Unit], ranges: &[Range<usize>]) -> Option<f64> {
    let (mut sum, mut pairs, mut adjusted) = (0.0, 0usize, 0usize);
    for r in ranges {
        let word = units.get(r.clone()).unwrap_or_default();
        let mut last_glyph: Option<usize> = None;
        let mut between = 0.0;
        for u in word {
            match &u.kind {
                Kind::Glyph(_) => {
                    if last_glyph.is_some_and(|op| op == u.op) {
                        sum += between;
                        pairs += 1;
                        if between != 0.0 {
                            adjusted += 1;
                        }
                    }
                    last_glyph = Some(u.op);
                    between = 0.0;
                }
                Kind::Number(n) => between += n.as_f64().unwrap_or(0.0),
                _ => last_glyph = None,
            }
        }
    }
    (pairs > 0).then(|| if adjusted * 2 >= pairs { sum / pairs as f64 } else { 0.0 })
}

/// For each font resource, the code the page already shows each single character with. A subset
/// font certainly has those glyphs, whatever its widths table leaves out.
pub(super) fn used_codes(ops: &[Op], shown: &[Shown]) -> HashMap<Vec<u8>, HashMap<char, Vec<u8>>> {
    let mut out: HashMap<Vec<u8>, HashMap<char, Vec<u8>>> = HashMap::new();
    for s in shown {
        let (Some((_, m)), Some(op)) = (s.state.font.as_ref(), ops.get(s.op)) else { continue };
        let map = out.entry(s.font.clone()).or_default();
        let strings: Vec<&[u8]> = match op.op.as_slice() {
            b"TJ" => op
                .operands
                .first()
                .and_then(Object::as_array)
                .into_iter()
                .flatten()
                .filter_map(|o| o.as_string().map(|s| s.bytes.as_slice()))
                .collect(),
            _ => op.operands.last().and_then(|o| o.as_string()).map(|s| s.bytes.as_slice()).into_iter().collect(),
        };
        for bytes in strings {
            let mut at = 0usize;
            for (code, len) in m.codes(bytes) {
                let Some(b) = bytes.get(at..at.saturating_add(len)) else { break };
                at += len;
                let Some(t) = m.text_of(code) else { continue };
                let mut chars = t.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    map.entry(c).or_insert_with(|| b.to_vec());
                }
            }
        }
    }
    out
}

/// The bytes that show `text` in `m`, character by character: the code `used` gives (the line's
/// own, else the page's), else the font's own encoding.
fn encode(m: &pdfcraft_fonts::pdf::Metrics, used: Option<&&HashMap<char, Vec<u8>>>, text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for c in text.chars() {
        match used.and_then(|u| u.get(&c)) {
            Some(b) => out.extend_from_slice(b),
            None => out.extend(own_encode(m, c.encode_utf8(&mut [0u8; 4]))?),
        }
    }
    Some(out)
}

fn number(u: &Unit) -> Option<f64> {
    match &u.kind {
        Kind::Number(o) => o.as_f64(),
        _ => None,
    }
}

fn same_units(a: &[&Unit], b: &[&Unit]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (&x.kind, &y.kind) {
            (Kind::Glyph(p), Kind::Glyph(q)) => p == q,
            (Kind::Number(p), Kind::Number(q)) => p == q,
            _ => false,
        })
}

/// An operator showing `units` the way `op` did: `Tj`, `'` and `"` stay as they are when they can
/// (a string), else become a `TJ` after the line move they made.
fn rebuild(op: &Op, units: &[&Unit]) -> Vec<Op> {
    // Pieces of the operator between font switches.
    let mut segments: Vec<(Option<Op>, Vec<Object>)> = vec![(None, Vec::new())];
    for u in units {
        let Some((_, items)) = segments.last_mut() else { continue };
        match &u.kind {
            Kind::Glyph(bytes) => match items.last_mut() {
                Some(Object::String(s)) => s.bytes.extend_from_slice(bytes),
                _ => items.push(Object::String(PdfString::literal(bytes.clone()))),
            },
            Kind::Number(n) => items.push(n.clone()),
            Kind::Font(name, size) => segments.push((Some(Op::new("Tf", vec![Object::name(name), pdfcraft_content::num(*size)])), Vec::new())),
            Kind::Join | Kind::New => {}
        }
    }
    let show = |items: Vec<Object>| -> Option<Op> {
        match items.as_slice() {
            [] => None,
            [Object::String(_)] => Some(Op::new("Tj", items)),
            _ => Some(Op::new("TJ", vec![Object::Array(items)])),
        }
    };
    let mut out = Vec::new();
    if segments.len() == 1 {
        let items = segments.pop().map(|s| s.1).unwrap_or_default();
        let one_string = items.len() <= 1 && items.iter().all(|o| matches!(o, Object::String(_)));
        let string = || items.first().cloned().unwrap_or_else(|| Object::String(PdfString::literal(Vec::new())));
        match op.op.as_slice() {
            b"'" if one_string => return vec![Op::new("'", vec![string()])],
            b"\"" if one_string => {
                let mut operands: Vec<Object> = op.operands.iter().take(2).cloned().collect();
                operands.push(string());
                return vec![Op::new("\"", operands)];
            }
            b"Tj" | b"TJ" if one_string => return show(items).into_iter().collect(),
            _ => segments.push((None, items)),
        }
    }
    let kind = op.op.as_slice();
    if kind == b"\"" {
        out.push(Op::new("Tw", vec![op.operands.first().cloned().unwrap_or(Object::Int(0))]));
        out.push(Op::new("Tc", vec![op.operands.get(1).cloned().unwrap_or(Object::Int(0))]));
    }
    if matches!(kind, b"'" | b"\"") {
        out.push(Op::new("T*", vec![]));
    }
    for (tf, items) in segments {
        out.extend(tf);
        out.extend(show(items));
    }
    out
}

/// Move the run of show operator `b_op` by `by` along its baseline (user space) by changing the
/// operator that places it (`Td`, `TD` or `Tm`; a new `Td` before it after `BT`), and keep the text
/// placed after it in the same text object where it was: the next operator that places text from
/// the line matrix (`Td`, `TD`, `T*`, `'`, `"`) moves back by as much. `None` (changing nothing)
/// when that can't be done.
fn move_run(ops: &[Op], by_op: &HashMap<usize, &Shown>, b_op: usize, by: f64, edits: &mut HashMap<usize, Vec<Op>>) -> Option<()> {
    let s = by_op.get(&b_op).filter(|s| !s.vertical)?;
    let dx = by / s.frame.kx;
    if !dx.is_finite() || s.frame.kx < 1e-9 {
        return None;
    }
    let num = pdfcraft_content::num;
    // The operator that placed the run: the last positioning operator before it.
    let p = (0..b_op).rev().find(|i| ops.get(*i).is_some_and(positions))?;
    let place = ops.get(p)?;
    let placing: Vec<Op> = match place.op.as_slice() {
        b"Td" | b"TD" => {
            let [x, y] = place.nums::<2>()?;
            vec![Op::new(std::str::from_utf8(&place.op).ok()?, vec![num(x + dx), num(y)])]
        }
        b"Tm" => {
            let [a, b, c, d, e, f] = place.nums::<6>()?;
            vec![Op::new("Tm", vec![num(a), num(b), num(c), num(d), num(e + dx * a), num(f + dx * b)])]
        }
        _ => return None,
    };
    // The next operator placing text from the line matrix, before the text object ends or a Tm.
    let q = (b_op + 1..ops.len()).find(|i| ops.get(*i).is_some_and(positions));
    let mut back: Option<(usize, Vec<Op>)> = None;
    if let Some(q) = q
        && let Some(next) = ops.get(q)
    {
        match next.op.as_slice() {
            b"Td" | b"TD" => {
                let [x, y] = next.nums::<2>()?;
                back = Some((q, vec![Op::new(std::str::from_utf8(&next.op).ok()?, vec![num(x - dx), num(y)])]));
            }
            b"T*" | b"'" | b"\"" => {
                let mut v = vec![Op::new("Td", vec![num(-dx), num(0.0)])];
                v.extend(edits.get(&q).cloned().unwrap_or_else(|| vec![next.clone()]));
                back = Some((q, v));
            }
            _ => {}
        }
    }
    if edits.contains_key(&p) || back.as_ref().is_some_and(|(q, _)| edits.contains_key(q) && !ops.get(*q).is_some_and(|o| o.is("'") || o.is("\""))) {
        return None;
    }
    edits.insert(p, placing);
    if let Some((q, v)) = back {
        edits.insert(q, v);
    }
    Some(())
}

/// Where a patched line ends, and the space-only operators a longer word now runs over with how far
/// each moves to its end (see [`fits`]).
type Fitted = (f64, Vec<(usize, f64)>);

/// Where the patched line ends, along its own baseline from where it starts (user-space lengths,
/// see [`geometry::Frame`]: rotated and mirrored lines are measured in their frame). Runs that flow
/// on from the one before move with it; runs placed where they are (Td, Tm, …) stay; runs left
/// empty take no room. `Err((op, by))` when the run of operator `op` grew into text placed after it,
/// by `by` (user space).
/// A `TJ` adjustment of at least this many thousandths of an em between two strings is a word
/// space (a justified line's), not kerning.
const WORD_GAP: f64 = 200.0;
/// The most of its width a word space gives up so that a patched line still fits its column.
const GAP_SHARE: f64 = 0.4;

/// Narrow the word spaces of a line spaced out to its column's edge (justified with `TJ`
/// adjustments between words, as TeX sets it) by `excess` together (user-space length along the
/// line), each in proportion to its width and none by more than [`GAP_SHARE`] of it: in the
/// line's operators as patched (`edits`), else as the page draws them (`ops`). `false`, nothing
/// changed, when the line has no such spaces or they can't take that much.
pub(super) fn tighten_gaps(edits: &mut HashMap<usize, Vec<Op>>, line: &TextLine, ops: &[Op], by_op: &HashMap<usize, &Shown>, excess: f64) -> bool {
    if !(excess.is_finite() && excess > 0.0) || line.vertical {
        return false;
    }
    // Each space: its operator, the index of the `TJ` in the operator's patched list, its index
    // in the array, its number, and the user-space length of a thousandth there.
    let mut gaps: Vec<(usize, usize, usize, f64, f64)> = Vec::new();
    let mut drawn: HashMap<usize, Vec<Op>> = HashMap::new();
    for &oi in &line.ops {
        let Some(s) = by_op.get(&oi) else { continue };
        let Some(list) = edits.get(&oi).cloned().or_else(|| ops.get(oi).filter(|o| o.is("TJ")).map(|o| vec![o.clone()])) else { continue };
        let unit = s.state.size * s.state.scale * s.frame.kx / 1000.0;
        if s.vertical || !(unit.is_finite() && unit > 0.0) {
            continue;
        }
        for (k, op) in list.iter().enumerate() {
            // After a font or scaling change inside the patched operator the run's unit no
            // longer holds.
            if op.is("Tf") || op.is("Tz") {
                break;
            }
            let Some(items) = op.operands.first().and_then(Object::as_array).filter(|_| op.is("TJ")) else { continue };
            for (j, item) in items.iter().enumerate() {
                let string_at = |i: Option<usize>| i.and_then(|i| items.get(i)).is_some_and(|x| x.as_string().is_some());
                if let Some(n) = item.as_f64().filter(|n| *n <= -WORD_GAP && string_at(j.checked_sub(1)) && string_at(j.checked_add(1))) {
                    gaps.push((oi, k, j, n, unit));
                }
            }
        }
        drawn.insert(oi, list);
    }
    let room: f64 = gaps.iter().map(|g| -g.3 * GAP_SHARE * g.4).sum();
    if gaps.is_empty() || !room.is_finite() || room < excess {
        return false;
    }
    let share = GAP_SHARE * excess / room;
    let mut changed = std::collections::BTreeSet::new();
    for (oi, k, j, n, _) in gaps {
        if let Some(Object::Array(items)) = drawn.get_mut(&oi).and_then(|v| v.get_mut(k)).and_then(|op| op.operands.first_mut())
            && let Some(slot) = items.get_mut(j)
        {
            *slot = Object::Real(n * (1.0 - share));
            changed.insert(oi);
        }
    }
    for oi in changed {
        if let Some(list) = drawn.remove(&oi) {
            edits.insert(oi, list);
        }
    }
    true
}

fn fits(
    line: &TextLine,
    ops: &[Op],
    by_op: &HashMap<usize, &Shown>,
    (olds, advances): (&HashMap<usize, f64>, &HashMap<usize, Option<f64>>),
    leads: &HashMap<usize, f64>,
    (moved, blank, push_along): (&HashMap<usize, f64>, &std::collections::HashSet<usize>, bool),
) -> Result<Fitted, (usize, f64)> {
    let mut overrun = Vec::new();
    let tol = line.size.max(1.0) * 0.05;
    let mut right = f64::MIN;
    let mut prev_op: Option<usize> = None;
    // How far the text position has moved from where it was, and the last run with glyphs (its
    // operator, old and new end).
    let mut shift = 0.0;
    let mut last: Option<(usize, f64, f64)> = None;
    for &oi in &line.ops {
        // Marked-content operators of an /ActualText span show nothing.
        let Some(s) = by_op.get(&oi).copied() else { continue };
        let k = s.frame.kx;
        // The run's start and end along the line's baseline.
        let at = line.origin.frame.coords(s.frame.origin).0;
        let start_x = at + s.frame.u[0];
        // Where its advance ended (a trailing space or closing move included, as in the new
        // advance), else where its glyphs did.
        let end_x = olds.get(&oi).map_or(at + s.frame.u[1], |adv| start_x + adv * k);
        let flows = prev_op.is_some_and(|p| !ops.get(p + 1..oi).unwrap_or_default().iter().any(positions));
        prev_op = Some(oi);
        // A run whose placing move the patch changed starts where it now goes.
        let start_x = start_x + moved.get(&oi).copied().unwrap_or(0.0);
        // When runs move along, one placed where it is moves as far as the text before it did
        // (unless the patch moved it already).
        let pushed = push_along && !moved.contains_key(&oi);
        let start = if flows || pushed { start_x + shift } else { start_x };
        let Some(adv) = advances.get(&oi).copied().flatten() else {
            shift = start - end_x;
            continue;
        };
        if !flows && pushed && shift.abs() > tol {
            overrun.push((oi, shift));
        }
        // A run that grew past the start of one placed after it (one that already reached past it
        // may keep doing so, by as much).
        // Where its first glyph is drawn (after the adjustments it starts with).
        let glyphs_at = start_x + leads.get(&oi).copied().unwrap_or(0.0) * k;
        // A space placed where a longer word now runs moves to the word's end.
        let start = match last {
            Some((_, _, new_end)) if !flows && !push_along && blank.contains(&oi) && new_end > glyphs_at + tol => {
                overrun.push((oi, new_end - glyphs_at));
                start + (new_end - glyphs_at)
            }
            _ => start,
        };
        let glyphs_at = glyphs_at + (start - if flows || pushed { start_x + shift } else { start_x });
        if !flows
            && !push_along
            && !blank.contains(&oi)
            && let Some((grown, old_end, new_end)) = last
            && new_end > glyphs_at + tol
            && new_end > old_end + tol
        {
            return Err((grown, new_end - glyphs_at.max(old_end)));
        }
        let new_end = start + adv * k;
        shift = new_end - end_x;
        right = right.max(new_end);
        // Spaces drawn on their own draw nothing a later run could collide with.
        if !blank.contains(&oi) {
            last = Some((oi, end_x, new_end));
        }
    }
    Ok((if right == f64::MIN { line.origin.frame.u[0] } else { right }, overrun))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `FIDELITY_PDF=file FIDELITY_PAGE=n cargo test -p pdfcraft-edit explain -- --ignored --nocapture`
    /// says, for each line of a page, whether retyping a word of it is patched and why not.
    #[test]
    #[ignore = "diagnostic for real files"]
    fn explain_patches_from_env() {
        let Ok(path) = std::env::var("FIDELITY_PDF") else { return };
        let page: usize = std::env::var("FIDELITY_PAGE").ok().and_then(|p| p.parse().ok()).unwrap_or(1) - 1;
        let doc = pdfcraft_cos::Document::open(std::sync::Arc::new(std::fs::read(path).unwrap())).unwrap();
        let lines = super::super::text_lines(&doc, page).unwrap();
        let p = super::super::page_dict(&doc, page).unwrap();
        let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
        let fonts = super::super::font_resources(&doc, &res);
        let streams = super::super::content_streams(&doc, &p.dict);
        let pieces = pdfcraft_content::Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
        let ops = pieces.parse().ops;
        let shown = super::super::interpret(&doc, &ops, &fonts, &mut HashMap::new(), &mut super::super::Carry::new(), None, false);
        let spacing = Spacing::observe(&ops, &shown);
        let kerning = super::super::page_kerning(&doc, &fonts, shown.iter().map(|s| s.font.clone()));
        let cx = Context { spacing: &spacing, kerning: &kerning, push_along: false };
        for (i, l) in lines.iter().enumerate() {
            let words: Vec<String> =
                l.text.split(' ').map(|w| if w.chars().count() >= 3 { w.chars().rev().collect() } else { w.to_string() }).collect();
            let r = match patch_line(l, &words.join(" "), &ops, &shown, &cx, &mut |_, _| None) {
                Ok(Patch::Same) => "same".to_string(),
                Ok(Patch::Ops { edits, right }) => format!("patched {} ops, right {right:?} (was {})", edits.len(), l.rect[2]),
                Err(e) => format!("REFUSED: {e}"),
            };
            println!("{:>3} {:?} [{}] {r}", i + 1, l.text.chars().take(50).collect::<String>(), l.base_font);
        }
        let crop = p.crop(&doc);
        for (i, b) in super::super::group_blocks(&lines).iter().enumerate() {
            let mut words: Vec<String> = b.text.split(' ').map(str::to_string).collect();
            if let Some(w) = words.iter_mut().skip(1).find(|w| w.chars().count() >= 3 && w.chars().all(char::is_alphabetic)) {
                *w = w.chars().rev().collect();
            }
            let r = super::super::one_line_change(&lines, b, &words.join(" "), crop);
            println!("paragraph {:>3}: {:?}", i + 1, r.clone().map(|(l, t, limit)| (l + 1, t.chars().take(40).collect::<String>(), limit)));
            if let Some((li, t, limit)) = r {
                let mut copy = doc.clone();
                let done = super::super::patched_line(&mut copy, page, &lines, li, &t, Some(limit));
                println!("    patched: {:?}", done.map(|e| e.is_some()));
                let why = match patch_line(&lines[li], &t, &ops, &shown, &cx, &mut |_, _| None) {
                    Ok(Patch::Same) => "same".to_string(),
                    Ok(Patch::Ops { right, .. }) => format!("ops right {right:?}"),
                    Err(e) => e.to_string(),
                };
                println!(
                    "    patch_line: {why}; line text {:?} -> {:?}",
                    lines[li].text.chars().take(30).collect::<String>(),
                    t.chars().take(30).collect::<String>()
                );
            }
        }
    }

    fn toks(s: &str) -> Vec<(bool, String)> {
        text_tokens(s)
    }

    #[test]
    fn diff_keeps_common_words_and_matches_any_spaces() {
        let a = toks("The quick  brown fox");
        let b = toks("The kciuq brown fox");
        let a: Vec<(bool, &str)> = a.iter().map(|t| (t.0, t.1.as_str())).collect();
        let b: Vec<(bool, &str)> = b.iter().map(|t| (t.0, t.1.as_str())).collect();
        let steps = diff(&a, &b);
        assert_eq!(steps.iter().filter(|s| matches!(s, Step::Keep(_))).count(), 6);
        assert!(steps.contains(&Step::Delete(2)) && steps.contains(&Step::Insert(2)));
        assert!(diff(&a, &a).iter().all(|s| matches!(s, Step::Keep(_))));
    }
}
