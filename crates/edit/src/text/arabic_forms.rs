//! An Arabic letter's contextual forms as the page draws them in a font, learned from the page's
//! own words. A subset's ToUnicode often names every form of a letter as the bare letter, so the
//! font's mapping can't tell an edit which code draws, say, the initial form; the page's words can:
//! each glyph's form follows from its neighbours. An edit then shows a word's letters in the forms
//! their new neighbours need with the font's own glyphs, where the page has drawn them.

use std::collections::HashMap;

use pdfcraft_content::Op;

use super::{Shown, TextLine, patch};
use crate::bidi;

/// Arabic letters and the marks they carry (no digits or punctuation).
fn arabic(c: char) -> bool {
    matches!(u32::from(c), 0x0610..=0x061A | 0x0620..=0x065F | 0x066E..=0x06D3 | 0x06D5..=0x06ED | 0x06FA..=0x06FF | 0x0750..=0x077F)
}

/// The presentation forms (and lam-alef ligatures) the page draws in font resource `font`, each
/// with its code bytes in drawing order, from the words of `lines` set in it.
pub(super) fn learned_forms(lines: &[TextLine], ops: &[Op], shown: &[Shown], font: &str) -> HashMap<char, Vec<u8>> {
    let by_op: HashMap<usize, &Shown> = shown.iter().map(|s| (s.op, s)).collect();
    let mut out = HashMap::new();
    for line in lines.iter().filter(|l| l.font == font && !l.vertical && l.text.chars().any(arabic)).take(2048) {
        let Some(words) = patch::line_words(line, ops, &by_op) else { continue };
        for word in words {
            // Runs of Arabic glyphs inside the word (a word may end in a comma).
            let mut run: Vec<(Vec<u8>, String)> = Vec::new();
            for (bytes, text) in word.into_iter().chain(std::iter::once((Vec::new(), String::new()))) {
                if !text.is_empty() && text.chars().all(arabic) {
                    run.push((bytes, text));
                } else {
                    learn(&run, &mut out);
                    run.clear();
                }
            }
        }
    }
    out
}

/// Learns the forms of one run of Arabic glyphs (in drawing order, so the word's last letter
/// first): the forms its letters take in logical order, matched glyph for glyph. A run that doesn't
/// match (a font with forms of its own) teaches nothing.
fn learn(run: &[(Vec<u8>, String)], out: &mut HashMap<char, Vec<u8>>) {
    let logical: Vec<&(Vec<u8>, String)> = run.iter().rev().collect();
    let text: String = logical.iter().map(|g| g.1.as_str()).collect();
    let shaped: Vec<char> = bidi::shape_arabic(&text).chars().collect();
    let mut seen: Vec<(char, Vec<u8>)> = Vec::new();
    let (mut g, mut f) = (0usize, 0usize);
    while let Some(glyph) = logical.get(g) {
        let Some(&form) = shaped.get(f) else { return };
        let letters = bidi::presentation_form(form).map_or_else(|| form.to_string(), |p| p.0);
        if letters == glyph.1 {
            seen.push((form, glyph.0.clone()));
            g += 1;
        } else if let Some(next) = logical.get(g + 1)
            && letters.chars().count() == 2
            && letters == format!("{}{}", glyph.1, next.1)
        {
            // A lam-alef ligature drawn as two glyphs: the alef is drawn first (left).
            let mut bytes = next.0.clone();
            bytes.extend_from_slice(&glyph.0);
            seen.push((form, bytes));
            g += 2;
        } else {
            return;
        }
        f += 1;
    }
    if f != shaped.len() {
        return;
    }
    for (form, bytes) in seen {
        if matches!(u32::from(form), 0xFB50..=0xFDFF | 0xFE70..=0xFEFF) {
            out.entry(form).or_insert(bytes);
        }
    }
}
