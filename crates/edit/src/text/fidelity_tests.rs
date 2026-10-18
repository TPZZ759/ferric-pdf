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
    // Why a patch is or isn't made.
    let lines = text_lines(&doc, page).unwrap();
    let p = page_dict(&doc, page).unwrap();
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let fonts = font_resources(&doc, &res);
    let streams = content_streams(&doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let shown = interpret(&doc, &ops, &fonts, &mut HashMap::new(), &mut Carry::new(), None, false);
    let spacing = spacing::Spacing::observe(&ops, &shown);
    let kerning = page_kerning(&doc, &fonts, shown.iter().map(|s| s.font.clone()));
    let cx = patch::Context { spacing: &spacing, kerning: &kerning, push_along: false };
    let change = one_line_change(&lines, b, &text, p.crop(&doc));
    println!("one_line_change: {:?}", change.as_ref().map(|(l, t, limit)| (l, t.chars().take(60).collect::<String>(), limit)));
    if let Some((li, t, limit)) = change {
        let why = match patch::patch_line(&lines[li], &t, &ops, &shown, &cx, &mut |_, _| None) {
            Ok(patch::Patch::Same) => "same".to_string(),
            Ok(patch::Patch::Ops { right, edits }) => {
                let mut keys: Vec<_> = edits
                    .iter()
                    .map(|(k, v)| format!("{k}: {:?}", v.iter().map(|o| String::from_utf8_lossy(&o.op).into_owned()).collect::<Vec<_>>()))
                    .collect();
                keys.sort();
                format!("ops {} right {right:?} limit {limit} edits {keys:?}", edits.len())
            }
            Err(e) => e.to_string(),
        };
        println!("patch_line: {why}");
    }
    let in_place = in_place_changes(&lines, b, &text, p.crop(&doc), &ops);
    println!(
        "in_place_changes: {:?}",
        in_place.as_ref().map(|c| c.iter().map(|(l, t, limit)| (*l, t.chars().take(60).collect::<String>(), *limit)).collect::<Vec<_>>())
    );
    if let Some(changes) = &in_place {
        for (li, t, limit) in changes {
            let why = match patch::patch_line(&lines[*li], t, &ops, &shown, &cx, &mut |_, _| None) {
                Ok(patch::Patch::Same) => "same".to_string(),
                Ok(patch::Patch::Ops { right, edits }) => format!("ops {} right {right:?} limit {limit}", edits.len()),
                Err(e) => e.to_string(),
            };
            println!("patch_line {li}: {why}");
        }
        let mut d = doc.clone();
        let swapped = swapped_runs(&mut d, page, &lines, b, changes, p.crop(&doc)).map(|e| e.is_some());
        let regrouped = group_blocks(&text_lines(&d, page).unwrap()).iter().any(|a| a.text == text);
        println!("swapped_runs: {swapped:?}, keeps the paragraph: {regrouped}");
        let mut d = doc.clone();
        let patched = patched_lines(&mut d, page, &lines, changes).map(|e| e.is_some());
        let regrouped = group_blocks(&text_lines(&d, page).unwrap()).iter().any(|a| a.text == text);
        println!("patched_lines: {patched:?}, keeps the paragraph: {regrouped}");
        if !regrouped {
            let after = text_lines(&d, page).unwrap();
            for (i, a) in group_blocks(&after).iter().enumerate().filter(|(_, a)| a.rect[1] < b.rect[3] + 2.0 && a.rect[3] > b.rect[1] - 2.0) {
                println!("  patched paragraph {}: {:?} rows {:?}", i + 1, a.text, a.rows);
                for row in &a.rows {
                    for li in row {
                        let l = &after[*li];
                        println!("     {li} {:?} rect {:?} font {}", l.text, l.rect, l.font);
                    }
                }
            }
        }
    }
    println!("result: {:?}", replace_block(&mut doc, page, para, &text));
    dump(&doc, "after");
}

/// [`dump_edit_from_env`] through [`crate::forms`] (text drawn by Form XObjects included, numbered
/// as the automation tools number it): `cargo test -p pdfcraft-edit dump_form_edit -- --ignored --nocapture`.
#[test]
#[ignore = "diagnostic for real files"]
fn dump_form_edit_from_env() {
    let Ok(path) = std::env::var("FIDELITY_PDF") else { return };
    let page: usize = std::env::var("FIDELITY_PAGE").ok().and_then(|p| p.parse().ok()).unwrap_or(1) - 1;
    let para: usize = std::env::var("FIDELITY_PARA").ok().and_then(|p| p.parse().ok()).unwrap_or(1) - 1;
    let mut doc = Document::open(Arc::new(std::fs::read(path).unwrap())).unwrap();
    let dump = |doc: &Document, label: &str| {
        let lines = crate::forms::text_lines(doc, page).unwrap();
        println!("--- {label}: lines");
        for (i, l) in lines.iter().enumerate() {
            println!("{i:>3} {:?} font={} {} size={:.2} rect={:?}", l.text.chars().take(60).collect::<String>(), l.font, l.base_font, l.size, l.rect);
        }
        println!("--- {label}: paragraphs");
        for (i, b) in crate::forms::text_blocks(doc, page).unwrap().iter().enumerate() {
            println!("{:>3} lines={:?} {:?}", i + 1, b.lines, b.text.chars().take(80).collect::<String>());
        }
    };
    dump(&doc, "before");
    let text = std::env::var("FIDELITY_TEXT").unwrap_or_default();
    println!("new text: {text:?}");
    println!("result: {:?}", crate::forms::replace_block(&mut doc, page, para, &text));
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

#[test]
fn a_word_holding_a_whole_actual_text_ligature_is_patched_and_the_span_goes_with_it() {
    // Chrome draws "fi" as one ligature glyph marked with /ActualText (fi).
    let mut doc = helvetica_page(r"BT /F1 12 Tf 72 700 Td (Hello ) Tj /Span << /ActualText (fi) >> BDC (\003) Tj EMC (rst) Tj ( one) Tj ET");
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text, "Hello first one");
    replace_line(&mut doc, 0, 0, "Hello tsrif one").unwrap();
    let doc = reopen(&doc);
    let c = content(&doc);
    assert!(!c.contains("ActualText") && !c.contains("EMC") && c.contains("( one) Tj"), "{c:?}");
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text, "Hello tsrif one");
}

#[test]
fn a_styled_paragraph_draws_what_its_subset_lacks_with_the_installed_or_look_alike_face() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts/Inter-Regular.ttf");
    let face = pdfcraft_fonts::faces::Face::from_file(std::path::Path::new(path), "Inter", pdfcraft_fonts::faces::Source::LookAlike).unwrap();
    pdfcraft_fonts::faces::override_on_this_thread(Some(face));
    // Two runs in two fonts on one row (the styled path); the second is a subset with "a" and "b".
    let doc = page_with(
        "BT /F1 12 Tf 72 700 Td (xy ) Tj /F2 12 Tf (ab) Tj ET",
        "<< /Font << /F1 5 0 R /F2 6 0 R >> >>",
        &[
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
            "<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Arial /FirstChar 97 /LastChar 98 /Widths [556 556] /Encoding /WinAnsiEncoding >>"
                .into(),
        ],
    );
    let mut doc = doc;
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks[0].text, "xy ab");
    let edit = rewrite_block(&mut doc, 0, 0, Some("xy abz"), &BlockStyle::default()).unwrap();
    pdfcraft_fonts::faces::override_on_this_thread(None);
    assert!(edit.substituted.as_deref().is_some_and(|s| s.contains("Inter")), "{edit:?}");
    let doc = reopen(&doc);
    let read: String = text_lines(&doc, 0).unwrap().iter().map(|l| l.text.clone()).collect::<Vec<_>>().join("");
    assert_eq!(read.replace(' ', ""), "xyabz");
    // The missing letter is drawn by the face's glyphs, not by a standard-font stand-in.
    let c = content(&doc);
    assert!(c.contains("/PCEdGlyphs") && !c.contains("/PCEdHelvetica") && !c.contains("/PCEdTimes"), "{c}");
}

#[test]
fn a_run_s_box_ends_at_its_last_glyph_not_where_a_closing_move_puts_the_text() {
    // Ghostscript ends a run with an adjustment that moves back, to place what follows.
    let doc = helvetica_page("BT /F1 10 Tf 72 700 Td [(width) 545.41] TJ ET");
    let line = &text_lines(&doc, 0).unwrap()[0];
    let glyphs = pdfcraft_fonts::pdf::standard_text_width("Helvetica", "width", 10.0);
    assert!((line.rect[2] - (72.0 + glyphs)).abs() < 1e-6, "{:?} vs {glyphs}", line.rect);
    assert!((line.rect[0] - 72.0).abs() < 1e-6);
}

/// A page whose `/F1` is Helvetica with a ToUnicode mapping codes A–E to the Hebrew letters
/// alef–he, and `/F2` plain Helvetica.
fn hebrew_page(content: &str) -> Document {
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapType 2 def 1 begincodespacerange <00> <FF> endcodespacerange \
                5 beginbfchar <41> <05D0> <42> <05D1> <43> <05D2> <44> <05D3> <45> <05D4> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end";
    page_with(
        content,
        "<< /Font << /F1 5 0 R /F2 7 0 R >> >>",
        &[
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode 6 0 R >>".into(),
            format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        ],
    )
}

#[test]
fn a_latin_word_of_a_line_with_hebrew_is_patched_and_the_hebrew_stays_as_drawn() {
    // Hebrew is drawn in display order: "אבג" as C B A.
    let mut doc = hebrew_page("BT /F2 12 Tf 72 700 Td (Mixed: English then ) Tj /F1 12 Tf (CBA) Tj ET");
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines[0].text, "Mixed: English then \u{5d0}\u{5d1}\u{5d2}");
    replace_line(&mut doc, 0, 0, "Mixed: hsilgnE then \u{5d0}\u{5d1}\u{5d2}").unwrap();
    let doc = reopen(&doc);
    let c = content(&doc);
    assert!(c.contains("(Mixed: hsilgnE then ) Tj") && c.contains("/F1 12 Tf (CBA) Tj"), "{c}");
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text, "Mixed: hsilgnE then \u{5d0}\u{5d1}\u{5d2}");
}

#[test]
fn a_hebrew_word_rearranged_keeps_a_right_to_left_line_s_right_edge_and_is_patched() {
    // A right-to-left line: "אבג דה" drawn as "ED CBA".
    let mut doc = hebrew_page("BT /F1 12 Tf 72 700 Td (ED CBA) Tj ET");
    let before = text_lines(&doc, 0).unwrap();
    assert!(before[0].rtl);
    assert_eq!(before[0].text, "\u{5d0}\u{5d1}\u{5d2} \u{5d3}\u{5d4}");
    // Same letters, another order: the same room, so the patch keeps the right edge.
    replace_line(&mut doc, 0, 0, "\u{5d2}\u{5d1}\u{5d0} \u{5d3}\u{5d4}").unwrap();
    let doc = reopen(&doc);
    let after = text_lines(&doc, 0).unwrap();
    assert_eq!(after[0].text, "\u{5d2}\u{5d1}\u{5d0} \u{5d3}\u{5d4}");
    assert!(content(&doc).contains("(ED ABC) Tj"), "{}", content(&doc));
    assert!((after[0].rect[2] - before[0].rect[2]).abs() < 0.01);
}

/// `/F2`: a subset of Arial with "a" and "b"; `/F3`: another subset of Arial with "z".
fn two_subsets_page(content: &str) -> Document {
    page_with(
        content,
        "<< /Font << /F2 5 0 R /F3 6 0 R >> >>",
        &[
            "<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Arial /FirstChar 97 /LastChar 98 /Widths [556 556] /Encoding /WinAnsiEncoding >>"
                .into(),
            "<< /Type /Font /Subtype /TrueType /BaseFont /GHIJKL+Arial /FirstChar 122 /LastChar 122 /Widths [500] /Encoding /WinAnsiEncoding >>"
                .into(),
        ],
    )
}

#[test]
fn a_word_its_subset_lacks_goes_to_another_subset_of_the_face_and_the_line_stays_patched() {
    let mut doc = two_subsets_page("BT /F2 12 Tf 72 700 Td (ab ab) Tj ET");
    let edit = replace_line(&mut doc, 0, 0, "ab z").unwrap();
    assert_eq!(edit.substituted, None);
    let doc = reopen(&doc);
    let c = content(&doc);
    assert!(c.contains("[(ab ) /F3 12 Tf (z) /F2 12 Tf]") || c.contains("(ab ) Tj\n/F3 12 Tf\n(z) Tj\n/F2 12 Tf") || c.contains("/F3 12 Tf"), "{c}");
    assert!(!c.contains("q\n"), "patched, not rewritten: {c}");
    // The runs in two fonts read as one row of one paragraph.
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "ab z");
}

#[test]
fn only_the_word_its_font_lacks_goes_to_the_fallback_face() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts/Inter-Regular.ttf");
    let face = pdfcraft_fonts::faces::Face::from_file(std::path::Path::new(path), "Inter", pdfcraft_fonts::faces::Source::LookAlike).unwrap();
    pdfcraft_fonts::faces::override_on_this_thread(Some(face));
    // Only /F2 (a, b) on the page: "bay" needs a "y" no font here has.
    let mut doc = page_with(
        "BT /F2 12 Tf 72 700 Td (ab ab) Tj ET",
        "<< /Font << /F2 5 0 R >> >>",
        &["<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Arial /FirstChar 97 /LastChar 98 /Widths [556 556] /Encoding /WinAnsiEncoding >>"
            .into()],
    );
    let edit = replace_line(&mut doc, 0, 0, "ab bay").unwrap();
    pdfcraft_fonts::faces::override_on_this_thread(None);
    assert!(edit.substituted.as_deref().is_some_and(|s| s.contains("Inter")), "{edit:?}");
    let doc = reopen(&doc);
    let c = content(&doc);
    // The unchanged word keeps its glyphs in its own font; the new word is set in the fallback and
    // the run's font comes back after it.
    assert!(c.starts_with("BT /F2 12 Tf 72 700 Td") && c.contains("/PCEdGlyphs 12 Tf") && c.contains("/F2 12 Tf"), "{c}");
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "ab bay");
}

#[test]
fn every_copy_of_a_line_drawn_over_itself_is_patched_alike() {
    // Fake bold: the line drawn twice, the second copy a third of a point to the right, and a
    // shadow copy in another colour. A retyped word changes every copy, each where it was.
    let mut doc = helvetica_page(
        "BT /F1 12 Tf 72 700 Td (Hello world) Tj ET BT /F1 12 Tf 72.3 700 Td (Hello world) Tj ET 0 0 1 rg BT /F1 12 Tf 72.6 699.7 Td (Hello world) Tj ET",
    );
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "Hello world");
    replace_block(&mut doc, 0, 0, "Hello dlrow").unwrap();
    let doc = reopen(&doc);
    let lines = text_lines(&doc, 0).unwrap();
    let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, ["Hello dlrow"; 3]);
    let starts: Vec<f64> = lines.iter().map(|l| l.rect[0]).collect();
    assert!((starts[1] - starts[0] - 0.3).abs() < 1e-3 && (starts[2] - starts[0] - 0.6).abs() < 1e-3, "{starts:?}");
    assert_eq!(lines[2].color, [0.0, 0.0, 1.0]);
    // Patched, not rewritten: every copy keeps its own text object.
    let c = content(&doc);
    assert_eq!(c.matches("BT").count(), 3, "{c}");
}

#[test]
fn a_kerned_new_pair_takes_the_font_s_kerning_over_what_the_page_sets_after_its_first_glyph() {
    use pdfcraft_cos::{Dict, ObjRef, Object, Stream};
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts/Inter-Regular.ttf");
    let face = pdfcraft_fonts::faces::Face::from_file(std::path::Path::new(path), "Inter", pdfcraft_fonts::faces::Source::LookAlike).unwrap();
    let kern = face.kerning().expect("Inter kerns");
    let n = |a: char, b: char| -kern.chars(a, b) * 1000.0;
    assert!(n('A', 'V') > 5.0 && n('V', 'A') > 5.0 && n('T', 'A') > 5.0);
    // Two pairs after "T" the font doesn't kern, set alike on the page.
    let plain: Vec<char> = "hilmnbk".chars().filter(|c| n('T', *c).abs() < 0.5).take(2).collect();
    assert_eq!(plain.len(), 2, "Inter kerns every candidate after T");
    // The page kerns "AV" and "VA" as the font does (Chrome places every glyph at its kerned
    // advance). "old" is retyped as "TA": what the page sets after "T" (nothing) says nothing about
    // the kerned pair "TA".
    let stream =
        format!("BT /F1 20 Tf 72 700 Td [(A) {} (V)] TJ ( ) Tj [(V) {} (A)] TJ ( T{} T{} old) Tj ET", n('A', 'V'), n('V', 'A'), plain[0], plain[1]);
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
    let new = format!("AV VA T{} T{} TA", plain[0], plain[1]);
    replace_line(&mut doc, 0, 0, &new).unwrap();
    let doc = reopen(&doc);
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text, new);
    let ops = pdfcraft_content::parse(content(&doc).as_bytes()).ops;
    let tj = ops.iter().rev().find(|o| o.is("TJ")).and_then(|o| o.operands.first()).and_then(Object::as_array).cloned().unwrap();
    let at = tj.iter().position(|o| o.as_string().is_some_and(|s| s.bytes.ends_with(b"T"))).unwrap();
    let between = tj.get(at + 1).and_then(Object::as_f64).unwrap();
    assert!((between - n('T', 'A')).abs() < 1.0, "{tj:?}");
}

#[test]
fn a_retyped_word_keeps_the_glyphs_its_line_shows_when_the_font_has_two_for_a_letter() {
    // Code 0x61 draws a capital E (synthetic small capitals) yet reads "e", as code 0x65 does: the
    // font's lowest code for "e" is the small capital, the line shows the ordinary letter.
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /T def 1 begincodespacerange <00> <FF> endcodespacerange \
                2 beginbfrange <20> <60> <0020> <62> <7E> <0062> endbfrange 1 beginbfchar <61> <0065> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end";
    let mut doc = page_with(
        "BT /F1 12 Tf 72 700 Td (Hello there) Tj ET BT /F1 9 Tf 72 600 Td (a) Tj ET",
        "<< /Font << /F1 5 0 R >> >>",
        &[
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding /Differences [97 /E] >> /ToUnicode 6 0 R >>".into(),
            format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
        ],
    );
    assert_eq!(text_lines(&doc, 0).unwrap()[1].text, "e");
    replace_line(&mut doc, 0, 0, "Hello ereht").unwrap();
    let doc = reopen(&doc);
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text, "Hello ereht");
    let c = content(&doc);
    assert!(c.contains("ereht"), "the line's own \"e\" (code 0x65) is used: {c}");
}

#[test]
fn two_words_swapped_between_placed_runs_are_set_in_place() {
    // Each word its own run (words of one width), placed on a grid narrower than the runs'
    // advances (a CJK grid shown through a Latin encoding): swapping two words sets each in the
    // other's run, not one run grown by a moved word.
    let mut doc = helvetica_page("BT /F1 12 Tf 72 700 Td (ab ) Tj 10 0 Td (de ) Tj 10 0 Td (ef ) Tj ET");
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text.trim_end(), "ab de ef");
    replace_line(&mut doc, 0, 0, "de ab ef ").unwrap();
    let doc = reopen(&doc);
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text.trim_end(), "de ab ef");
    let c = content(&doc).split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(c.contains("(de ) Tj 10 0 Td (ab ) Tj 10 0 Td (ef ) Tj"), "{c}");
}

#[test]
fn two_words_of_different_runs_swapped_are_patched_each_in_its_run() {
    // "x" in a symbol run, "on" in the text run: swapping them keeps both runs and their fonts.
    let mut doc = page_with(
        "BT /F1 12 Tf 72 700 Td (defined on ) Tj /F2 12 Tf (R) Tj /F1 12 Tf ( here) Tj ET",
        "<< /Font << /F1 5 0 R /F2 6 0 R >> >>",
        &[
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>".into(),
        ],
    );
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "defined on R here");
    replace_block(&mut doc, 0, 0, "defined R on here").unwrap();
    let doc = reopen(&doc);
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "defined R on here");
    let c = content(&doc).split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(c.contains("(defined R ) Tj /F2 12 Tf (on) Tj /F1 12 Tf ( here) Tj"), "{c}");
}

#[test]
fn invisible_words_not_over_an_image_are_patched_and_stay_invisible() {
    // A recognised layer (each word in a confidence span) over no picture: it is ordinary text
    // drawn invisibly, patched in place in its own font and rendering mode, not repainted.
    let mut doc =
        helvetica_page("BT 3 Tr /F1 12 Tf 72 700 Td /Span << /PCConf 90 >> BDC (Hello) Tj EMC ( ) Tj /Span << /PCConf 80 >> BDC (world) Tj EMC ET");
    let lines = text_lines(&doc, 0).unwrap();
    assert!(lines[0].invisible && !lines[0].scanned, "{lines:?}");
    replace_block(&mut doc, 0, 0, "Hello dlrow").unwrap();
    let doc = reopen(&doc);
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!((lines[0].text.as_str(), lines[0].invisible, lines[0].font.as_str()), ("Hello dlrow", true, "F1"));
    let c = content(&doc);
    assert!(c.contains("3 Tr") && c.contains("PCConf 80"), "{c}");
}

#[test]
fn a_standard_stand_in_in_a_styled_paragraph_matches_the_source_s_capitals() {
    pdfcraft_fonts::faces::override_on_this_thread(None);
    // A styled paragraph (Helvetica, then a subset with "a" and "b" only and small capitals): a
    // "z" the subset lacks, with no face to draw it with here, is set in Helvetica at the size
    // that matches the subset's capitals (500 / 718 of 12 pt, at most a quarter smaller: 9 pt).
    let mut doc = page_with(
        "BT /F1 12 Tf 72 700 Td (Hi ) Tj /F2 12 Tf (ab) Tj ET",
        "<< /Font << /F1 5 0 R /F2 6 0 R >> >>",
        &[
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
            "<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Arial /FirstChar 97 /LastChar 98 /Widths [556 556] /Encoding /WinAnsiEncoding /FontDescriptor 7 0 R >>".into(),
            "<< /Type /FontDescriptor /FontName /ABCDEF+Arial /Flags 32 /CapHeight 500 /Ascent 900 /Descent -200 /ItalicAngle 0 /StemV 80 /FontBBox [0 -200 1000 900] >>".into(),
        ],
    );
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "Hi ab");
    replace_block(&mut doc, 0, 0, "Hi abz").unwrap();
    let doc = reopen(&doc);
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "Hi abz");
    let c = content(&doc);
    assert!(c.contains("/PCEdHelvetica 9 Tf"), "{c}");
}

#[test]
fn the_same_text_set_again_further_along_is_not_a_copy() {
    // The same words drawn again 28 pt further along (overlapping boxes, as columns of vertical
    // text read as horizontal runs do): only the edited one changes.
    let mut doc = helvetica_page("BT /F1 12 Tf 72 700 Td (Hello world) Tj ET BT /F1 12 Tf 100 700 Td (Hello world) Tj ET");
    replace_block(&mut doc, 0, 0, "Hello dlrow").unwrap();
    let doc = reopen(&doc);
    let texts: Vec<String> = text_lines(&doc, 0).unwrap().into_iter().map(|l| l.text).collect();
    assert_eq!(texts, ["Hello dlrow", "Hello world"]);
}

#[test]
fn a_one_row_styled_paragraph_rewritten_longer_grows_instead_of_wrapping() {
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let mut doc = page_with(
        "BT /F1 12 Tf 72 700 Td (Hi ) Tj /F2 12 Tf (ab) Tj ET",
        "<< /Font << /F1 5 0 R /F2 6 0 R >> >>",
        &[
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
            "<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Arial /FirstChar 97 /LastChar 98 /Widths [556 556] /Encoding /WinAnsiEncoding >>"
                .into(),
        ],
    );
    // "z" isn't in the subset: the styled paragraph is rewritten, three times as long, on one row.
    replace_block(&mut doc, 0, 0, "Hi abz abz abz").unwrap();
    let doc = reopen(&doc);
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "Hi abz abz abz");
    let baselines: Vec<f64> = text_lines(&doc, 0).unwrap().iter().map(|l| l.baseline()[1]).collect();
    assert!(baselines.iter().all(|y| (y - 700.0).abs() < 0.01), "{baselines:?}");
}

#[test]
fn glyphs_that_read_as_nothing_stay_when_a_word_of_their_line_is_retyped() {
    // The line ends in glyphs whose codes have no meaning (a CID font whose ToUnicode leaves out
    // x, y and z): they read as nothing, so no typed text can match them, and they must not go.
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /T def 1 begincodespacerange <0000> <FFFF> endcodespacerange                 1 beginbfrange <0020> <0077> <0020> endbfrange endcmap CMapName currentdict /CMap defineresource pop end end";
    let hex = |s: &str| s.chars().map(|c| format!("{:04X}", c as u32)).collect::<String>();
    let mut doc = page_with(
        &format!("BT /F1 12 Tf 72 700 Td <{}> Tj <{}> Tj ET", hex("Hello sur "), hex("xyz")),
        "<< /Font << /F1 5 0 R >> >>",
        &[
            "<< /Type /Font /Subtype /Type0 /BaseFont /Foo /Encoding /Identity-H /DescendantFonts [7 0 R] /ToUnicode 6 0 R >>".into(),
            format!("<< /Length {} >>
stream
{cmap}
endstream", cmap.len()),
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Foo /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 500 >>".into(),
        ],
    );
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].text.trim_end(), "Hello sur");
    replace_line(&mut doc, 0, 0, "Hello rus ").unwrap();
    let doc = reopen(&doc);
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text.trim_end(), "Hello rus");
    let ops = pdfcraft_content::parse(content(&doc).as_bytes()).ops;
    let shown: Vec<Vec<u8>> = ops.iter().filter(|o| o.is("Tj")).filter_map(|o| o.operands.first()?.as_string().map(|s| s.bytes.clone())).collect();
    assert!(shown.contains(&vec![0, b'x', 0, b'y', 0, b'z']), "{shown:?}");
}

#[test]
fn a_tagged_actual_text_span_replaced_whole_keeps_its_mcid_around_the_new_text() {
    // The span (MCID 1, which the structure tree refers to) reads "Hello world" through its
    // /ActualText; retyped whole, the span stays around the new text and its /ActualText reads the
    // new words (an untagged /ActualText-only span still goes, see the ligature test above).
    let mut doc = helvetica_page(
        "/P <</MCID 0>> BDC BT /F1 12 Tf 72 700 Td (Intro) Tj ET EMC \
         /Span <</MCID 1 /ActualText (Hello world)>> BDC BT /F1 12 Tf 72 650 Td (Hel) Tj (lo wor) Tj (ld) Tj ET EMC",
    );
    let lines = text_lines(&doc, 0).unwrap();
    let span = lines.iter().position(|l| l.text == "Hello world").unwrap();
    replace_line(&mut doc, 0, span, "Hi there").unwrap();
    let doc = reopen(&doc);
    let texts: Vec<String> = text_lines(&doc, 0).unwrap().into_iter().map(|l| l.text).collect();
    assert_eq!(texts, ["Intro", "Hi there"]);
    let ops = pdfcraft_content::parse(content(&doc).as_bytes()).ops;
    let bdc =
        ops.iter().position(|o| o.is("BDC") && o.operands.get(1).and_then(Object::as_dict).and_then(|d| d.get(b"MCID")) == Some(&Object::Int(1)));
    let bdc = bdc.unwrap_or_else(|| panic!("MCID 1 went: {}", content(&doc)));
    // It held exactly the replaced words: its /ActualText reads the new ones.
    let props = ops[bdc].operands[1].as_dict().unwrap();
    assert_eq!(props.get(b"ActualText").and_then(|t| t.as_string()).map(|t| t.to_text()).as_deref(), Some("Hi there"), "{props:?}");
    // The new words are shown inside the span, before its EMC.
    let emc = ops.iter().skip(bdc).position(|o| o.is("EMC")).unwrap() + bdc;
    let inside: Vec<u8> = ops[bdc..emc]
        .iter()
        .filter(|o| o.is("Tj") || o.is("TJ"))
        .flat_map(|o| o.operands.iter().flat_map(|x| x.as_array().cloned().unwrap_or_else(|| vec![x.clone()])))
        .filter_map(|x| x.as_string().map(|s| s.bytes.clone()))
        .flatten()
        .collect();
    assert_eq!(String::from_utf8_lossy(&inside).replace(' ', ""), "Hithere", "{}", content(&doc));
}

#[test]
fn a_patch_that_would_split_its_paragraph_lays_it_out_again() {
    // Letters centred in table cells (each its own text object), close enough to read as one
    // line. Swapping the narrow "l" and the wide "m" in place would leave a gap too wide after
    // the "l" for the line to hold together; the paragraph is laid out again instead, and reads as
    // one paragraph with the new text.
    let mut doc = helvetica_page(
        "BT /F1 16 Tf 439.37 524 Td (l) Tj ET BT /F1 16 Tf 466.4 524 Td (m) Tj ET BT /F1 16 Tf 500.5 524 Td (n) Tj ET BT /F1 16 Tf 532.4 524 Td (o) Tj ET",
    );
    assert_eq!(text_blocks(&doc, 0).unwrap().iter().map(|b| b.text.clone()).collect::<Vec<_>>(), ["l m n o"]);
    replace_block(&mut doc, 0, 0, "m l n o").unwrap();
    let doc = reopen(&doc);
    assert_eq!(text_blocks(&doc, 0).unwrap().iter().map(|b| b.text.clone()).collect::<Vec<_>>(), ["m l n o"]);
    assert!(text_lines(&doc, 0).unwrap().iter().all(|l| l.font == "F1"));
}

#[test]
fn a_euro_typed_into_a_mac_roman_standard_font_is_not_drawn_as_its_currency_sign() {
    // MacRomanEncoding (ISO 32000-2 Annex D) has `currency` (¤) at 0xDB, where Mac OS Roman put
    // the euro later: the euro has no code in it, so it goes to a font that has one, and the line
    // reads back (and draws) "€", not "¤".
    let mut doc = page_with(
        r"BT /F1 20 Tf 10 20 Td (Bug\312878026) Tj ET",
        "<< /Font << /F1 5 0 R >> >>",
        &["<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman /Encoding /MacRomanEncoding >>".into()],
    );
    replace_line(&mut doc, 0, 0, "Bug \u{20AC} 878026").unwrap();
    let doc = reopen(&doc);
    let lines = text_lines(&doc, 0).unwrap();
    let text: String = lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join(" ");
    assert!(text.contains('\u{20AC}') && !text.contains('\u{A4}'), "{text:?}: {}", content(&doc));
    // Nothing is shown in /F1 with the code of its currency sign.
    let mut font = Vec::new();
    for op in pdfcraft_content::parse(content(&doc).as_bytes()).ops {
        if op.is("Tf") {
            font = op.operands.first().and_then(Object::as_name).map(<[u8]>::to_vec).unwrap_or_default();
        } else if op.is("Tj") && font == b"F1" {
            let shown = op.operands.first().and_then(Object::as_string).map(|s| s.bytes.clone()).unwrap_or_default();
            assert!(!shown.contains(&0xDB), "{}", content(&doc));
        }
    }
}

#[test]
fn a_word_hyphenated_across_justified_rows_is_retyped_in_place_and_its_rows_keep_their_edges() {
    // TeX sets justified rows with word spaces as TJ adjustments. "ac-" + "tual" reversed gives
    // the first row "la-" and the second "utca", wider than "tual": the second row takes that in
    // its own word spaces and still ends where it did; no row is laid out again.
    let mut doc = helvetica_page(
        "BT /F1 10 Tf 72 700 Td [(generates) -374 (machine) -375 (code) -374 (on) -374 (the) -375 (ac-)] TJ 0 -12 Td \
         [(tual) -331 (dynamic) -331 (types) -331 (occurring) -331 (on) -331 (each)] TJ 0 -12 Td [(path.)] TJ ET",
    );
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    let before = text_lines(&doc, 0).unwrap();
    let new = blocks[0].text.replace("actual", "lautca");
    replace_block(&mut doc, 0, 0, &new).unwrap();
    let doc = reopen(&doc);
    let after = text_lines(&doc, 0).unwrap();
    let texts: Vec<&str> = after.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, ["generates machine code on the la-", "utca dynamic types occurring on each", "path."], "{}", content(&doc));
    assert!(after[1].rect[2] <= before[1].rect[2] + 0.05, "{:?} -> {:?}", before[1].rect, after[1].rect);
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, new);
    assert!(content(&doc).contains("[(path.)] TJ"), "{}", content(&doc));
}

#[test]
fn two_words_of_one_line_swapped_between_placed_operators_keep_the_line_s_length() {
    // "text52" and "st" are placed one after another (Td) on one line; swapped, the second
    // operator moves along with the first's new width, so the line ends where it did instead of
    // running "text52" from where "st" was into the gap before the next column.
    let mut doc = helvetica_page("BT /F1 10 Tf 100 700 Td (text52) Tj 29.52 0 Td (st) Tj 77.544 0 Td (text53) Tj ET");
    let blocks = text_blocks(&doc, 0).unwrap();
    let at = blocks.iter().position(|b| b.text == "text52 st").unwrap();
    let before = text_lines(&doc, 0).unwrap();
    let old_end = before.iter().find(|l| l.text.starts_with("text52")).unwrap().rect[2];
    replace_block(&mut doc, 0, at, "st text52").unwrap();
    let doc = reopen(&doc);
    let after = text_lines(&doc, 0).unwrap();
    let line = after.iter().find(|l| l.text.starts_with("st")).unwrap_or_else(|| panic!("{after:?}"));
    assert_eq!(line.text.split_whitespace().collect::<Vec<_>>(), ["st", "text52"]);
    assert!(line.rect[2] <= old_end + 0.05, "{} -> {}: {}", old_end, line.rect[2], content(&doc));
    assert!(content(&doc).contains("77.544 0 Td (text53) Tj"), "{}", content(&doc));
}

#[test]
fn a_list_item_whose_bullet_was_moved_to_its_end_stays_an_item_of_its_own() {
    // Each item's bullet and text are separate runs. With the bullet of the second item retyped
    // to its end, the row no longer starts with it but still ends with it alone: it stays its own
    // paragraph instead of joining the item above.
    let mut doc = helvetica_page(concat!(
        r"BT /F1 10 Tf 100 700 Td (\225) Tj ET BT /F1 10 Tf 110 700 Td (111) Tj ET ",
        r"BT /F1 10 Tf 100 686 Td (\225) Tj ET BT /F1 10 Tf 110 686 Td (222) Tj ET ",
        r"BT /F1 10 Tf 100 672 Td (\225) Tj ET BT /F1 10 Tf 110 672 Td (333) Tj ET",
    ));
    let texts = |doc: &Document| text_blocks(doc, 0).unwrap().iter().map(|b| b.text.clone()).collect::<Vec<_>>();
    assert_eq!(texts(&doc), ["\u{2022} 111", "\u{2022} 222", "\u{2022} 333"]);
    replace_block(&mut doc, 0, 1, "222 \u{2022}").unwrap();
    let doc = reopen(&doc);
    assert_eq!(texts(&doc), ["\u{2022} 111", "222 \u{2022}", "\u{2022} 333"], "{}", content(&doc));
}

#[test]
fn a_word_drawn_a_glyph_per_placed_operator_is_retyped_without_moving_what_follows() {
    // Chrome kerns "text" by placing each glyph with a move; " in Cambria" is drawn on from where
    // the last glyph ends. Retyped "txet", the text after the word stays exactly where it was.
    let mut doc = helvetica_page("BT /F1 10 Tf 100 700 Td (t) Tj 2.4 0 Td (e) Tj 5.3 0 Td (x) Tj 5 0 Td (t) Tj ( in Cambria) Tj ET");
    let before = text_lines(&doc, 0).unwrap();
    assert_eq!(before.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["text in Cambria"]);
    replace_block(&mut doc, 0, 0, "txet in Cambria").unwrap();
    let doc = reopen(&doc);
    let after = text_lines(&doc, 0).unwrap();
    assert_eq!(after.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["txet in Cambria"], "{}", content(&doc));
    assert!((after[0].rect[2] - before[0].rect[2]).abs() < 0.01, "{:?} -> {:?}: {}", before[0].rect, after[0].rect, content(&doc));
    assert!(content(&doc).contains("( in Cambria) Tj"), "{}", content(&doc));
}

#[test]
fn a_reversed_arabic_word_takes_the_forms_the_page_draws_in_its_own_font() {
    // The font's ToUnicode names every form of a letter as the bare letter. The page draws
    // "سم" (initial seen, final meem) and "مسس" (initial meem, medial seen, final seen): retyped
    // "مس", the word needs an initial meem and a final seen, both drawn on the page, so it is set
    // with those glyphs in its own font instead of falling back to another face.
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /T def 1 begincodespacerange <0000> <FFFF> endcodespacerange \
                5 beginbfchar <0001> <0633> <0002> <0645> <0003> <0645> <0004> <0633> <0005> <0633> endbfchar endcmap end end";
    let mut doc = page_with(
        "BT /F1 20 Tf 300 700 Td <00020001> Tj ET BT /F1 20 Tf 300 650 Td <000500040003> Tj ET",
        "<< /Font << /F1 5 0 R >> >>",
        &[
            "<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+TestArabic /Encoding /Identity-H /DescendantFonts [6 0 R] /ToUnicode 7 0 R >>".into(),
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ABCDEF+TestArabic /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
             /DW 500 /W [1 [400 450 420 380 520]] /FontDescriptor 8 0 R /CIDToGIDMap /Identity >>"
                .into(),
            format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
            "<< /Type /FontDescriptor /FontName /ABCDEF+TestArabic /Flags 4 /FontBBox [0 -300 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -300 /CapHeight 700 /StemV 80 >>".into(),
        ],
    );
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.iter().map(|b| b.text.clone()).collect::<Vec<_>>(), ["\u{0633}\u{0645}", "\u{0645}\u{0633}\u{0633}"]);
    replace_block(&mut doc, 0, 0, "\u{0645}\u{0633}").unwrap();
    let doc = reopen(&doc);
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines[0].text, "\u{0645}\u{0633}", "{}", content(&doc));
    assert_eq!(lines[0].font, "F1", "{}", content(&doc));
    // Drawn left to right: the final seen (code 5), then the initial meem (code 3).
    let shown: Vec<Vec<u8>> = pdfcraft_content::parse(content(&doc).as_bytes())
        .ops
        .iter()
        .filter(|o| o.is("Tj") || o.is("TJ"))
        .flat_map(|o| o.operands.iter().flat_map(|x| x.as_array().cloned().unwrap_or_else(|| vec![x.clone()])))
        .filter_map(|x| x.as_string().map(|s| s.bytes.clone()))
        .collect();
    assert!(shown.contains(&vec![0, 5, 0, 3]), "{shown:?}: {}", content(&doc));
}

/// A page with Helvetica (`/F1`) and a Type 3 picture font (`/F2`) whose one glyph reads as a
/// colour emoji with a skin tone (two code points), as browsers draw colour emoji.
fn emoji_page(content: &str) -> Document {
    let to_unicode = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap 1 begincodespacerange <00> <FF> endcodespacerange 1 beginbfchar <01> <D83DDC4DD83CDFFB> endbfchar endcmap end end";
    let proc = "1000 0 0 0 1000 1000 d1 0 0 1000 1000 re f";
    page_with(
        content,
        "<< /Font << /F1 5 0 R /F2 6 0 R >> >>",
        &[
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
            "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /a 8 0 R >> \
             /Encoding << /Type /Encoding /Differences [1 /a] >> /FirstChar 1 /LastChar 1 /Widths [1000] /Resources << >> /ToUnicode 7 0 R >>"
                .into(),
            format!("<< /Length {} >>\nstream\n{to_unicode}\nendstream", to_unicode.len()),
            format!("<< /Length {} >>\nstream\n{proc}\nendstream", proc.len()),
        ],
    )
}

#[test]
fn a_word_typed_before_emoji_moves_them_along_and_leaves_them_as_drawn() {
    // "skin" retyped "Ångström" grows its run past the emoji drawn after it in a Type 3 picture
    // font. The emoji keep their own operator and font (moved along the row); the paragraph is
    // not laid out again, which would set them in an outline font.
    let mut doc = emoji_page("BT /F1 12 Tf 50 700 Td (and skin tones ) Tj ET BT /F2 12 Tf 131.1 700 Td <01> Tj ET");
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    let new = blocks[0].text.replace("skin", "\u{C5}ngstr\u{F6}m");
    replace_block(&mut doc, 0, 0, &new).unwrap();
    let doc = reopen(&doc);
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, new, "{}", content(&doc));
    let c = content(&doc);
    assert!(c.contains("/F2 12 Tf") && c.contains("<01> Tj"), "{c}");
}

#[test]
fn colour_emoji_typed_where_no_font_of_the_page_draws_them_are_refused() {
    let mut doc = helvetica_page("BT /F1 12 Tf 50 700 Td (hello world) Tj ET");
    let r = replace_line(&mut doc, 0, 0, "hello \u{1F44D}\u{1F3FB}");
    assert!(matches!(&r, Err(EditError::Invalid(m)) if m.contains("emoji")), "{r:?}");
    let r = replace_block(&mut doc, 0, 0, "hello \u{1F468}\u{200D}\u{1F469}");
    assert!(matches!(&r, Err(EditError::Invalid(m)) if m.contains("emoji")), "{r:?}");
    assert_eq!(text_lines(&doc, 0).unwrap()[0].text, "hello world");
}

#[test]
fn a_text_object_an_edit_leaves_showing_nothing_goes_but_its_text_state_stays() {
    let data = b"BT /F1 12 Tf 0 0 1 rg 50 700 Td (gone) Tj ET BT (kept) Tj ET BT ET".to_vec();
    let pieces = Pieces::join(&[data.as_slice()]);
    let ops = pieces.parse().ops;
    let gone = ops.iter().position(|o| o.is("Tj")).unwrap();
    let out = splice(&pieces, &ops, |i| (Vec::new(), i != gone));
    let text = String::from_utf8(out.concat()).unwrap();
    let ops = pdfcraft_content::parse(text.as_bytes()).ops;
    let names: Vec<String> = ops.iter().map(|o| String::from_utf8_lossy(&o.op).into_owned()).collect();
    // The emptied object's font and colour stay (outside a text object); its move goes. The object
    // that still shows text and the one that was empty before stay as they were.
    assert_eq!(names, ["Tf", "rg", "BT", "Tj", "ET", "BT", "ET"], "{text}");
}

#[test]
fn new_words_are_spaced_with_actual_text_spans_where_the_page_spaces_its_words_so() {
    // The subset's space (code 3) means nothing in its ToUnicode; the page draws each space inside
    // an `/ActualText ( )` span. Words the editor sets in this font are spaced the same way, so they
    // read apart (not as one long word).
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap 1 begincodespacerange <00> <FF> endcodespacerange \
                4 beginbfchar <61> <0061> <62> <0062> <63> <0063> <64> <0064> endbfchar endcmap end end";
    let content = "BT /F1 12 Tf 72 700 Td (ab) Tj /Span << /ActualText ( ) >> BDC <03> Tj EMC (cd) Tj ET";
    let doc = page_with(
        content,
        "<< /Font << /F1 5 0 R >> >>",
        &[
            "<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Test /FirstChar 3 /LastChar 100 /Widths [250 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 500 520 480 510] /ToUnicode 6 0 R >>".into(),
            format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
        ],
    );
    let p = page_dict(&doc, 0).unwrap();
    let ops = pdfcraft_content::parse(content.as_bytes()).ops;
    let font = font_resources(&doc, &p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default());
    let mut m = Metrics::from_dict(&doc, &doc.resolve(font.get(b"F1").unwrap()).as_dict().cloned().unwrap());
    assert_eq!(actual_text_space(&ops, b"F1"), Some(vec![3]));
    learn_span_space(&mut m, &ops, b"F1");
    let shown = source_show(&m, "dc ab", 12.0, 0.25, 0.0, 0.0).unwrap();
    let names: Vec<String> = shown.iter().map(|o| String::from_utf8_lossy(&o.op).into_owned()).collect();
    assert_eq!(names, ["Tj", "BDC", "Tj", "EMC", "Tj"], "{shown:?}");
    assert_eq!(shown[2].operands[0].as_string().unwrap().bytes, vec![3]);
}

#[test]
fn a_word_retyped_longer_moves_the_runs_after_it_on_its_row_along() {
    // Word writes a sentence as runs placed one after another, each in its own text object.
    // "PARIS" retyped "EXAMPLE" grows its run past where "- SIRET 852" starts: that run moves along
    // (drawn as it was) instead of being overdrawn.
    let mut doc = helvetica_page(
        "BT 0.04 Tc /F1 10 Tf 50 700 Td (de PARIS ) Tj ET BT 0 Tc /F1 10 Tf 97.05 700 Td (- SIRET 852) Tj ET BT 0.03 Tc /F1 10 Tf 152.07 700 Td (-de) Tj ET",
    );
    let lines = text_lines(&doc, 0).unwrap();
    let at = lines.iter().position(|l| l.text.contains("PARIS")).unwrap();
    replace_word(&mut doc, 0, at, 1, "EXAMPLE").unwrap();
    let doc = reopen(&doc);
    let after = text_lines(&doc, 0).unwrap();
    let text: String = after.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("|");
    assert!(text.replace('|', "").contains("de EXAMPLE - SIRET 852"), "{text}: {}", content(&doc));
    let word = after.iter().find(|l| l.text.contains("EXAMPLE")).unwrap();
    let next = after.iter().find(|l| l.text.starts_with("- SIRET") || l.text.starts_with("-")).unwrap_or_else(|| panic!("{text}"));
    if !std::ptr::eq(word, next) {
        assert!(next.rect[0] >= word.rect[2] - 0.2, "{:?} overlaps {:?}: {}", word.rect, next.rect, content(&doc));
    }
    // "-de" touched "852" (grouped apart from the row) and moves along with it.
    let tail = after.iter().find(|l| l.text.ends_with("-de")).unwrap_or_else(|| panic!("{text}"));
    let before_tail = lines.iter().find(|l| l.text == "-de").unwrap();
    assert!(tail.rect[0] > before_tail.rect[0] + 5.0, "{:?} -> {:?}: {}", before_tail.rect, tail.rect, content(&doc));
}

#[test]
fn a_forced_justified_row_takes_a_longer_last_word_in_its_gaps_and_keeps_its_right_edge() {
    // `text-align-last: justify`: each word its own run, spread to the column's right edge near
    // the page's. "line" retyped "lineage" would run off the page; the gaps narrow alike instead
    // and the row still ends where it did.
    let mut doc = helvetica_page(concat!(
        "BT 0 Tc /F1 12 Tf 390 700 Td (Fully) Tj ET BT 0.001 Tc /F1 12 Tf 429.3 700 Td (justified) Tj ET ",
        "BT 0 Tc /F1 12 Tf 484 700 Td (single) Tj ET BT 0.001 Tc /F1 12 Tf 529.3 700 Td (short) Tj ET ",
        "BT 0 Tc /F1 12 Tf 570 700 Td (line) Tj ET"
    ));
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.iter().map(|b| b.text.clone()).collect::<Vec<_>>(), ["Fully justified single short line"]);
    let end = |doc: &Document| text_lines(doc, 0).unwrap().iter().map(|l| l.rect[2]).fold(f64::MIN, f64::max);
    let old_end = end(&doc);
    replace_block(&mut doc, 0, 0, "Fully justified single short lineage").unwrap();
    let doc = reopen(&doc);
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "Fully justified single short lineage", "{}", content(&doc));
    assert!((end(&doc) - old_end).abs() < 0.6, "{old_end} -> {}: {}", end(&doc), content(&doc));
    assert!(content(&doc).contains("390 700 Td (Fully) Tj"), "{}", content(&doc));
}

#[test]
fn runs_touching_the_end_of_a_row_stay_put_when_the_row_doesnt_grow_into_them() {
    // ". Next" touches "ab cde" but is grouped apart. The paragraph's words swapped make its row
    // a fraction of a point longer (the runs space their letters differently), far less than the
    // slack a row may grow by: ". Next" is not moved (nor written again).
    let mut doc = helvetica_page(
        "BT 0.3 Tc /F1 10 Tf 50 700 Td (ab) Tj ET BT 0 Tc /F1 10 Tf 64 700 Td (cde) Tj ET BT 0.01 Tc /F1 10 Tf 80.12 700 Td (. Next) Tj ET",
    );
    let blocks = text_blocks(&doc, 0).unwrap();
    let at = blocks.iter().position(|b| b.text == "ab cde").unwrap_or_else(|| panic!("{blocks:?}"));
    replace_block(&mut doc, 0, at, "cde ab").unwrap();
    let doc = reopen(&doc);
    assert!(text_blocks(&doc, 0).unwrap().iter().any(|b| b.text == "cde ab"), "{}", content(&doc));
    assert!(content(&doc).contains("80.12 700 Td (. Next) Tj ET"), "{}", content(&doc));
}
