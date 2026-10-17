//! Regression tests for writing systems in Edit text: vertical text (fonts written vertically,
//! `/WMode 1`, and columns drawn a character at a time), soft hyphens, symbols and complex scripts.

use super::fidelity_tests::{content, page_with, reopen};
use super::*;

/// A page whose `/F1` is a CID subset (no embedded program) with `encoding` (`Identity-V` or
/// `Identity-H`) and `descendant` entries added to its CIDFont, whose codes 1 to 4 read 一丁丂七
/// through a ToUnicode range (so only the codes the page shows are known to have glyphs).
fn cid_page(content: &str, encoding: &str, descendant: &str) -> Document {
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapType 2 def 1 begincodespacerange <0000> <FFFF> endcodespacerange 1 beginbfrange <0001> <0004> <4E00> endbfrange endcmap CMapName currentdict /CMap defineresource pop end end";
    page_with(
        content,
        "<< /Font << /F1 5 0 R >> >>",
        &[
            format!("<< /Type /Font /Subtype /Type0 /BaseFont /ABCDEF+Mincho /Encoding /{encoding} /DescendantFonts [6 0 R] /ToUnicode 7 0 R >>"),
            format!(
                "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /ABCDEF+Mincho /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 1000 {descendant} >>"
            ),
            format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
        ],
    )
}

#[test]
fn a_line_in_a_font_written_vertically_is_one_vertical_column() {
    let doc = cid_page("BT /F1 20 Tf 1 0 0 1 300 700 Tm <0001000200030004> Tj ET", "Identity-V", "");
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let l = &lines[0];
    assert!(l.vertical && l.text == "一丁丂七", "{l:?}");
    // Down from the text position by four default advances (one em each), half an em either side.
    let r = l.rect;
    assert!((r[0] - 290.0).abs() < 1e-6 && (r[2] - 310.0).abs() < 1e-6, "{r:?}");
    assert!((r[3] - 700.0).abs() < 1e-6 && (r[1] - 620.0).abs() < 1e-6, "{r:?}");
    assert!((l.angle + 90.0).abs() < 1e-6 && (l.length - 80.0).abs() < 1e-6);
    let blocks = text_blocks(&doc, 0).unwrap();
    assert!(blocks.len() == 1 && blocks[0].vertical);
}

#[test]
fn vertical_metrics_and_spacing_set_the_column_s_length() {
    // /W2 gives CID 2 a 600-unit advance; a TJ number moves on down the column; /DW2 the rest.
    let doc = cid_page("BT /F1 10 Tf 1 0 0 1 100 500 Tm [<00010002> 200 <0003>] TJ ET", "Identity-V", "/DW2 [880 -900] /W2 [2 [-600 500 880]]");
    let l = &text_lines(&doc, 0).unwrap()[0];
    // 9 + 6 + 2 (the number) + 9 points down.
    assert!((l.length - 26.0).abs() < 1e-6, "{l:?}");
    assert!((l.rect[1] - 474.0).abs() < 1e-6, "{:?}", l.rect);
}

#[test]
fn two_vertical_columns_side_by_side_stay_two_lines() {
    let doc = cid_page("BT /F1 20 Tf 1 0 0 1 300 700 Tm <00010002> Tj 1 0 0 1 276 700 Tm <00030004> Tj ET", "Identity-V", "");
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines.iter().map(|l| (l.text.as_str(), l.vertical)).collect::<Vec<_>>(), [("一丁", true), ("丂七", true)]);
}

#[test]
fn a_vertical_line_retyped_keeps_the_page_s_codes_and_spacing() {
    let mut doc = cid_page("BT /F1 20 Tf 1 0 0 1 300 700 Tm [<0001> -50 <0002> -50 <0003> -50 <0004>] TJ ET", "Identity-V", "");
    let before = text_lines(&doc, 0).unwrap()[0].rect;
    let edit = replace_line(&mut doc, 0, 0, "七丂丁一").unwrap();
    assert_eq!(edit.substituted, None);
    let doc = reopen(&doc);
    let c = content(&doc);
    // Glyph for glyph in its places: the same operator with the codes reversed, nothing else.
    assert!(c.contains("[<0004> -50 <0003> -50 <0002> -50 <0001>] TJ"), "{c}");
    assert!(!c.contains("PCEd") && c.matches("Tm").count() == 1, "{c}");
    let lines = text_lines(&doc, 0).unwrap();
    assert!(lines.len() == 1 && lines[0].text == "七丂丁一" && lines[0].vertical);
    assert!(lines[0].rect.iter().zip(before).all(|(a, b)| (a - b).abs() < 1e-6));
}

#[test]
fn a_vertical_paragraph_retyped_longer_is_patched_down_its_column() {
    let mut doc = cid_page("BT /F1 20 Tf 1 0 0 1 300 700 Tm <00010002> Tj ET", "Identity-V", "");
    replace_block(&mut doc, 0, 0, "一丁一").unwrap();
    let doc = reopen(&doc);
    let c = content(&doc);
    assert!(c.contains("<000100020001>") && !c.contains("PCEd"), "{c}");
    let l = &text_lines(&doc, 0).unwrap()[0];
    assert!(l.vertical && l.text == "一丁一" && (l.rect[1] - 640.0).abs() < 1e-6, "{l:?}");
}

#[test]
fn a_column_drawn_a_character_at_a_time_is_retyped_in_the_page_s_own_codes() {
    // As Korean jamo charts are drawn: each character on its own line, T* moving down.
    let mut doc = cid_page("BT /F1 1 Tf 16 0 0 16 10 415 Tm <0001> Tj 0 -1.8 TD <0002> Tj T* <0003> Tj T* <0004> Tj ET", "Identity-H", "");
    let lines = text_lines(&doc, 0).unwrap();
    assert!(lines.len() == 1 && lines[0].vertical && lines[0].text == "一丁丂七", "{lines:?}");
    let edit = replace_block(&mut doc, 0, 0, "七丂丁一").unwrap();
    assert_eq!(edit.substituted, None);
    let doc = reopen(&doc);
    let c = content(&doc);
    // Every character stays where it was drawn, in the font's code for its new character.
    assert_eq!(
        c.split_whitespace().collect::<Vec<_>>().join(" "),
        "BT /F1 1 Tf 16 0 0 16 10 415 Tm <0004> Tj 0 -1.8 TD <0003> Tj T* <0002> Tj T* <0001> Tj ET"
    );
    let lines = text_lines(&doc, 0).unwrap();
    assert!(lines.len() == 1 && lines[0].text == "七丂丁一", "{lines:?}");
}

#[test]
fn a_column_drawn_a_character_at_a_time_rewritten_longer_keeps_its_step() {
    let mut doc = cid_page("BT /F1 1 Tf 16 0 0 16 10 415 Tm <0001> Tj 0 -1.8 TD <0002> Tj T* <0003> Tj ET", "Identity-H", "");
    replace_block(&mut doc, 0, 0, "一丁丂一").unwrap();
    let doc = reopen(&doc);
    let lines = text_lines(&doc, 0).unwrap();
    assert!(lines.len() == 1 && lines[0].vertical && lines[0].text == "一丁丂一", "{lines:?}");
    // Four characters 1.8 em (28.8 pt) apart, from the first one's baseline.
    let c = content(&doc);
    let ys: Vec<f64> = pdfcraft_content::parse(c.as_bytes()).ops.iter().filter(|o| o.is("Tm")).filter_map(|o| o.num(5)).collect();
    assert!(ys.windows(2).filter(|w| (w[0] - w[1] - 28.8).abs() < 1e-6).count() >= 3, "{c}");
    assert!(!c.contains("PCEd"), "{c}");
}

#[test]
fn removing_a_vertical_run_keeps_the_text_after_it_in_place() {
    // A paragraph cleared for the editor's background moves the text position down as its glyphs did.
    let mut doc = cid_page("BT /F1 20 Tf 1 0 0 1 300 700 Tm <00010002> Tj <0003> Tj ET", "Identity-V", "");
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 1);
    clear_block(&mut doc, 0, 0).unwrap();
    let c = content(&reopen(&doc));
    assert!(c.contains("2000") && !c.contains("-2000"), "{c}");
}

// ---- soft hyphens ---------------------------------------------------------------------------

#[test]
fn wrapping_breaks_a_long_word_at_its_last_soft_hyphen_that_fits() {
    let width = |s: &str| visible_soft(s).chars().count() as f64;
    let t = "aa con\u{ad}sti\u{ad}tu\u{ad}tion\u{ad}al bb";
    // "aa con-" fits seven, "aa consti-" does not: the break is after "con".
    assert_eq!(wrap_soft(t, 7.0, 12.0, true, width), ["aa con\u{ad}", "sti\u{ad}tu\u{ad}tion\u{ad}al", "bb"]);
    assert_eq!(wrap_soft(t, 10.0, 10.0, true, width), ["aa con\u{ad}sti\u{ad}", "tu\u{ad}tion\u{ad}al", "bb"]);
    // Without a hyphen to draw, words break at spaces only.
    assert_eq!(wrap_soft(t, 7.0, 12.0, false, width), wrap_widths(t, 7.0, 12.0, width));
    assert_eq!(visible_soft("un\u{ad}be\u{ad}"), "unbe-");
}

#[test]
fn a_rewrapped_paragraph_draws_soft_hyphens_only_where_it_breaks_and_reads_them_back() {
    let mut doc = super::fidelity_tests::helvetica_page("BT /F1 12 Tf 14 TL 72 700 Td (aaaa bbbb cccc) Tj T* (dddd eeee) Tj ET");
    let new = "aaaa bbbb un\u{ad}be\u{ad}liev\u{ad}ably dddd";
    let edit = replace_block(&mut doc, 0, 0, new).unwrap();
    assert_eq!(edit.substituted, None);
    let doc = reopen(&doc);
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert_eq!(blocks[0].text, new);
    let lines = text_lines(&doc, 0).unwrap();
    assert!(lines[0].text.ends_with("\u{ad}-") && lines.len() >= 2, "{lines:?}");
    // No soft hyphen is drawn (WinAnsi 0xAD), and the break shows a hyphen.
    let c = content(&doc);
    let shown: Vec<u8> = pdfcraft_content::parse(c.as_bytes())
        .ops
        .iter()
        .filter(|o| o.is("Tj"))
        .filter_map(|o| o.operands.first().and_then(Object::as_string).map(|s| s.bytes.clone()))
        .flatten()
        .collect();
    assert!(!shown.contains(&0xAD) && shown.contains(&b'-'), "{c}");
}

/// pdf.js issue 7855: soft hyphens that can't be hyphenation points (ending a word, or next to a
/// no-break space) made a line that wrapped after them end in a drawn hyphen, which the line's
/// fonts could not always show ("\"-\" can't be shown"). They are dropped before wrapping.
#[test]
fn soft_hyphens_ending_a_word_draw_no_hyphen() {
    let mut doc = super::fidelity_tests::helvetica_page("BT /F1 12 Tf 14 TL 72 700 Td (aaaa bbbb cccc) Tj T* (dddd eeee) Tj ET");
    replace_block(&mut doc, 0, 0, "aaaa bbbb\u{ad} cccccccccc \u{ad}\u{a0}dddd").unwrap();
    let doc = reopen(&doc);
    let lines = text_lines(&doc, 0).unwrap();
    assert!(lines.len() >= 2 && lines.iter().all(|l| !l.text.contains('-')), "{lines:?}");
    assert!(!content(&doc).contains("-)"), "no hyphen is drawn");
    assert_eq!(super::inner_soft_hyphens("\u{ad}un\u{ad}be\u{ad}\u{ad}x\u{ad}"), "un\u{ad}be\u{ad}x");
}

// ---- words moved between runs -----------------------------------------------------------------

/// A page with two subset fonts: `/F1` has glyphs (600 units wide) only for `f1`'s characters and
/// `/F2` only for `f2`'s, both WinAnsi codes with a ToUnicode map, so neither can show the other's.
fn two_font_page(content: &str, f1: &str, f2: &str) -> Document {
    let font = |name: &str, chars: &str, tu: usize| {
        let widths: Vec<String> = (32u8..=126).map(|c| if chars.contains(char::from(c)) { "600".into() } else { "0".into() }).collect();
        format!(
            "<< /Type /Font /Subtype /TrueType /BaseFont /{name} /FirstChar 32 /LastChar 126 /Widths [{}] /Encoding /WinAnsiEncoding /ToUnicode {tu} 0 R >>",
            widths.join(" ")
        )
    };
    let cmap = |chars: &str| {
        let entries: String = chars.chars().map(|c| format!("<{:02X}> <{:04X}>\n", c as u32, c as u32)).collect();
        let body = format!(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapType 2 def 1 begincodespacerange <00> <FF> endcodespacerange {} beginbfchar\n{entries}endbfchar endcmap CMapName currentdict /CMap defineresource pop end end",
            chars.chars().count()
        );
        format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len())
    };
    page_with(content, "<< /Font << /F1 5 0 R /F2 6 0 R >> >>", &[font("AAAAAA+SansOne", f1, 7), font("BBBBBB+SerifTwo", f2, 8), cmap(f1), cmap(f2)])
}

#[test]
fn two_words_swapped_between_runs_keep_their_own_fonts() {
    // "ab" in F1 and "cd" in F2, each in its own text object placed on the row.
    let mut doc = two_font_page("BT /F1 10 Tf 72 700 Td (ab ) Tj ET BT /F2 10 Tf 90 700 Td (cd) Tj ET", "ab ", "cd ");
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "ab cd");
    let edit = replace_block(&mut doc, 0, 0, "cd ab").unwrap();
    assert_eq!(edit.substituted, None);
    let doc = reopen(&doc);
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["cd ab"]);
    // Each word in the font that has its glyphs: switched to inside the other run, then back.
    let c = content(&doc);
    assert!(!c.contains("PCEd") && c.contains("/F2 10 Tf") && c.matches("/F1 10 Tf").count() >= 2, "{c}");
    let fonts: std::collections::BTreeSet<String> = text_lines(&doc, 0).unwrap().iter().map(|l| l.font.clone()).collect();
    assert_eq!(fonts.into_iter().collect::<Vec<_>>(), ["F1", "F2"]);
}

#[test]
fn a_word_drawn_in_two_runs_is_swapped_and_each_run_takes_its_part() {
    // "x ab" in F1, then "c" in F2 right after it: the word "abc" spans the two runs.
    let mut doc = two_font_page("BT /F1 10 Tf 72 700 Td (x ab) Tj ET BT /F2 10 Tf 96 700 Td (c) Tj ET", "abx ", "c");
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "x abc");
    let edit = replace_block(&mut doc, 0, 0, "abc x").unwrap();
    assert_eq!(edit.substituted, None);
    let doc = reopen(&doc);
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["abc x"]);
    assert!(!content(&doc).contains("PCEd"));
}

#[test]
fn runs_after_a_word_that_changed_width_move_along_their_row() {
    // "aaaa " then "cc d": swapped, the first run is two glyphs shorter, so the second starts two
    // glyphs (12 points) earlier and the row still ends where it did.
    let mut doc = two_font_page("BT /F1 10 Tf 72 700 Td (aaaa ) Tj ET BT /F2 10 Tf 102 700 Td (cc d) Tj ET", "a ", "cd ");
    let end = text_lines(&doc, 0).unwrap()[1].rect[2];
    replace_block(&mut doc, 0, 0, "cc aaaa d").unwrap();
    let doc = reopen(&doc);
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["cc aaaa d"]);
    let lines = text_lines(&doc, 0).unwrap();
    let right = lines.iter().map(|l| l.rect[2]).fold(f64::MIN, f64::max);
    assert!((right - end).abs() < 0.01, "{right} vs {end}: {lines:?}");
    // The move is a TJ adjustment around the run's glyphs, undone after them.
    let c = content(&doc);
    assert!(c.contains("[1200] TJ") && c.contains("[-1200] TJ"), "{c}");
}

#[test]
fn a_longer_word_runs_over_a_space_drawn_on_its_own_and_takes_it_along() {
    // "x" then a space placed on its own, then "yyy" in the next run: "x" becomes "yyy".
    let mut doc = two_font_page("BT /F1 10 Tf 72 700 Td (x) Tj 6 0 Td ( ) Tj ET BT /F2 10 Tf 84 700 Td (yyy) Tj ET", "xy ", "xy ");
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "x yyy");
    replace_block(&mut doc, 0, 0, "yyy x").unwrap();
    let doc = reopen(&doc);
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["yyy x"]);
}

#[test]
fn a_word_placed_on_its_own_after_a_swapped_one_moves_along_with_it() {
    // The second run places its last word with a move of its own: it keeps its gap as the swapped
    // word before it grows, and the row ends where it did.
    let mut doc = two_font_page("BT /F1 10 Tf 72 700 Td (aaaa ) Tj ET BT /F2 10 Tf 102 700 Td (cc ) Tj 18 0 Td (d) Tj ET", "a ", "cd ");
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "aaaa cc d");
    let end = text_lines(&doc, 0).unwrap().iter().map(|l| l.rect[2]).fold(f64::MIN, f64::max);
    replace_block(&mut doc, 0, 0, "cc aaaa d").unwrap();
    let doc = reopen(&doc);
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["cc aaaa d"]);
    let right = text_lines(&doc, 0).unwrap().iter().map(|l| l.rect[2]).fold(f64::MIN, f64::max);
    assert!((right - end).abs() < 0.01, "{right} vs {end}");
}

// ---- complex scripts on the styled path ---------------------------------------------------------

/// Whether the look-alike fonts are fetched (`cargo xtask models`, or `PDFCRAFT_MODELS`).
fn look_alikes() -> bool {
    let found = pdfcraft_fonts::faces::look_alike_dirs().iter().any(|d| d.join("lookalike-sansdevanagari.ttf").is_file());
    if !found {
        eprintln!("skipped: the look-alike fonts are not fetched (cargo xtask models, or set PDFCRAFT_MODELS)");
    }
    found
}

/// [`two_font_page`] whose F2 maps x, y, z and w to ก, ข, ค and SARA I (U+0E34).
fn thai_page(content: &str) -> Document {
    let mut doc = two_font_page(content, "ab ", "xyzw");
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapType 2 def 1 begincodespacerange <00> <FF> endcodespacerange 4 beginbfchar <78> <0E01> <79> <0E02> <7A> <0E04> <77> <0E34> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end";
    let tu = doc.add(Object::Stream(pdfcraft_cos::Stream::from_raw(Dict::new(), cmap.as_bytes().to_vec())));
    let page = page_dict(&doc, 0).unwrap();
    let mut res = page.dict.get(b"Resources").and_then(|r| doc.dict(r)).unwrap();
    let mut fonts = res.get(b"Font").and_then(|f| doc.dict(f)).unwrap();
    let mut f2 = fonts.get(b"F2").and_then(|f| doc.dict(f)).unwrap();
    f2.set(b"ToUnicode".to_vec(), Object::Ref(tu));
    fonts.set(b"F2".to_vec(), Object::Dict(f2));
    res.set(b"Font".to_vec(), Object::Dict(fonts));
    doc.update_dict(page.obj, |d| d.set(b"Resources".to_vec(), Object::Dict(res))).unwrap();
    reopen(&doc)
}

#[test]
fn thai_a_styled_paragraph_s_font_has_codes_for_is_drawn_with_them_unshaped() {
    pdfcraft_fonts::faces::override_on_this_thread(None);
    // F2's codes x, y, z and w read as ก, ข, ค and SARA I (a mark): a row break typed in sends
    // the paragraph to the styled layout, which draws the Thai with the page's codes, unshaped
    // (no "complete source face" error, no other font).
    let mut doc = thai_page("BT /F1 10 Tf 72 700 Td (ab ) Tj ET BT /F2 10 Tf 90 700 Td (xyzw) Tj ET");
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].text, "ab \u{0e01}\u{0e02}\u{0e04}\u{0e34}");
    let edit = replace_block(&mut doc, 0, 0, "ab \u{0e01}\u{0e02}\n\u{0e04}\u{0e34}").unwrap();
    assert_eq!(edit.substituted, None);
    let c = content(&reopen(&doc));
    assert!(c.contains("(xy)") && c.contains("(zw)") && !c.contains("PCEd"), "{c}");
}

#[test]
fn devanagari_a_styled_paragraph_s_fonts_lack_is_shaped_by_its_look_alike_and_embedded_as_a_subset() {
    if !look_alikes() {
        return;
    }
    // The look-alike itself, so the machine's installed fonts don't answer.
    let Some(dir) = pdfcraft_fonts::faces::look_alike_dirs().into_iter().find(|d| d.join("lookalike-sansdevanagari.ttf").is_file()) else { return };
    let face = pdfcraft_fonts::faces::Face::from_file(
        &dir.join("lookalike-sansdevanagari.ttf"),
        "Noto Sans Devanagari",
        pdfcraft_fonts::faces::Source::LookAlike,
    );
    pdfcraft_fonts::faces::override_on_this_thread(face);
    let mut doc = two_font_page("BT /F1 10 Tf 72 700 Td (ab ) Tj ET BT /F2 10 Tf 90 700 Td (cd) Tj ET", "ab ", "cd ");
    // "नमस्ते" needs conjuncts and a reordered vowel sign: shaped, its glyphs in a subset.
    let edit = replace_block(&mut doc, 0, 0, "ab\n\u{0928}\u{092e}\u{0938}\u{094d}\u{0924}\u{0947} cd").unwrap();
    assert!(edit.substituted.is_some());
    let doc = reopen(&doc);
    let page = page_dict(&doc, 0).unwrap();
    let res = page.dict.get(b"Resources").and_then(|r| doc.dict(r)).unwrap();
    let fonts = res.get(b"Font").and_then(|f| doc.dict(f)).unwrap();
    let shaped = fonts.get(b"PCEdShaped").and_then(|f| doc.dict(f)).expect("a shaped subset font");
    assert_eq!(shaped.name(b"Subtype"), Some(b"Type0".as_slice()));
    let base = shaped.name(b"BaseFont").map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
    assert!(base.contains('+') && base.contains("Devanagari"), "{base}");
    // It reads as typed.
    let text: Vec<String> = text_blocks(&doc, 0).unwrap().iter().map(|b| b.text.clone()).collect();
    assert!(text.iter().any(|t| t.contains("\u{0928}\u{092e}\u{0938}\u{094d}\u{0924}\u{0947}")), "{text:?}");
}

#[test]
fn a_character_a_vertical_line_s_font_lacks_comes_from_a_look_alike_written_vertically() {
    let Some(dir) = pdfcraft_fonts::faces::look_alike_dirs().into_iter().find(|d| d.join("lookalike-bizudpgothic-regular.ttf").is_file()) else {
        eprintln!("skipped: the look-alike fonts are not fetched (cargo xtask models, or set PDFCRAFT_MODELS)");
        return;
    };
    let face = pdfcraft_fonts::faces::Face::from_file(
        &dir.join("lookalike-bizudpgothic-regular.ttf"),
        "BIZ UDPGothic",
        pdfcraft_fonts::faces::Source::LookAlike,
    );
    pdfcraft_fonts::faces::override_on_this_thread(face);
    let mut doc = cid_page("BT /F1 20 Tf 1 0 0 1 300 700 Tm <00010002> Tj ET", "Identity-V", "");
    // A kana the subset has no code for, typed between the two ideographs.
    let edit = replace_line(&mut doc, 0, 0, "\u{4e00}\u{3042}\u{4e01}").unwrap();
    assert!(edit.substituted.is_some());
    let doc = reopen(&doc);
    let page = page_dict(&doc, 0).unwrap();
    let res = page.dict.get(b"Resources").and_then(|r| doc.dict(r)).unwrap();
    let fonts = res.get(b"Font").and_then(|f| doc.dict(f)).unwrap();
    let vertical = fonts.get(b"PCEdVertical").and_then(|f| doc.dict(f)).expect("a vertical fallback font");
    assert_eq!(vertical.name(b"Encoding"), Some(b"Identity-V".as_slice()));
    // Still one column, reading as typed, three ems long.
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines.iter().map(|l| (l.text.as_str(), l.vertical)).collect::<Vec<_>>(), [("\u{4e00}\u{3042}\u{4e01}", true)]);
    assert!((lines[0].rect[1] - 640.0).abs() < 0.5, "{:?}", lines[0].rect);
}
