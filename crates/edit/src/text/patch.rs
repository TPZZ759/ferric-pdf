//! Edit a line by patching the operators that show it. Words that stay keep their glyph codes,
//! their kerning and every text-state operator around them (spacing, scaling, rise, render mode,
//! colour, font and size, which may change from run to run); only the strings that change are
//! rewritten, new words take the style of the run they are typed into, and every other operator
//! of the page stays byte for byte. An unchanged line changes nothing.
//!
//! A patch is refused (`None`, and the caller rewrites the line instead) when the line runs right
//! to left or vertically, when a new word needs a glyph its run's font lacks, when the text it
//! reads would not round-trip, or when a longer run would run into text placed after it.

use std::collections::HashMap;
use std::ops::Range;

use pdfcraft_content::Op;
use pdfcraft_cos::{Object, PdfString};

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
}

#[derive(Clone, Debug)]
struct Unit {
    /// The operator it belongs to (for a join, the one it precedes).
    op: usize,
    kind: Kind,
    text: String,
    /// Advance in text space (scaled horizontally), for glyphs and numbers.
    adv: f64,
}

impl Unit {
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
    fn advance(&self, bytes: &[u8]) -> f64 {
        let ts = &self.shown.state;
        let Some((_, m)) = &ts.font else { return 0.0 };
        m.codes(bytes)
            .iter()
            .map(|(c, l)| (m.width(*c) * ts.size + ts.char_spacing + if m.is_space(*c, *l) { ts.word_spacing } else { 0.0 }) * ts.scale)
            .sum()
    }

    fn number_advance(&self, n: f64) -> f64 {
        -n / 1000.0 * self.shown.state.size * self.shown.state.scale
    }
}

/// Operators that move the text position to a new place (the operators after them don't flow on
/// from the ones before).
fn positions(op: &Op) -> bool {
    matches!(op.op.as_slice(), b"Td" | b"TD" | b"Tm" | b"T*" | b"'" | b"\"" | b"BT" | b"ET")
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
                    out.push(Unit { op: oi, kind: Kind::Glyph(bytes), text: t, adv });
                }
            }
            other => {
                let n = other.as_f64()?;
                let adv = run.number_advance(n);
                let space = adv > ts.size * 0.2 && !text.ends_with(' ');
                if space {
                    text.push(' ');
                }
                out.push(Unit { op: oi, kind: Kind::Number(other.clone()), text: if space { " ".into() } else { String::new() }, adv });
            }
        }
    }
    Some(())
}

/// A line's units, in order, with the gaps `text_lines` reads as spaces between its operators.
fn line_units(line: &TextLine, ops: &[Op], shown: &HashMap<usize, &Shown>) -> Option<Vec<Unit>> {
    let mut units = Vec::new();
    let mut text = String::new();
    let mut last: Option<(Frame, f64)> = None; // the previous run's frame and size
    // As text_lines reads it: recognised (invisible) text draws a word per operator, so any gap is
    // a space there.
    let space = if line.invisible { line.size * 0.05 } else { line.size * 0.2 };
    for &oi in &line.ops {
        let s = *shown.get(&oi)?;
        let op = ops.get(oi)?;
        if let Some((prev, size)) = last {
            let gap = geometry::continues(&prev, &s.frame, size).unwrap_or(0.0);
            if gap > space && !text.ends_with(' ') && !s.text.starts_with(' ') {
                units.push(Unit { op: oi, kind: Kind::Join, text: " ".into(), adv: 0.0 });
                text.push(' ');
            }
        }
        let before = units.len();
        op_units(oi, op, &Run { shown: s }, &mut units)?;
        for u in units.get(before..).unwrap_or_default() {
            text.push_str(&u.text);
        }
        last = Some((s.frame, s.size.max(1.0)));
    }
    Some(units)
}

/// Words and the spaces between them: unit ranges, whether it is a space, and its text.
fn unit_tokens(units: &[Unit]) -> Vec<(Range<usize>, bool, String)> {
    let mut out: Vec<(Range<usize>, bool, String)> = Vec::new();
    for (i, u) in units.iter().enumerate() {
        let space = u.is_space();
        match out.last_mut() {
            // Kerning joins whatever it follows.
            Some(t) if u.is_kern() || t.1 == space => {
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

/// Patch `line` (one of `text_lines`) to read `new`. `ops` are the page's operators (its streams
/// parsed joined) and `shown` what `interpret` read from them. `Err` says why it can't be patched.
pub(super) fn patch_line(line: &TextLine, new: &str, ops: &[Op], shown: &[Shown]) -> Result<Patch, &'static str> {
    if line.rtl || line.vertical || new.chars().any(crate::bidi::is_rtl) {
        return Err("right-to-left or vertical text");
    }
    let by_op: HashMap<usize, &Shown> = shown.iter().map(|s| (s.op, s)).collect();
    let units = line_units(line, ops, &by_op).ok_or("the line's operators can't be read")?;
    let old: String = units.iter().map(|u| u.text.as_str()).collect();
    if old != line.text {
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
    // The units the line will show, in order.
    let mut seq: Vec<Unit> = Vec::new();
    let mut deleted: Vec<Range<usize>> = Vec::new();
    // Where the words being replaced started: text typed in their place goes there.
    let mut replaced: Option<usize> = None;
    // Adjustments after the last glyph of a replaced word: they place what follows, so they go
    // after the text typed in its place.
    let mut trail: Vec<Unit> = Vec::new();
    for step in &steps {
        if matches!(step, Step::Keep(_)) {
            replaced = None;
            seq.append(&mut trail);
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
                if replaced.is_none() {
                    replaced = token.iter().find(|u| matches!(u.kind, Kind::Glyph(_))).map(|u| u.op);
                }
                // Adjustments before its first glyph or after its last one stay.
                let first = token.iter().position(|u| !u.is_kern()).unwrap_or(0);
                let last = token.iter().rposition(|u| !u.is_kern()).map_or(token.len(), |l| l + 1);
                seq.extend(token.get(..first).unwrap_or_default().iter().cloned());
                trail.extend(token.get(last..).unwrap_or_default().iter().cloned());
                deleted.push(range);
            }
            Step::Insert(j) => {
                let text = new_tokens.get(j).ok_or("bad edit script")?.1.clone();
                seq.push(Unit { op: replaced.unwrap_or(usize::MAX), kind: Kind::New, text, adv: 0.0 });
            }
        }
    }
    seq.append(&mut trail);
    // New text goes where the words it replaces started, else in the run it is typed after (after a
    // gap between operators, the run that starts there); at the very start, the first run.
    let mut host = *line.ops.first().ok_or("an empty line")?;
    for u in &mut seq {
        if matches!(u.kind, Kind::New) {
            if u.op == usize::MAX {
                u.op = host;
            }
            host = u.op;
        } else {
            host = u.op;
        }
    }
    // Spaces typed in: a space glyph when the line draws its spaces as glyphs, else a TJ gap the
    // size of the line's own word gaps.
    let glyph_spaces = units.iter().any(|u| matches!(u.kind, Kind::Glyph(_)) && u.text == " ");
    let mut gaps: Vec<f64> = units.iter().filter(|u| matches!(u.kind, Kind::Number(_)) && u.text == " ").filter_map(number).collect();
    gaps.sort_by(f64::total_cmp);
    let gap = gaps.get(gaps.len() / 2).copied();
    // Letters typed in are tracked like the words they replace (else like the line's words): the
    // average TJ adjustment between two glyphs of a word. Pair kerning can't be known without the
    // font program, but tracking (an adjustment between every pair) is common and kept this way.
    let word_ranges: Vec<Range<usize>> = old_tokens
        .iter()
        .filter(|t| !t.1 && t.2.chars().any(char::is_alphabetic) && t.2.chars().all(char::is_alphanumeric))
        .map(|t| t.0.clone())
        .collect();
    let tracking = average_tracking(&units, &deleted).or_else(|| average_tracking(&units, &word_ranges)).unwrap_or(0.0);
    // Encode the new text in its run's font.
    let by_font = used_codes(ops, shown);
    let used: HashMap<usize, &HashMap<char, Vec<u8>>> = line.ops.iter().filter_map(|oi| Some((*oi, by_font.get(&by_op.get(oi)?.font)?))).collect();
    let mut encoded: Vec<Unit> = Vec::with_capacity(seq.len());
    for u in seq {
        if !matches!(u.kind, Kind::New) {
            encoded.push(u);
            continue;
        }
        let run = Run { shown: by_op.get(&u.op).ok_or("a run without its state")? };
        let (_, m) = run.shown.state.font.as_ref().ok_or("a run without a font")?;
        if u.text.chars().all(char::is_whitespace) {
            let as_glyph = (glyph_spaces || gap.is_none()).then(|| encode(m, used.get(&u.op), " ")).flatten();
            match as_glyph {
                Some(bytes) => {
                    for _ in u.text.chars() {
                        let adv = run.advance(&bytes);
                        encoded.push(Unit { op: u.op, kind: Kind::Glyph(bytes.clone()), text: " ".into(), adv });
                    }
                }
                None => {
                    let n = gap.unwrap_or(-250.0);
                    encoded.push(Unit { op: u.op, kind: Kind::Number(pdfcraft_content::num(n)), text: " ".into(), adv: run.number_advance(n) });
                }
            }
        } else {
            let bytes = encode(m, used.get(&u.op), &u.text).ok_or("the run's font lacks a glyph")?;
            // One unit per code, so advances add up per run.
            let mut at = 0usize;
            for (i, (_, len)) in m.codes(&bytes).into_iter().enumerate() {
                let g = bytes.get(at..at + len).ok_or("bad encoding")?.to_vec();
                at += len;
                if i > 0 && tracking.abs() >= 0.5 {
                    let n = pdfcraft_content::num(tracking);
                    encoded.push(Unit { op: u.op, kind: Kind::Number(n), text: String::new(), adv: run.number_advance(tracking) });
                }
                let adv = run.advance(&g);
                encoded.push(Unit { op: u.op, kind: Kind::Glyph(g), text: String::new(), adv });
            }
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
    for &oi in &line.ops {
        let now: Vec<&Unit> = per_op.remove(&oi).unwrap_or_default();
        let before: Vec<&Unit> = units.iter().filter(|u| u.op == oi && !matches!(u.kind, Kind::Join)).collect();
        advances.insert(oi, (!now.is_empty()).then(|| now.iter().map(|u| u.adv).sum()));
        if same_units(&before, &now) {
            continue;
        }
        edits.insert(oi, rebuild(ops.get(oi).ok_or("an operator went missing")?, &now));
    }
    if !per_op.is_empty() {
        return Err("text went to a run outside the line");
    }
    let right = Some(fits(line, ops, &by_op, &advances).ok_or("a run would grow into text placed after it")?);
    Ok(Patch::Ops { edits, right })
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
fn used_codes(ops: &[Op], shown: &[Shown]) -> HashMap<Vec<u8>, HashMap<char, Vec<u8>>> {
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

/// The bytes that show `text` in `m`: its own encoding, else character by character the codes the
/// page already uses for them.
fn encode(m: &pdfcraft_fonts::pdf::Metrics, used: Option<&&HashMap<char, Vec<u8>>>, text: &str) -> Option<Vec<u8>> {
    own_encode(m, text).or_else(|| {
        let mut out = Vec::new();
        for c in text.chars() {
            match used.and_then(|u| u.get(&c)) {
                Some(b) => out.extend_from_slice(b),
                None => out.extend(own_encode(m, c.encode_utf8(&mut [0u8; 4]))?),
            }
        }
        Some(out)
    })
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
    let mut items: Vec<Object> = Vec::new();
    for u in units {
        match &u.kind {
            Kind::Glyph(bytes) => match items.last_mut() {
                Some(Object::String(s)) => s.bytes.extend_from_slice(bytes),
                _ => items.push(Object::String(PdfString::literal(bytes.clone()))),
            },
            Kind::Number(n) => items.push(n.clone()),
            Kind::Join | Kind::New => {}
        }
    }
    let one_string = items.len() <= 1 && items.iter().all(|o| matches!(o, Object::String(_)));
    let string = || items.first().cloned().unwrap_or_else(|| Object::String(PdfString::literal(Vec::new())));
    let mut out = Vec::new();
    match op.op.as_slice() {
        b"'" if one_string => out.push(Op::new("'", vec![string()])),
        b"\"" if one_string => {
            let mut operands: Vec<Object> = op.operands.iter().take(2).cloned().collect();
            operands.push(string());
            out.push(Op::new("\"", operands));
        }
        b"Tj" | b"TJ" if one_string => {
            if !items.is_empty() {
                out.push(Op::new("Tj", vec![string()]));
            }
        }
        kind => {
            if kind == b"\"" {
                out.push(Op::new("Tw", vec![op.operands.first().cloned().unwrap_or(Object::Int(0))]));
                out.push(Op::new("Tc", vec![op.operands.get(1).cloned().unwrap_or(Object::Int(0))]));
            }
            if matches!(kind, b"'" | b"\"") {
                out.push(Op::new("T*", vec![]));
            }
            if !items.is_empty() {
                out.push(Op::new("TJ", vec![Object::Array(items)]));
            }
        }
    }
    out
}

/// Where the patched line ends, along its own baseline from where it starts (user-space lengths,
/// see [`geometry::Frame`]: rotated and mirrored lines are measured in their frame), or `None` when a run that grew would run into text
/// placed after it. Runs that flow on from the one before move with it; runs placed where they are
/// (Td, Tm, …) stay; runs left empty take no room.
fn fits(line: &TextLine, ops: &[Op], by_op: &HashMap<usize, &Shown>, advances: &HashMap<usize, Option<f64>>) -> Option<f64> {
    let tol = line.size.max(1.0) * 0.05;
    let mut right = f64::MIN;
    let mut prev_op: Option<usize> = None;
    // How far the text position has moved from where it was, and the last run with glyphs (its
    // old and new end).
    let mut shift = 0.0;
    let mut last: Option<(f64, f64)> = None;
    for &oi in &line.ops {
        let s = *by_op.get(&oi)?;
        let k = s.frame.kx;
        // The run's start and end along the line's baseline.
        let at = line.origin.frame.coords(s.frame.origin).0;
        let (start_x, end_x) = (at + s.frame.u[0], at + s.frame.u[1]);
        let flows = prev_op.is_some_and(|p| !ops.get(p + 1..oi).unwrap_or_default().iter().any(positions));
        prev_op = Some(oi);
        let start = if flows { start_x + shift } else { start_x };
        let Some(adv) = advances.get(&oi).copied().flatten() else {
            shift = start - end_x;
            continue;
        };
        if !flows
            && let Some((old_end, new_end)) = last
            && new_end > start_x + tol
            && old_end <= start_x + tol
        {
            return None;
        }
        let new_end = start + adv * k;
        right = right.max(new_end);
        shift = new_end - end_x;
        last = Some((end_x, new_end));
    }
    Some(if right == f64::MIN { line.origin.frame.u[0] } else { right })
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
        let fonts = res.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap_or_default();
        let streams = super::super::content_streams(&doc, &p.dict);
        let pieces = pdfcraft_content::Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
        let ops = pieces.parse().ops;
        let shown = super::super::interpret(&doc, &ops, &fonts, &mut HashMap::new(), &mut super::super::Carry::new(), None, false);
        for (i, l) in lines.iter().enumerate() {
            let words: Vec<String> =
                l.text.split(' ').map(|w| if w.chars().count() >= 3 { w.chars().rev().collect() } else { w.to_string() }).collect();
            let r = match patch_line(l, &words.join(" "), &ops, &shown) {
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
                let why = match patch_line(&lines[li], &t, &ops, &shown) {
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
