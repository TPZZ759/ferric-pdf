//! The recognised text of edited scan lines. A scanned page is a picture with invisible words
//! over it, and it stays one after an edit: the edited lines' invisible words are written again
//! (the untouched words where they were, the new ones where the new letters are drawn), all in
//! one invisible font in the place of the line's first word, so text extraction still reads each
//! line as one line, search finds every word once and the line can be edited again like any other
//! recognised line. The text state is left as it was found: after the new words, the font,
//! spacing and text matrix are set back, and the line's other words are replaced by `TJ`
//! adjustments that move the text position by what they did.

use std::collections::{HashMap, HashSet};

use pdfcraft_content::{Matrix, Op, num, string};
use pdfcraft_cos::Object;

use crate::text::ShownWord;

/// A word of new recognised text: its text as drawn (right-to-left words in visual order, as
/// PDF writers store them), where its baseline starts, its extent along the baseline and its em
/// (the up vector, one text size long), all in user space.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LayerWord {
    pub text: String,
    pub origin: [f64; 2],
    pub across: [f64; 2],
    pub up: [f64; 2],
}

/// Most glyphs one invisible font has (one-byte codes, 0 unused).
const GLYPHS: usize = 255;

/// The rewritten text layer: operators replacing some of the page's operators (which go), and
/// the invisible fonts they name.
#[derive(Debug, Default)]
pub(crate) struct Layer {
    pub replace: HashMap<usize, Vec<Op>>,
    pub fonts: Vec<(String, Vec<String>)>,
}

/// A font name that is the same exactly when the glyph list is (FNV-1a over it).
fn font_name(glyphs: &[String]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for g in glyphs {
        for b in g.bytes().chain([0u8]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("PCScanT{h:016x}")
}

/// Where `w`'s text matrix is along its text line matrix (text space): `tm = [1 0 0 1 dx 0] × tlm`.
fn offset_on_line(w: &ShownWord) -> f64 {
    let ([a, b, ..], [.., e, f]) = (w.tlm, w.tlm);
    if a.abs() >= b.abs() { if a.abs() < 1e-12 { 0.0 } else { (w.tm[4] - e) / a } } else { (w.tm[5] - f) / b }
}

/// A `TJ` that moves the text position `advance` (text space) and draws nothing.
fn advance_by(advance: f64, unit: f64) -> Option<Op> {
    let n = -advance * 1000.0 / unit;
    (n.is_finite() && unit.abs() > 1e-12 && n.abs() < 1e9).then(|| Op::new("TJ", vec![Object::Array(vec![num(n)])]))
}

/// The layer replacing `old` (the invisible words of the edited lines) by `lines` (each the new
/// words of one line, in order). `ops` are the page's operators parsed joined.
pub(crate) fn rewrite(old: &[&ShownWord], ops: &[Op], lines: &[Vec<LayerWord>]) -> Option<Layer> {
    let first = old.iter().min_by_key(|w| w.op)?;
    // Every character drawn gets a code in an invisible font, in order of first use.
    let mut chars: Vec<char> = Vec::new();
    let mut index: HashMap<char, usize> = HashMap::new();
    for c in lines.iter().flatten().flat_map(|w| w.text.chars()) {
        index.entry(c).or_insert_with(|| {
            chars.push(c);
            chars.len() - 1
        });
    }
    let fonts: Vec<(String, Vec<String>)> = chars
        .chunks(GLYPHS)
        .map(|chunk| {
            let glyphs: Vec<String> = chunk.iter().map(|c| c.to_string()).collect();
            (font_name(&glyphs), glyphs)
        })
        .collect();
    let inverse = Matrix(first.ctm).invert()?;
    // The words written again count as checked: a recognised word's stored confidence (marked
    // content around the old first word, see `crate::recognized`) doesn't carry over to them.
    let mut checked = pdfcraft_cos::Dict::new();
    checked.set(crate::recognized::CONFIDENCE_KEY.to_vec(), Object::Int(1));
    let mut new = vec![
        Op::new("BDC", vec![Object::name("Span"), Object::Dict(checked)]),
        Op::new("Tc", vec![Object::Int(0)]),
        Op::new("Tw", vec![Object::Int(0)]),
        Op::new("Tz", vec![Object::Int(100)]),
        Op::new("Ts", vec![Object::Int(0)]),
    ];
    let mut current: Option<usize> = None;
    for w in lines.iter().flatten() {
        let n = w.text.chars().count();
        let l = w.across[0].hypot(w.across[1]);
        if n == 0 || l.is_nan() || l <= 1e-9 {
            continue;
        }
        // Each glyph is one em wide: the em is stretched along the baseline to fit the word.
        let user = Matrix([w.across[0] / n as f64, w.across[1] / n as f64, w.up[0], w.up[1], w.origin[0], w.origin[1]]);
        let tm = user.then(&inverse);
        if !tm.0.iter().all(|v| v.is_finite()) {
            continue;
        }
        new.push(Op::new("Tm", tm.0.iter().map(|v| num(*v)).collect()));
        // Runs of characters in one font; the text position carries on across a font change.
        let mut run: Option<(usize, Vec<u8>)> = None;
        let flush = |new: &mut Vec<Op>, run: &mut Option<(usize, Vec<u8>)>, current: &mut Option<usize>| {
            if let Some((f, codes)) = run.take()
                && let Some((name, _)) = fonts.get(f)
            {
                if *current != Some(f) {
                    new.push(Op::new("Tf", vec![Object::name(name), Object::Int(1)]));
                    *current = Some(f);
                }
                new.push(Op::new("Tj", vec![string(codes)]));
            }
        };
        for c in w.text.chars() {
            let Some(&i) = index.get(&c) else { continue };
            let (f, code) = (i / GLYPHS, (i % GLYPHS + 1) as u8);
            if run.as_ref().is_some_and(|(rf, _)| *rf != f) {
                flush(&mut new, &mut run, &mut current);
            }
            run.get_or_insert_with(|| (f, Vec::new())).1.push(code);
        }
        flush(&mut new, &mut run, &mut current);
    }
    new.push(Op::new("EMC", Vec::new()));
    // Back to the state the first old word was drawn in, and to where it left the text position.
    new.extend(first.state.iter().cloned());
    new.push(Op::new("Tm", first.tlm.iter().map(|v| num(*v)).collect()));
    new.extend(advance_by(offset_on_line(first) + first.advance, first.unit));
    let mut replace = HashMap::new();
    replace.insert(first.op, new);
    for w in old.iter().filter(|w| w.op != first.op) {
        let mut v = Vec::new();
        match ops.get(w.op) {
            Some(op) if op.is("'") => v.push(Op::new("T*", Vec::new())),
            Some(op) if op.is("\"") => {
                v.extend(op.operands.first().map(|aw| Op::new("Tw", vec![aw.clone()])));
                v.extend(op.operands.get(1).map(|ac| Op::new("Tc", vec![ac.clone()])));
                v.push(Op::new("T*", Vec::new()));
            }
            _ => {}
        }
        v.extend(advance_by(w.advance, w.unit));
        replace.insert(w.op, v);
    }
    Some(Layer { replace, fonts })
}

/// Tag of the marked content around the letters a vector-mode scan edit draws.
pub(crate) const INK_TAG: &str = "PCScanInk";

/// The operators of the letters earlier vector-mode edits drew (marked content [`INK_TAG`] with a
/// `/Box`) whose box's centre lies in one of `regions` (user space boxes): they go when the words
/// they stand for are edited again.
pub(crate) fn ink_over(ops: &[Op], regions: &[[f64; 4]]) -> HashSet<usize> {
    let mut out = HashSet::new();
    let mut i = 0usize;
    while let Some(op) = ops.get(i) {
        let tagged = op.is("BDC") && op.name(0) == Some(INK_TAG.as_bytes());
        let centre = tagged
            .then(|| op.operands.get(1).and_then(Object::as_dict).and_then(|d| d.get(b"Box")).and_then(Object::as_array).cloned())
            .flatten()
            .and_then(|a| {
                let v: Vec<f64> = a.iter().filter_map(Object::as_f64).collect();
                let b = <[f64; 4]>::try_from(v).ok()?;
                Some([(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0])
            });
        let Some(c) = centre else {
            i += 1;
            continue;
        };
        // Through the matching EMC.
        let mut depth = 0usize;
        let mut end = i;
        for (j, o) in ops.iter().enumerate().skip(i) {
            if o.is("BDC") || o.is("BMC") {
                depth += 1;
            } else if o.is("EMC") {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end = j;
                    break;
                }
            }
            end = j;
        }
        if regions.iter().any(|r| (r[0]..=r[2]).contains(&c[0]) && (r[1]..=r[3]).contains(&c[1])) {
            out.extend(i..=end);
        }
        i = end + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(op: usize, tm: [f64; 6], tlm: [f64; 6], advance: f64) -> ShownWord {
        ShownWord {
            text: "x".into(),
            quad: [[0.0; 2]; 3],
            op,
            tm,
            tlm,
            ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            advance,
            unit: 10.0,
            state: vec![Op::new("Tf", vec![Object::name("F1"), Object::Int(10)])],
        }
    }

    #[test]
    fn the_layer_writes_the_new_words_and_restores_the_text_position() {
        let ops: Vec<Op> = (0..4).map(|_| Op::new("Tj", vec![string(b"x".to_vec())])).collect();
        // The first word starts 5 units along its line matrix and advances 20.
        let a = word(1, [1.0, 0.0, 0.0, 1.0, 105.0, 50.0], [1.0, 0.0, 0.0, 1.0, 100.0, 50.0], 20.0);
        let b = word(3, [1.0, 0.0, 0.0, 1.0, 140.0, 50.0], [1.0, 0.0, 0.0, 1.0, 140.0, 50.0], 30.0);
        let new = vec![vec![
            LayerWord { text: "Hi".into(), origin: [100.0, 50.0], across: [20.0, 0.0], up: [0.0, 12.0] },
            LayerWord { text: "you".into(), origin: [130.0, 50.0], across: [30.0, 0.0], up: [0.0, 12.0] },
        ]];
        let layer = rewrite(&[&a, &b], &ops, &new).unwrap();
        assert_eq!(layer.fonts.len(), 1);
        assert_eq!(layer.fonts[0].1, ["H", "i", "y", "o", "u"]);
        let first = &layer.replace[&1];
        let names: Vec<&[u8]> = first.iter().map(|o| o.op.as_slice()).collect();
        assert_eq!(names, [&b"BDC"[..], b"Tc", b"Tw", b"Tz", b"Ts", b"Tm", b"Tf", b"Tj", b"Tm", b"Tj", b"EMC", b"Tf", b"Tm", b"TJ"]);
        // The words written again are marked checked: no recognition confidence carries over.
        let props = first[0].operands[1].as_dict().unwrap();
        assert_eq!(props.get(crate::recognized::CONFIDENCE_KEY).and_then(Object::as_f64), Some(1.0));
        // "Hi": two one-em glyphs over 20 units, an em of 12.
        assert_eq!(first[5].nums::<6>().unwrap(), [10.0, 0.0, 0.0, 12.0, 100.0, 50.0]);
        // Back to 5 + 20 units along the old line matrix: -25 × 1000 / 10.
        let back = first.last().unwrap().operands[0].as_array().unwrap()[0].as_f64().unwrap();
        assert!((back + 2500.0).abs() < 1e-9, "{back}");
        // The other word moves the position by what it drew.
        let other = &layer.replace[&3];
        assert_eq!(other.len(), 1);
        assert!((other[0].operands[0].as_array().unwrap()[0].as_f64().unwrap() + 3000.0).abs() < 1e-9);
    }

    #[test]
    fn letters_drawn_by_an_earlier_edit_are_found_by_their_box() {
        let mut props = pdfcraft_cos::Dict::new();
        props.set(b"Box".to_vec(), Object::Array([10, 10, 30, 20].map(Object::Int).to_vec()));
        let ops = vec![
            Op::new("q", vec![]),
            Op::new("BDC", vec![Object::name(INK_TAG), Object::Dict(props.clone())]),
            Op::new("f", vec![]),
            Op::new("EMC", vec![]),
            Op::new("BDC", vec![Object::name("Other"), Object::Dict(props)]),
            Op::new("EMC", vec![]),
            Op::new("Q", vec![]),
        ];
        assert_eq!(ink_over(&ops, &[[0.0, 0.0, 25.0, 25.0]]), HashSet::from([1, 2, 3]));
        assert!(ink_over(&ops, &[[50.0, 0.0, 60.0, 25.0]]).is_empty());
    }
}
