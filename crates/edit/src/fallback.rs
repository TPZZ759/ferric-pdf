//! Which face draws the characters an edit's own font lacks.
//!
//! A text in one script gets the single face [`pdfcraft_fonts::faces::face_for_descriptor`] picks. A
//! text that mixes scripts (`Hello مرحبا 你好 नमस्ते`) used to need one face with every glyph, and
//! otherwise fell back to the standard fonts, which cannot show most of it. Now each stretch of
//! one script gets its own face ([`pdfcraft_fonts::faces::faces_for_runs`]) and the faces are
//! combined into one ([`pdfcraft_fonts::faces::Face::with_fallbacks`]), so the Type 3 font the glyphs go
//! into ([`crate::text::outline_type3`]) draws each character with the face of its script, and
//! the line keeps its single fallback font.

use pdfcraft_fonts::faces::{self, Face};
use pdfcraft_fonts::pdf::Metrics;

/// The face that draws `text` for a line set in `base_font`: `original` is the line's font when it
/// is known (its `/FontDescriptor` weight, italic angle and flags decide the style), else `bold`
/// and `italic` from the name. `None` when some character has no face anywhere.
pub(crate) fn face_for(base_font: &str, original: Option<&Metrics>, bold: bool, italic: bool, text: &str) -> Option<Face> {
    match original {
        Some(m) => faces::face_for_runs(base_font, m.weight, m.italic_angle, m.flags, text),
        None => faces::face_for_runs(base_font, if bold { 700.0 } else { 400.0 }, if italic { -12.0 } else { 0.0 }, 0, text),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pdfcraft_cos::{Document, SaveOptions, write_incremental};

    use crate::text;

    /// A page with one line set in a subset font nothing on a machine has installed, which holds
    /// only `a` and `b`.
    fn page() -> Document {
        let content = "BT /F1 12 Tf 72 700 Td (ab) Tj ET";
        let objs: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Mystery /FirstChar 97 /LastChar 98 /Widths [500 520] /Encoding /WinAnsiEncoding >>"
                .into(),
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
        Document::open(Arc::new(out)).unwrap()
    }

    fn models_fetched() -> bool {
        let found = pdfcraft_fonts::faces::look_alike_dirs().iter().any(|d| {
            ["lookalike-naskharabic.ttf", "lookalike-bizudpgothic-regular.ttf", "lookalike-sansdevanagari.ttf"].iter().all(|f| d.join(f).is_file())
        });
        if !found {
            eprintln!("skipped: the look-alike fonts are not fetched (cargo xtask models, or set PDFCRAFT_MODELS)");
        }
        found
    }

    #[test]
    fn a_line_of_four_scripts_is_drawn_by_one_type3_font_with_a_face_per_script() {
        if !models_fetched() {
            return;
        }
        let text_in = "Hello مرحبا 你好 नमस्ते";
        let mut doc = page();
        let edit = text::replace_line(&mut doc, 0, 0, text_in).expect("a mixed-script line can be edited");
        let label = edit.substituted.expect("the missing glyphs come from a fallback");
        for family in ["Noto Sans", "Noto Naskh Arabic", "BIZ UDPGothic", "Noto Sans Devanagari"] {
            assert!(label.contains(family), "{label}");
        }
        assert!(label.ends_with("(look-alike)"), "{label}");
        // One Type 3 font holds every glyph, drawn with real outlines, and each has a width.
        let bytes = write_incremental(&doc, &SaveOptions::default()).expect("saves");
        let doc = Document::open(Arc::new(bytes)).unwrap();
        let page = &pdfcraft_model::pages(&doc)[0];
        let res = doc.resolve(page.dict.get(b"Resources").unwrap());
        let fonts = doc.resolve(res.as_dict().unwrap().get(b"Font").unwrap()).as_dict().unwrap().clone();
        let type3: Vec<_> =
            fonts.iter().filter(|(_, v)| doc.resolve(v).as_dict().is_some_and(|d| d.name(b"Subtype") == Some(&b"Type3"[..]))).collect();
        assert_eq!(type3.len(), 1, "one fallback font for the line");
        let font = doc.resolve(type3[0].1).as_dict().unwrap().clone();
        let procs = doc.resolve(font.get(b"CharProcs").unwrap()).as_dict().unwrap().clone();
        let distinct: std::collections::BTreeSet<char> = text_in.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(procs.iter().count() >= distinct.len(), "{} glyphs for {} letters", procs.iter().count(), distinct.len());
        let drawn = procs
            .iter()
            .filter(|(_, v)| {
                crate::stream_bytes(&doc, v).is_some_and(|b| {
                    let proc = String::from_utf8_lossy(&b);
                    proc.contains(" c\n") || proc.contains(" l\n")
                })
            })
            .count();
        assert!(drawn >= distinct.len(), "{drawn} outlined glyphs for {} letters", distinct.len());
        // Copy and search read the Chinese and the Hindi back.
        let read: String = text::text_lines(&doc, 0).unwrap().iter().map(|l| l.text.clone()).collect::<Vec<_>>().join(" ");
        assert!(read.contains("你好") && read.contains("नमस्ते") && read.contains("Hello"), "{read}");
    }

    #[test]
    fn a_line_in_one_script_still_gets_that_script_s_single_face() {
        if !models_fetched() {
            return;
        }
        for (text_in, family) in [("مرحبا", "Noto Naskh Arabic"), ("你好", "BIZ UDPGothic"), ("नमस्ते", "Noto Sans Devanagari")] {
            let mut doc = page();
            let label = text::replace_line(&mut doc, 0, 0, text_in).unwrap().substituted.unwrap();
            assert_eq!(label, format!("{family} (look-alike)"), "{text_in}");
        }
    }

    #[test]
    fn a_character_no_face_has_is_a_clear_error_not_a_panic() {
        if !models_fetched() {
            return;
        }
        let mut doc = page();
        // U+E000 (private use) has a glyph in no face: the line falls back as before.
        let outcome = text::replace_line(&mut doc, 0, 0, "Hello \u{e000} مرحبا");
        if let Ok(edit) = outcome {
            assert!(edit.substituted.is_none_or(|s| !s.contains("Naskh")), "no face can show the whole line");
        }
    }
}
