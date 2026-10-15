//! Regression tests for the style-match work on Edit text: word grouping, kerning, standard-14
//! metrics, unusual font-setting paths, per-word fallback and styled lines.

use std::sync::Arc;

use pdfcraft_cos::{Document, SaveOptions, write_incremental};

use super::*;

/// A one-page PDF with `content` and the given objects after the page tree (object 5 onwards).
/// `resources` is the page's resource dictionary.
pub(super) fn page_with(content: &str, resources: &str, extra: &[String]) -> Document {
    let mut objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources {resources} >>"),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    objs.extend(extra.iter().cloned());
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

/// A page whose `/F1` is Helvetica (no widths, WinAnsi).
pub(super) fn helvetica_page(content: &str) -> Document {
    page_with(content, "<< /Font << /F1 5 0 R >> >>", &["<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into()])
}

pub(super) fn reopen(doc: &Document) -> Document {
    let bytes = write_incremental(doc, &SaveOptions::default()).unwrap();
    Document::open(Arc::new(bytes)).unwrap()
}

/// The page's content streams decoded and joined.
pub(super) fn content(doc: &Document) -> String {
    let p = page_dict(doc, 0).unwrap();
    content_streams(doc, &p.dict).into_iter().map(|(_, d)| String::from_utf8_lossy(&d).into_owned()).collect::<Vec<_>>().join("\n")
}

/// `FIDELITY_PDF=file FIDELITY_PAGE=n FIDELITY_PARA=k [FIDELITY_TEXT=new] cargo test -p pdfcraft-edit dump_edit -- --ignored --nocapture`
/// prints the page's lines and paragraphs before and after paragraph `k` (1-based) is retyped.
#[test]
#[ignore = "diagnostic for real files"]
fn dump_edit_from_env() {
    let Ok(path) = std::env::var("FIDELITY_PDF") else { return };
    let page: usize = std::env::var("FIDELITY_PAGE").ok().and_then(|p| p.parse().ok()).unwrap_or(1) - 1;
    let para: usize = std::env::var("FIDELITY_PARA").ok().and_then(|p| p.parse().ok()).unwrap_or(1) - 1;
    let mut doc = Document::open(Arc::new(std::fs::read(path).unwrap())).unwrap();
    let dump = |doc: &Document, label: &str| {
        let lines = text_lines(doc, page).unwrap();
        println!("--- {label}: lines");
        for (i, l) in lines.iter().enumerate() {
            println!(
                "{i:>3} {:?} font={} size={:.2} bt={} ops={:?} rect=[{:.1} {:.1} {:.1} {:.1}] color={:?}",
                l.text.chars().take(60).collect::<String>(),
                l.font,
                l.size,
                l.origin.bt_op,
                l.ops.iter().take(6).collect::<Vec<_>>(),
                l.rect[0],
                l.rect[1],
                l.rect[2],
                l.rect[3],
                l.color
            );
        }
        println!("--- {label}: paragraphs");
        for (i, b) in group_blocks(&lines).iter().enumerate() {
            println!("{:>3} rows={:?} {:?}", i + 1, b.rows, b.text.chars().take(80).collect::<String>());
        }
    };
    dump(&doc, "before");
    let blocks = text_blocks(&doc, page).unwrap();
    let b = &blocks[para];
    let text = std::env::var("FIDELITY_TEXT").unwrap_or_else(|_| {
        let mut words: Vec<String> = b.text.split(' ').map(str::to_string).collect();
        let n = words.len();
        if let Some(w) = (1..n).chain(0..1.min(n)).find(|&i| {
            let w = &words[i];
            w.chars().count() >= 3 && w.chars().all(char::is_alphabetic) && w.chars().rev().collect::<String>() != *w
        }) {
            words[w] = words[w].chars().rev().collect();
        }
        words.join(" ")
    });
    println!("new text: {text:?}");
    println!("result: {:?}", replace_block(&mut doc, page, para, &text));
    dump(&doc, "after");
}

#[test]
fn an_operator_that_draws_only_a_space_separates_two_words() {
    let doc = helvetica_page("BT /F1 12 Tf 72 700 Td (Hello) Tj ( ) Tj (World) Tj ET");
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].text, "Hello World");
    assert_eq!(lines[0].words.len(), 3);
    assert_eq!(word_groups(&lines[0]), [0..1, 2..3]);
    // Words drawn in pieces without a space between them still group, and a space at the end of
    // a piece separates as before.
    let doc = helvetica_page("BT /F1 12 Tf 72 700 Td (Hel) Tj (lo ) Tj (Wor) Tj (ld) Tj ET");
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines[0].text, "Hello World");
    assert_eq!(word_groups(&lines[0]), [0..2, 2..4]);
}

#[test]
fn words_typed_without_row_breaks_keep_the_rows_that_did_not_change() {
    assert_eq!(with_rows("Hello world\nthis is fine", "Hello dlrow this is fine"), "Hello dlrow\nthis is fine");
    assert_eq!(with_rows("one two\nthree four\nfive", "one two three ruof five"), "one two\nthree ruof\nfive");
    // Any whitespace matches any whitespace; nothing changed keeps the rows as they were.
    assert_eq!(with_rows("a  b\nc", "a b c"), "a  b\nc");
    assert_eq!(with_rows("", "new"), "new");
    assert_eq!(with_rows("old\ntext", ""), "");
}

#[test]
fn a_word_drawn_in_two_placed_pieces_is_retyped_in_place() {
    // Chrome draws a kerned "Ty" as "T", a move back, then the rest of the line.
    let mut doc = helvetica_page("BT /F1 16 Tf 72 700 Td (T) Tj 8.6 0 Td (ypography is the art) Tj ET");
    let before = text_lines(&doc, 0).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].text, "Typography is the art");
    replace_line(&mut doc, 0, 0, "yhpargopyT is the art").unwrap();
    let doc = reopen(&doc);
    let after = text_lines(&doc, 0).unwrap();
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(after[0].text, "yhpargopyT is the art");
    // Patched (the text object is still there with its two pieces), and what follows the word
    // stays about where it was.
    let c = content(&doc);
    assert!(c.contains("(T)] TJ") && c.contains("( is the art) Tj"), "{c}");
    // The same glyphs take the room the word took: the line keeps its length.
    assert!((after[0].rect[2] - before[0].rect[2]).abs() < 0.01, "{:?} -> {:?} {c}", before[0].rect, after[0].rect);
}

#[test]
fn a_line_whose_spaces_are_actual_text_spans_is_patched_around_them() {
    // Chrome writes a space glyph its font maps to nothing inside an /ActualText span.
    let mut doc = helvetica_page(r"BT /F1 12 Tf 72 700 Td (Hello) Tj /Span << /ActualText ( ) >> BDC (\003) Tj EMC (World) Tj ET");
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines[0].text, "Hello World");
    replace_line(&mut doc, 0, 0, "Hello dlroW").unwrap();
    let c = content(&reopen(&doc));
    assert!(c.contains(r"/Span << /ActualText ( ) >> BDC (\003) Tj EMC (dlroW) Tj"), "{c:?}");
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text, "Hello dlroW");
    // Spans of several glyphs (only the first reads as the span) are kept whole too.
    let mut doc = helvetica_page("BT /F1 12 Tf 72 700 Td (Hello) Tj /Span << /ActualText ( ) >> BDC (\u{1}\u{2}\u{3}) Tj EMC (World) Tj ET");
    replace_line(&mut doc, 0, 0, "Hello dlroW").unwrap();
    assert!(content(&reopen(&doc)).contains("EMC (dlroW) Tj"), "{:?}", content(&doc));
    // A word inside the span can't be changed glyph by glyph: the line is rewritten instead.
    let mut doc = helvetica_page(r"BT /F1 12 Tf 72 700 Td (Hello) Tj /Span << /ActualText (fine) >> BDC (\003) Tj EMC ET");
    replace_line(&mut doc, 0, 0, "Hello enif").unwrap();
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text, "Hello enif");
}

#[test]
fn new_pairs_are_spaced_as_the_page_spaces_them() {
    // The page kerns "To" by 70; the retyped word has that pair.
    let mut doc = helvetica_page("BT /F1 20 Tf 72 700 Td [(T) 70 (o)] TJ ( Tall) Tj ET");
    replace_line(&mut doc, 0, 0, "To Toll").unwrap();
    let c = content(&reopen(&doc));
    assert!(c.contains("[(T) 70 (o)] TJ"), "{c}");
    assert!(c.contains("[( T) 70 (oll)] TJ"), "{c}");
}

#[test]
fn a_font_set_by_a_graphics_state_is_the_line_s_font() {
    // The text object's own Tf says Helvetica 12, but the graphics state then sets Courier 36.
    let doc = page_with(
        "/F1 12 Tf /GS1 gs BT 100 700 Td (I should be courier!) Tj ET",
        "<< /Font << /F1 5 0 R >> /ExtGState << /GS1 << /Type /ExtGState /Font [6 0 R 36] >> >> >>",
        &[
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>".into(),
        ],
    );
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines[0].base_font, "Courier");
    assert!((lines[0].size - 36.0).abs() < 1e-6);
    // Courier is 0.6 em a character: 20 characters at 36 pt.
    assert!((lines[0].rect[2] - lines[0].rect[0] - 20.0 * 0.6 * 36.0).abs() < 0.5, "{:?}", lines[0].rect);
    // Retyping a word patches it in Courier; rewriting the paragraph in a new width shows Courier too.
    let mut patched = doc.clone();
    replace_line(&mut patched, 0, 0, "I dluohs be courier!").unwrap();
    let after = text_lines(&reopen(&patched), 0).unwrap();
    assert_eq!((after[0].text.as_str(), after[0].base_font.as_str()), ("I dluohs be courier!", "Courier"));
    let mut rewritten = doc.clone();
    rewrite_block(&mut rewritten, 0, 0, Some("I should be courier! Yes."), &BlockStyle { width: Some(500.0), ..Default::default() }).unwrap();
    let after = text_lines(&reopen(&rewritten), 0).unwrap();
    assert!(after.iter().all(|l| l.base_font == "Courier"), "{after:?}");
}

#[test]
fn a_new_pair_takes_the_embedded_font_s_kerning_when_the_page_kerns_with_it() {
    use pdfcraft_cos::{Dict, ObjRef, Object, Stream};
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts/Inter-Regular.ttf");
    let face = pdfcraft_fonts::faces::Face::from_file(std::path::Path::new(path), "Inter", pdfcraft_fonts::faces::Source::LookAlike).unwrap();
    let kern = face.kerning().expect("Inter kerns");
    let n = |a: char, b: char| -kern.chars(a, b) * 1000.0;
    assert!(n('A', 'V') > 5.0 && n('T', 'o') > 5.0 && n('V', 'A') > 5.0);
    // The page kerns "AV" and "To" as the font does; "old" is retyped as "VAT".
    let stream = format!("BT /F1 20 Tf 72 700 Td [(A) {} (V)] TJ ( ) Tj [(T) {} (o)] TJ ( old) Tj ET", n('A', 'V'), n('T', 'o'));
    let mut doc = page_with(&stream, "<< /Font << /F1 5 0 R >> >>", &["<< >>".into()]);
    let program = doc.add(Object::Stream(Stream::flate(Dict::new(), &std::fs::read(path).unwrap())));
    let mut descriptor = Dict::new();
    descriptor.set(b"Type".to_vec(), Object::name("FontDescriptor"));
    descriptor.set(b"FontName".to_vec(), Object::name("Inter"));
    descriptor.set(b"Flags".to_vec(), Object::Int(32));
    descriptor.set(b"FontFile2".to_vec(), Object::Ref(program));
    let mut font = Dict::new();
    for (k, v) in [("Type", "Font"), ("Subtype", "TrueType"), ("BaseFont", "Inter"), ("Encoding", "WinAnsiEncoding")] {
        font.set(k.as_bytes().to_vec(), Object::name(v));
    }
    font.set(b"FirstChar".to_vec(), Object::Int(32));
    font.set(b"LastChar".to_vec(), Object::Int(126));
    let widths = (32u8..=126).map(|c| Object::Real((face.advance(char::from(c)).unwrap_or(0.5) * 1000.0).round())).collect();
    font.set(b"Widths".to_vec(), Object::Array(widths));
    font.set(b"FontDescriptor".to_vec(), Object::Dict(descriptor));
    doc.set(ObjRef::new(5, 0), Object::Dict(font));
    replace_line(&mut doc, 0, 0, "AV To VAT").unwrap();
    let doc = reopen(&doc);
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text, "AV To VAT");
    // The new "VA" pair is set with the font's kerning (the page follows it: no extra tracking).
    let ops = pdfcraft_content::parse(content(&doc).as_bytes()).ops;
    let tj = ops.iter().rev().find(|o| o.is("TJ")).and_then(|o| o.operands.first()).and_then(Object::as_array).cloned().unwrap();
    let at = tj.iter().position(|o| o.as_string().is_some_and(|s| s.bytes.ends_with(b"V"))).unwrap();
    let between = tj.get(at + 1).and_then(Object::as_f64).unwrap();
    assert!((between - n('V', 'A')).abs() < 1.0, "{tj:?}");
}
