//! Scan & OCR ▸ Correct recognized text: accept a doubtful recognised word as it is, or correct
//! its text, in the recognised text layer ([`crate::recognized`]).
//!
//! Recognition stores how sure it was of each word in marked content `/Span << /PCConf c >> BDC
//! … EMC` around the word. *Accepting* a word sets that confidence to 1 and changes nothing else.
//! *Correcting* a word writes its new text in the invisible layer only, in the place of the old
//! word (the picture already shows the right word; recognition read it wrongly), or, with
//! `repaint`, edits the word as Edit text does, which also paints the new letters over a scan
//! ([`crate::replace_word`]). Either way the word counts as sure afterwards.

use std::collections::{HashMap, HashSet};

use pdfcraft_content::{Matrix, Op, Pieces, num, string};
use pdfcraft_cos::{Dict, Document, Object};

use crate::EditError;
use crate::recognized::{CONFIDENCE_KEY, Located, located_words};
use crate::text::{ShownWord, content_streams, page_dict, rewritten_contents, splice};

/// The most characters a corrected word may have (one invisible font holds 255 glyphs).
pub const MAX_WORD_CHARS: usize = 200;

/// An invisible font to add to the page: its resource name and the text each code stands for.
type InvisibleFont = (String, Vec<String>);

/// Most glyphs one invisible font has (one-byte codes, 0 unused).
const GLYPHS: usize = 255;

/// The property list of a `BDC` with the confidence set to 1: the tag as it was, and its
/// properties (named ones copied in) with `PCConf 1`.
fn sure(doc: &Document, op: &Op, properties: &Dict) -> Op {
    let tag = op.operands.first().cloned().unwrap_or_else(|| Object::name("Span"));
    let mut dict = match op.operands.get(1) {
        Some(Object::Dict(d)) => d.clone(),
        Some(Object::Name(n)) => properties.get(n).map(|p| doc.resolve(p)).and_then(|p| p.as_dict().cloned()).unwrap_or_default(),
        _ => Dict::new(),
    };
    dict.set(CONFIDENCE_KEY.to_vec(), Object::Int(1));
    Op::new("BDC", vec![tag, Object::Dict(dict)])
}

/// Replace operators of `page`'s content (`replace`: operator number → what stands in its place,
/// as numbered by [`located_words`]) and add the invisible `fonts` the new operators name.
fn rewrite_page(doc: &mut Document, page: usize, replace: &HashMap<usize, Vec<Op>>, fonts: &[InvisibleFont]) -> Result<(), EditError> {
    let p = page_dict(doc, page)?;
    let streams = content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let new_data = splice(&pieces, &ops, |i| match replace.get(&i) {
        Some(v) => (v.clone(), false),
        None => (Vec::new(), true),
    });
    let contents = rewritten_contents(doc, &streams, new_data);
    let mut res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    if !fonts.is_empty() {
        let mut have = res.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap_or_default();
        let mut empty = None;
        for (name, glyphs) in fonts {
            if !have.contains(name.as_bytes()) {
                let e = *empty.get_or_insert_with(|| doc.add(Object::Stream(pdfcraft_cos::Stream::flate(Dict::new(), b""))));
                let f = crate::invisible_font(doc, glyphs, e);
                have.set(name.clone().into_bytes(), Object::Ref(f));
            }
        }
        res.set(b"Font".to_vec(), Object::Dict(have));
    }
    doc.update_dict(p.obj, |d| {
        d.set(b"Contents".to_vec(), contents);
        d.set(b"Resources".to_vec(), Object::Dict(res));
    })?;
    Ok(())
}

fn no_such_word(page: usize, index: usize, count: usize) -> EditError {
    EditError::Invalid(format!("page {} has {count} recognised words, not {}", page + 1, index.saturating_add(1)))
}

/// The page's properties resources (named property lists of marked content).
fn properties_of(doc: &Document, page: usize) -> Result<Dict, EditError> {
    let p = page_dict(doc, page)?;
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    Ok(res.get(b"Properties").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default())
}

/// The operators of `page`, numbered as [`located_words`] numbers them.
fn page_ops(doc: &Document, page: usize) -> Result<Vec<Op>, EditError> {
    let p = page_dict(doc, page)?;
    let pieces = Pieces::join(&content_streams(doc, &p.dict).into_iter().map(|(_, d)| d).collect::<Vec<_>>());
    Ok(pieces.parse().ops)
}

/// Mark the recognised words `words` of `page` (0-based, positions in
/// [`crate::recognized_words`]) as sure: their confidence becomes 1 and nothing else changes
/// (Acrobat's "Accept"). Returns how many words were doubtful before. Words that are already sure
/// leave the page untouched.
pub fn accept_words(doc: &mut Document, page: usize, words: &[usize]) -> Result<usize, EditError> {
    let located = located_words(doc, page)?;
    let mut marks: HashSet<usize> = HashSet::new();
    let mut doubtful = 0usize;
    for &i in words {
        let l = located.get(i).ok_or_else(|| no_such_word(page, i, located.len()))?;
        if l.word.confidence < 1.0 {
            doubtful += 1;
            marks.insert(l.mark);
        }
    }
    if marks.is_empty() {
        return Ok(0);
    }
    let ops = page_ops(doc, page)?;
    let properties = properties_of(doc, page)?;
    let replace: HashMap<usize, Vec<Op>> =
        marks.into_iter().filter_map(|m| ops.get(m).filter(|o| o.is("BDC")).map(|o| (m, vec![sure(doc, o, &properties)]))).collect();
    rewrite_page(doc, page, &replace, &[])?;
    Ok(doubtful)
}

/// A font name that is the same exactly when the glyph list is (FNV-1a over it): the scan edit's
/// invisible fonts are named the same way, so equal fonts are shared.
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

/// Where `w`'s text matrix is along its text line matrix (text space).
fn offset_on_line(w: &ShownWord) -> f64 {
    let ([a, b, ..], [.., e, f]) = (w.tlm, w.tlm);
    if a.abs() >= b.abs() { if a.abs() < 1e-12 { 0.0 } else { (w.tm[4] - e) / a } } else { (w.tm[5] - f) / b }
}

/// A `TJ` that moves the text position `advance` (text space) and draws nothing.
fn advance_by(advance: f64, unit: f64) -> Option<Op> {
    let n = -advance * 1000.0 / unit;
    (n.is_finite() && unit.abs() > 1e-12 && n.abs() < 1e9).then(|| Op::new("TJ", vec![Object::Array(vec![num(n)])]))
}

/// The operators that draw `text` in an invisible font over the box of `old` (one drawn word of
/// the recognised layer) in its place, and leave the text state and position as `old` left them.
/// The font: its name and glyphs.
fn replacement(old: &ShownWord, text: &str) -> Result<(Vec<Op>, InvisibleFont), EditError> {
    let bad = || EditError::Invalid("the recognised word's position can't be read".into());
    let ctm = Matrix(old.ctm);
    let inverse = ctm.invert().ok_or_else(bad)?;
    let m = Matrix(old.tm).then(&ctm);
    let find = |name: &str| old.state.iter().rev().find(|o| o.is(name)).and_then(|o| o.operands.last().and_then(Object::as_f64));
    let size = find("Tf").unwrap_or(1.0);
    let rise = find("Ts").unwrap_or(0.0);
    let [a, b, _] = old.quad;
    let across = [b[0] - a[0], b[1] - a[1]];
    let up = [m.0[2] * size, m.0[3] * size];
    let origin = [m.0[4] + rise * m.0[2], m.0[5] + rise * m.0[3]];
    // Each glyph is one em wide: the em is stretched along the baseline to fit the old box.
    let mut chars: Vec<char> = Vec::new();
    let mut index: HashMap<char, usize> = HashMap::new();
    for c in text.chars() {
        index.entry(c).or_insert_with(|| {
            chars.push(c);
            chars.len() - 1
        });
    }
    if chars.len() > GLYPHS {
        return Err(EditError::Invalid(format!("a word can have at most {MAX_WORD_CHARS} characters")));
    }
    let n = text.chars().count() as f64;
    let user = Matrix([across[0] / n, across[1] / n, up[0], up[1], origin[0], origin[1]]);
    let tm = user.then(&inverse);
    if !tm.0.iter().all(|v| v.is_finite()) || n < 1.0 {
        return Err(bad());
    }
    let glyphs: Vec<String> = chars.iter().map(|c| c.to_string()).collect();
    let name = font_name(&glyphs);
    let codes: Vec<u8> = text.chars().filter_map(|c| index.get(&c).map(|i| (i + 1) as u8)).collect();
    let mut new = vec![
        Op::new("Tc", vec![Object::Int(0)]),
        Op::new("Tw", vec![Object::Int(0)]),
        Op::new("Tz", vec![Object::Int(100)]),
        Op::new("Ts", vec![Object::Int(0)]),
        Op::new("Tm", tm.0.iter().map(|v| num(*v)).collect()),
        Op::new("Tf", vec![Object::name(&name), Object::Int(1)]),
        Op::new("Tj", vec![string(codes)]),
    ];
    // Back to the state the old word was drawn in, and to where it left the text position.
    new.extend(old.state.iter().cloned());
    new.push(Op::new("Tm", old.tlm.iter().map(|v| num(*v)).collect()));
    new.extend(advance_by(offset_on_line(old) + old.advance, old.unit));
    Ok((new, (name, glyphs)))
}

/// What a corrected word's text is checked and written as: trimmed, one line, not too long.
fn clean(text: &str) -> Result<String, EditError> {
    let t: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        return Err(EditError::Invalid("type the word's text".into()));
    }
    if t.chars().count() > MAX_WORD_CHARS {
        return Err(EditError::Invalid(format!("a word can have at most {MAX_WORD_CHARS} characters")));
    }
    if t.chars().any(char::is_control) {
        return Err(EditError::Invalid("a word can't hold control characters".into()));
    }
    Ok(t)
}

/// Which space-separated word of line `line` (as [`crate::replace_word`] counts) the drawn word
/// `drawn` is part of.
fn word_number(doc: &Document, page: usize, line: usize, drawn: usize) -> Result<usize, EditError> {
    let lines = crate::text::text_lines(doc, page)?;
    let l = lines.get(line).ok_or_else(|| EditError::Invalid("the recognised word's line moved".into()))?;
    (0..l.words.len())
        .find(|&k| crate::scan::word_range(l, k).is_some_and(|r| r.contains(&drawn)))
        .ok_or_else(|| EditError::Invalid("the recognised word isn't part of its line's text".into()))
}

/// Correct recognised word `index` of `page` (0-based, a position in
/// [`crate::recognized_words`]) to `text`, and count it as sure.
///
/// Without `repaint` only the invisible text changes: the picture already shows the right word,
/// the recognition misread it (Acrobat's "Correct"). With `repaint` the word is edited as Edit text
/// edits it ([`crate::replace_word`]): over a scan the new letters are painted into the picture.
/// `was`, when given, is the text the caller saw; if the word has since changed the edit is
/// refused instead of correcting another word.
pub fn correct_word(doc: &mut Document, page: usize, index: usize, was: Option<&str>, text: &str, repaint: bool) -> Result<(), EditError> {
    let text = clean(text)?;
    let located = located_words(doc, page)?;
    let l: &Located = located.get(index).ok_or_else(|| no_such_word(page, index, located.len()))?;
    if was.is_some_and(|w| w != l.word.text) {
        return Err(EditError::Invalid(format!(
            "recognised word {} of page {} is now \"{}\", not \"{}\"; list the suspects again",
            index + 1,
            page + 1,
            l.word.text,
            was.unwrap_or_default()
        )));
    }
    if repaint {
        let word = word_number(doc, page, l.line, l.drawn)?;
        let line = l.line;
        crate::replace_word(doc, page, line, word, &text)?;
        return Ok(());
    }
    // Stored as the layer's own words are: right-to-left words in the order the page draws them.
    let drawn = if text.chars().any(crate::bidi::is_rtl) { crate::bidi::to_visual(&text) } else { text.clone() };
    let (new, font) = replacement(&l.shown, &drawn)?;
    let ops = page_ops(doc, page)?;
    let properties = properties_of(doc, page)?;
    let mut replace: HashMap<usize, Vec<Op>> = HashMap::new();
    replace.insert(l.shown.op, new);
    if let Some(o) = ops.get(l.mark).filter(|o| o.is("BDC")) {
        replace.insert(l.mark, vec![sure(doc, o, &properties)]);
    }
    rewrite_page(doc, page, &replace, &[font])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ocr_suspects, recognized_words};

    /// A one-page document with the recognised layer `layer` (invisible Helvetica `/PCHelv`).
    fn page_with(layer: &str) -> Document {
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /Resources << /Properties << /P1 4 0 R >> >> >>".to_string(),
            "<< /PCConf 0.3 /Extra (kept) >>".to_string(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        let mut doc = Document::open(std::sync::Arc::new(out)).unwrap();
        crate::stamp_invisible_text(&mut doc, 0, "OCR", layer.as_bytes().to_vec(), &[]).unwrap();
        doc
    }

    const LAYER: &str = "/OCR BMC\nBT\n3 Tr\n/PCHelv 1 Tf\n/Span <</PCConf 0.62>> BDC\n40 0 0 10 100 700 Tm (Helo) Tj\nEMC\n\
/Span <</PCConf 1>> BDC\n40 0 0 10 200 700 Tm (World) Tj\nEMC\n/Span /P1 BDC\n40 0 0 10 100 680 Tm (Namd) Tj\nEMC\n\
/Span <</PCConf 0.4>> BDC\n40 0 0 10 200 680 Tm (zebra) Tj\nEMC\nET\nEMC\n";

    /// The same place along the line, and the same height give or take the font's own ascent and
    /// descent (the invisible font's are Helvetica's, the test page names no font).
    fn same_box(a: &[f64; 4], b: &[f64; 4]) -> bool {
        (a[0] - b[0]).abs() < 0.5 && (a[2] - b[2]).abs() < 0.5 && (a[1] - b[1]).abs() < 2.0 && (a[3] - b[3]).abs() < 2.0
    }

    fn texts(doc: &Document) -> Vec<(String, f32)> {
        recognized_words(doc, 0).unwrap().into_iter().map(|w| (w.text, w.confidence)).collect()
    }

    #[test]
    fn accepting_a_word_makes_it_sure_and_changes_nothing_else() {
        let mut doc = page_with(LAYER);
        let before = recognized_words(&doc, 0).unwrap();
        assert_eq!(texts(&doc), [("Helo".into(), 0.62), ("World".into(), 1.0), ("Namd".into(), 0.3), ("zebra".into(), 0.4)]);
        // Suspects are worst first; their index names them.
        let suspects = ocr_suspects(&doc, 0, 0.8).unwrap();
        assert_eq!(suspects.iter().map(|w| (w.text.as_str(), w.index)).collect::<Vec<_>>(), [("Namd", 2), ("zebra", 3), ("Helo", 0)]);
        assert_eq!(accept_words(&mut doc, 0, &[2]).unwrap(), 1);
        let after = recognized_words(&doc, 0).unwrap();
        assert_eq!(after.iter().map(|w| w.confidence).collect::<Vec<_>>(), [0.62, 1.0, 1.0, 0.4]);
        // Nothing but the confidence moved: same words, same boxes. The named property list the
        // word shared is untouched for the others.
        assert_eq!(after.iter().map(|w| (&w.text, w.rect)).collect::<Vec<_>>(), before.iter().map(|w| (&w.text, w.rect)).collect::<Vec<_>>());
        // Accepting a sure word again changes nothing, not even the content.
        let bytes = page_ops(&doc, 0).unwrap().len();
        assert_eq!(accept_words(&mut doc, 0, &[2, 1]).unwrap(), 0);
        assert_eq!(page_ops(&doc, 0).unwrap().len(), bytes);
        // Several at once; an index past the end is refused and changes nothing.
        assert!(matches!(accept_words(&mut doc, 0, &[0, 9]), Err(EditError::Invalid(_))));
        assert_eq!(texts(&doc)[0].1, 0.62);
        assert_eq!(accept_words(&mut doc, 0, &[0, 3]).unwrap(), 2);
        assert!(ocr_suspects(&doc, 0, 0.99).unwrap().is_empty());
        assert!(matches!(accept_words(&mut doc, 5, &[0]), Err(EditError::NoSuchPage(5))));
    }

    #[test]
    fn correcting_a_word_rewrites_only_the_invisible_text() {
        let mut doc = page_with(LAYER);
        let before = recognized_words(&doc, 0).unwrap();
        correct_word(&mut doc, 0, 0, Some("Helo"), "Hello", false).unwrap();
        let after = recognized_words(&doc, 0).unwrap();
        assert_eq!(after.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hello", "World", "Namd", "zebra"]);
        // The corrected word counts as sure, the others keep what they had.
        assert_eq!(after.iter().map(|w| w.confidence).collect::<Vec<_>>(), [1.0, 1.0, 0.3, 0.4]);
        // It sits in the same box, so selection and search highlight the right place.
        assert!(same_box(&after[0].rect, &before[0].rect), "{:?} vs {:?}", after[0].rect, before[0].rect);
        // The other words did not move.
        for i in 1..4 {
            assert_eq!(after[i].rect, before[i].rect);
        }
        // A longer, a shorter and a non-Latin correction still fill the box.
        correct_word(&mut doc, 0, 3, None, "Zebra stripes", false).unwrap();
        correct_word(&mut doc, 0, 2, None, "Ünï", false).unwrap();
        let again = recognized_words(&doc, 0).unwrap();
        assert_eq!(again.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hello", "World", "Ünï", "Zebra stripes"]);
        for i in 0..4 {
            assert!(same_box(&again[i].rect, &before[i].rect), "word {i}: {:?} vs {:?}", again[i].rect, before[i].rect);
        }
        // The text extracts as the correction.
        let lines = crate::text::text_lines(&doc, 0).unwrap();
        let all: String = lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>().join("\n");
        assert!(all.contains("Hello") && all.contains("Ünï") && all.contains("Zebra stripes"), "{all}");
        assert!(!all.contains("Helo") && !all.contains("Namd"), "{all}");
    }

    #[test]
    fn a_correction_is_checked_before_it_is_written() {
        let mut doc = page_with(LAYER);
        let n = page_ops(&doc, 0).unwrap().len();
        // The word moved since the list was made.
        assert!(
            matches!(correct_word(&mut doc, 0, 0, Some("World"), "x", false), Err(EditError::Invalid(m)) if m.contains("list the suspects again"))
        );
        for bad in ["", "   ", "a\u{0}b", &"x".repeat(MAX_WORD_CHARS + 1)] {
            assert!(matches!(correct_word(&mut doc, 0, 0, None, bad, false), Err(EditError::Invalid(_))), "{bad:?}");
        }
        assert!(matches!(correct_word(&mut doc, 0, 40, None, "x", false), Err(EditError::Invalid(_))));
        assert!(matches!(correct_word(&mut doc, 3, 0, None, "x", false), Err(EditError::NoSuchPage(3))));
        assert_eq!(page_ops(&doc, 0).unwrap().len(), n, "nothing was written");
        // Whitespace is tidied.
        correct_word(&mut doc, 0, 0, None, "  Hello \n there ", false).unwrap();
        assert_eq!(texts(&doc)[0].0, "Hello there");
    }

    #[test]
    fn right_to_left_corrections_read_back_as_typed() {
        let mut doc = page_with(LAYER);
        for word in ["שלום", "مرحبا"] {
            correct_word(&mut doc, 0, 0, None, word, false).unwrap();
            assert_eq!(texts(&doc)[0].0, word);
        }
    }
}
