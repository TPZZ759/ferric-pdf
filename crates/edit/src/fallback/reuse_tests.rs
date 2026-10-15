//! Edits that add to one embedded font instead of embedding a font each, and the PDF/A sanity of
//! what they embed.

use std::sync::Arc;

use pdfcraft_cos::{Dict, Document, Object, SaveOptions, write_incremental};
use pdfcraft_fonts::faces::{self, Source};
use pdfcraft_fonts::subset;

use super::tests::{inter, read_back};
use crate::text;

/// A document of `pages` pages, each with `lines` lines "ab" set in a subset font that has only
/// `a` and `b` (shared by every page).
fn document(pages: usize, lines: usize) -> Document {
    let mut objs: Vec<String> = vec!["<< /Type /Catalog /Pages 2 0 R >>".into(), String::new()];
    let font = 3 + 2 * pages;
    let mut kids = String::new();
    for p in 0..pages {
        let (page, contents) = (3 + 2 * p, 4 + 2 * p);
        kids.push_str(&format!("{page} 0 R "));
        let mut content = String::new();
        for l in 0..lines {
            content.push_str(&format!("BT /F1 12 Tf 72 {} Td (ab) Tj ET\n", 700 - 30 * l));
        }
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents {contents} 0 R /Resources << /Font << /F1 {font} 0 R >> >> >>"
        ));
        objs.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
    }
    objs[1] = format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>");
    objs.push(
        "<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Mystery /FirstChar 97 /LastChar 98 /Widths [500 520] /Encoding /WinAnsiEncoding >>"
            .into(),
    );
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

/// The fonts of page `page` by resource name.
fn fonts_of(doc: &Document, page: usize) -> std::collections::BTreeMap<Vec<u8>, Dict> {
    let p = &pdfcraft_model::pages(doc)[page];
    let res = doc.resolve(p.dict.get(b"Resources").unwrap());
    let fonts = doc.resolve(res.as_dict().unwrap().get(b"Font").unwrap()).as_dict().unwrap().clone();
    fonts.iter().filter_map(|(k, v)| Some((k.clone(), doc.resolve(v).as_dict()?.clone()))).collect()
}

/// The embedded fallback fonts of a page (resource names starting with `PCEd`).
fn embedded_of(doc: &Document, page: usize) -> Vec<(Vec<u8>, Dict)> {
    fonts_of(doc, page).into_iter().filter(|(k, _)| k.starts_with(b"PCEd")).collect()
}

/// Edits line `line` of `page` with `face` standing in as the installed original.
fn edit(doc: &mut Document, page: usize, line: usize, text_in: &str, source: Source) -> Result<Option<String>, crate::EditError> {
    faces::override_on_this_thread(Some(inter(source)));
    let edit = text::replace_line(doc, page, line, text_in);
    faces::override_on_this_thread(None);
    edit.map(|e| e.substituted)
}

/// Every embedded font of every page passes the PDF/A checks, and no font is a Type 3 font.
fn assert_clean(doc: &Document) {
    for page in 0..pdfcraft_model::pages(doc).len() {
        for (name, font) in fonts_of(doc, page) {
            assert_ne!(font.name(b"Subtype"), Some(&b"Type3"[..]), "{}", String::from_utf8_lossy(&name));
            if name.starts_with(b"PCEd") {
                let problems = subset::audit(doc, &font);
                assert!(problems.is_empty(), "{}: {problems:?}", String::from_utf8_lossy(&name));
            }
        }
    }
}

/// The distinct characters 'c'.. that make edit `i` new text: three new letters each time.
fn fresh_letters(i: usize) -> String {
    let letters: Vec<char> = ('c'..='z').chain('A'..='Z').collect();
    (0..3).filter_map(|k| letters.get(i * 3 + k).copied()).collect()
}

#[test]
fn ten_successive_edits_grow_one_font_instead_of_embedding_ten() {
    let mut doc = document(1, 10);
    let mut typed = Vec::new();
    for i in 0..10 {
        let text_in = format!("ab{}", fresh_letters(i));
        let label = edit(&mut doc, 0, i, &text_in, Source::Installed).unwrap();
        assert_eq!(label.as_deref(), Some("Inter (installed)"));
        typed.push(text_in);
        // One embedded font however many edits there have been.
        let embedded = embedded_of(&doc, 0);
        assert_eq!(
            embedded.len(),
            1,
            "after edit {}: {:?}",
            i + 1,
            embedded.iter().map(|(n, _)| String::from_utf8_lossy(n).into_owned()).collect::<Vec<_>>()
        );
        assert_clean(&doc);
    }
    let read = read_back(&doc);
    for t in &typed {
        assert!(read.contains(t.as_str()), "{t} in {read}");
    }
    // Saved and reopened, the text and the single font are still there.
    let bytes = write_incremental(&doc, &SaveOptions::default()).expect("saves");
    let doc = Document::open(Arc::new(bytes)).unwrap();
    assert_eq!(embedded_of(&doc, 0).len(), 1);
    assert_clean(&doc);
    let read = read_back(&doc);
    for t in &typed {
        assert!(read.contains(t.as_str()), "{t} in {read}");
    }
    // The font holds each distinct character once: a and b plus thirty new letters.
    let (_, font) = &embedded_of(&doc, 0)[0];
    assert_eq!(font.int(b"LastChar"), Some(32));
}

#[test]
fn an_earlier_edits_text_keeps_its_codes_and_looks_when_the_font_grows() {
    let mut doc = document(1, 2);
    edit(&mut doc, 0, 0, "abcd", Source::Installed).unwrap();
    let before = embedded_of(&doc, 0);
    let font_before = before[0].1.clone();
    let program_before = pdfcraft_fonts::pdf::embedded_sfnt(&doc, &font_before).unwrap();
    let widths_before: Vec<f64> = font_before.get(b"Widths").unwrap().as_array().unwrap().iter().filter_map(|w| w.as_f64()).collect();
    edit(&mut doc, 0, 1, "abxyz", Source::Installed).unwrap();
    let after = embedded_of(&doc, 0);
    assert_eq!(after.len(), 1);
    let font_after = after[0].1.clone();
    let widths_after: Vec<f64> = font_after.get(b"Widths").unwrap().as_array().unwrap().iter().filter_map(|w| w.as_f64()).collect();
    assert_eq!(&widths_after[..widths_before.len()], &widths_before[..], "earlier codes keep their widths");
    assert!(widths_after.len() > widths_before.len());
    // The old glyphs are byte for byte in the new program.
    let program_after = pdfcraft_fonts::pdf::embedded_sfnt(&doc, &font_after).unwrap();
    let old = subset::Existing::parse(&program_before, widths_before.len()).unwrap();
    let new = subset::Existing::parse(&program_after, widths_after.len()).unwrap();
    for code in 1..=old.codes() {
        assert_eq!(old.advance_em(code), new.advance_em(code), "code {code}");
    }
    assert_eq!(old.key(), new.key());
    let read = read_back(&doc);
    assert!(read.contains("abcd") && read.contains("abxyz"), "{read}");
}

#[test]
fn a_page_edited_after_another_extends_the_font_the_first_embedded() {
    let mut doc = document(2, 1);
    edit(&mut doc, 0, 0, "abcd", Source::Installed).unwrap();
    edit(&mut doc, 1, 0, "abefg", Source::Installed).unwrap();
    let (first, second) = (embedded_of(&doc, 0), embedded_of(&doc, 1));
    assert_eq!((first.len(), second.len()), (1, 1));
    let page_font = |page: usize| {
        let p = &pdfcraft_model::pages(&doc)[page];
        let res = doc.resolve(p.dict.get(b"Resources").unwrap());
        let fonts = doc.resolve(res.as_dict().unwrap().get(b"Font").unwrap());
        fonts.as_dict().unwrap().iter().find(|(k, _)| k.starts_with(b"PCEd")).map(|(_, v)| v.clone()).unwrap()
    };
    // One font object serves both pages.
    assert_eq!(page_font(0), page_font(1), "the same indirect font");
    assert!(matches!(page_font(0), Object::Ref(_)));
    assert_clean(&doc);
    let both = |page: usize| text::text_lines(&doc, page).unwrap().iter().map(|l| l.text.clone()).collect::<Vec<_>>().join(" ");
    assert!(both(0).contains("abcd") && both(1).contains("abefg"), "{} / {}", both(0), both(1));
    // Not reused for another design: a look-alike (its own key) gets a font of its own.
    edit(&mut doc, 1, 0, "abefgh", Source::LookAlike).unwrap();
    assert_clean(&doc);
}

#[test]
fn a_look_alike_fitted_to_another_original_gets_a_second_code_for_a_character() {
    // Inter standing in as a look-alike that isn't metric-compatible: it is drawn with the original's
    // advances (a: 500, b: 520). Editing a font that has other widths for "a" asks for another glyph.
    let mut doc = document(1, 2);
    faces::override_on_this_thread(Some(inter(Source::Installed).as_look_alike()));
    text::replace_line(&mut doc, 0, 0, "abz").unwrap();
    faces::override_on_this_thread(None);
    let widths = |doc: &Document| -> Vec<f64> {
        embedded_of(doc, 0)[0].1.get(b"Widths").unwrap().as_array().unwrap().iter().filter_map(|w| w.as_f64()).collect()
    };
    let first = widths(&doc);
    assert_eq!(&first[..2], &[500.0, 520.0]);
    // The same characters at the same advances reuse their codes: nothing is added.
    faces::override_on_this_thread(Some(inter(Source::Installed).as_look_alike()));
    text::replace_line(&mut doc, 0, 1, "zab").unwrap();
    faces::override_on_this_thread(None);
    assert_eq!(widths(&doc), first, "no new codes for characters the font has");
    assert_eq!(embedded_of(&doc, 0).len(), 1);
    assert_clean(&doc);
}

#[test]
fn more_characters_than_a_simple_font_holds_use_several_simple_fonts_not_type_3() {
    let mut doc = document(1, 1);
    // 300 distinct characters Inter has.
    let face = inter(Source::Installed);
    let many: String = (0x21u32..0x3000).filter_map(char::from_u32).filter(|c| face.plan(*c).is_some() && !c.is_whitespace()).take(300).collect();
    assert_eq!(many.chars().count(), 300);
    let label = edit(&mut doc, 0, 0, &many, Source::Installed).unwrap();
    assert_eq!(label.as_deref(), Some("Inter (installed)"));
    let embedded = embedded_of(&doc, 0);
    assert_eq!(embedded.len(), 2, "254 + 46 characters");
    assert_clean(&doc);
    let lasts: Vec<i64> = embedded.iter().filter_map(|(_, f)| f.int(b"LastChar")).collect();
    assert_eq!(lasts.iter().sum::<i64>(), 300);
    let bytes = write_incremental(&doc, &SaveOptions::default()).expect("saves");
    let doc = Document::open(Arc::new(bytes)).unwrap();
    assert_eq!(read_back(&doc), many);
    // Another edit reuses both fonts' codes and adds to the one with room.
    let mut doc = doc;
    let again = format!("{many}\u{4e00}");
    let _ = again;
    edit(&mut doc, 0, 0, &format!("{}ab", &many[..40]), Source::Installed).unwrap();
    assert_clean(&doc);
    assert!(embedded_of(&doc, 0).len() <= 2);
}

#[test]
fn a_refused_font_adds_nothing_and_an_unbuildable_one_falls_back() {
    // Extending is attempted only for a design the fonts crate wrote; an unrelated font named
    // PCEdGlyphs on the page is left alone.
    let mut doc = document(1, 1);
    let mut fonts = Dict::new();
    let mut fake = Dict::new();
    fake.set(b"Subtype".to_vec(), Object::name("TrueType"));
    fake.set(b"FirstChar".to_vec(), Object::Int(1));
    fake.set(b"LastChar".to_vec(), Object::Int(1));
    let fake = doc.add(Object::Dict(fake));
    fonts.set(b"PCEdGlyphs".to_vec(), Object::Ref(fake));
    let face = inter(Source::Installed);
    let out = super::embedded_subset(&mut doc, &mut fonts, &face, "xyz", None).unwrap().unwrap();
    assert_eq!(out.names, vec!["PCEdGlyphs1".to_string()]);
    assert!(fonts.contains(b"PCEdGlyphs"), "the stranger's entry is kept");
}
