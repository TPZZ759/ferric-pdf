//! Rewriting a paragraph touches only what changed: unchanged rows keep their operators, new
//! text stays in its run's marked-content sequence, other text under the paragraph stays, and no
//! near-identity horizontal scaling is written.

use super::grouping_tests::{FONTS, fonts, page, pdf};
use super::*;

/// The page's text-showing operators with the marked-content id they are inside (the innermost
/// one with an MCID) and whether they are inside a text object; panics on a nested `BT`.
fn shows(doc: &Document) -> Vec<(Option<i64>, String)> {
    let p = page_dict(doc, 0).unwrap();
    let data: Vec<u8> = content_streams(doc, &p.dict).into_iter().flat_map(|(_, d)| d).collect();
    let mut marks: Vec<Option<i64>> = Vec::new();
    let mut in_text = false;
    let mut out = Vec::new();
    for op in pdfcraft_content::parse(&data).ops {
        match op.op.as_slice() {
            b"BDC" => marks.push(op.operands.get(1).and_then(Object::as_dict).and_then(|d| d.get(b"MCID")).and_then(Object::as_int)),
            b"BMC" => marks.push(None),
            b"EMC" => {
                marks.pop();
            }
            b"BT" => {
                assert!(!in_text, "nested text object");
                in_text = true;
            }
            b"ET" => in_text = false,
            b"q" | b"Q" | b"cm" | b"re" | b"m" | b"l" | b"S" | b"f" => assert!(!in_text, "{} inside a text object", String::from_utf8_lossy(&op.op)),
            b"Tj" | b"TJ" => {
                assert!(in_text);
                let text = match op.operands.first() {
                    Some(Object::String(s)) => String::from_utf8_lossy(&s.bytes).into_owned(),
                    Some(Object::Array(a)) => a
                        .iter()
                        .filter_map(|x| match x {
                            Object::String(s) => Some(String::from_utf8_lossy(&s.bytes).into_owned()),
                            _ => None,
                        })
                        .collect(),
                    _ => String::new(),
                };
                out.push((marks.iter().rev().find_map(|m| *m), text));
            }
            _ => {}
        }
    }
    out
}

fn tagged(content: &str, parent_tree: &str, elements: &[&str]) -> Document {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 8 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources {FONTS} /StructParents 0 >>"),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    objs.extend(fonts());
    objs.push(format!("<< /Type /StructTreeRoot /ParentTree << /Nums [0 {parent_tree}] >> >>"));
    objs.extend(elements.iter().map(|e| e.to_string()));
    pdf(&objs)
}

#[test]
fn a_rewritten_paragraph_stays_in_its_own_tag_and_keeps_its_unchanged_rows() {
    // Chrome: each block's content in its own /NonStruct marked content, outside the text objects.
    let content = "/NonStruct << /MCID 0 >> BDC BT /F2 18 Tf 50 700 Td (Heading) Tj ET EMC \
                   /NonStruct << /MCID 1 >> BDC BT /F1 12 Tf 50 670 Td (First row of the body) Tj ET \
                   BT /F1 12 Tf 50 655 Td (second row of it) Tj ET EMC";
    let mut doc = tagged(
        content,
        "[9 0 R 10 0 R]",
        &["<< /Type /StructElem /S /H1 /P 8 0 R /Pg 3 0 R /K 0 >>", "<< /Type /StructElem /S /P /P 8 0 R /Pg 3 0 R /K 1 >>"],
    );
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["Heading", "First row of the body second row of it"]);
    let draft = format!("{}\nand a third row", blocks[1].editor_text);
    rewrite_block(&mut doc, 0, 1, Some(&draft), &BlockStyle::default()).unwrap();
    let after = shows(&doc);
    // The heading keeps only its own text; every body row is in the body's tag.
    assert_eq!(after.iter().filter(|(m, _)| *m == Some(0)).map(|(_, t)| t.as_str()).collect::<Vec<_>>(), ["Heading"]);
    let body: Vec<&str> = after.iter().filter(|(m, _)| *m == Some(1)).map(|(_, t)| t.as_str()).collect();
    assert_eq!(body, ["First row of the body", "second row of it", "and a third row"], "{after:?}");
    // The unchanged rows were not written again: their operators are the source's own.
    let p = page_dict(&doc, 0).unwrap();
    let data = String::from_utf8_lossy(&content_streams(&doc, &p.dict).into_iter().flat_map(|(_, d)| d).collect::<Vec<u8>>()).into_owned();
    assert!(data.contains("BT /F1 12 Tf 50 670 Td (First row of the body) Tj ET"), "{data}");
    assert!(data.contains("BT /F1 12 Tf 50 655 Td (second row of it) Tj ET"), "{data}");
    let lines = text_lines(&doc, 0).unwrap();
    assert!(lines.iter().any(|l| l.text == "and a third row" && (l.origin_baseline() - 640.0).abs() < 0.01));
}

#[test]
fn text_rewritten_inside_a_text_object_stays_in_its_marked_content() {
    // LaTeX-style tagging: the marked content opens inside the text object.
    let content = "BT /F1 12 Tf /P << /MCID 0 >> BDC 50 700 Td (Alpha paragraph text) Tj EMC \
                   /P << /MCID 1 >> BDC 0 -40 Td (Beta paragraph text) Tj EMC ET";
    let mut doc = tagged(
        content,
        "[9 0 R 10 0 R]",
        &["<< /Type /StructElem /S /P /P 8 0 R /Pg 3 0 R /K 0 >>", "<< /Type /StructElem /S /P /P 8 0 R /Pg 3 0 R /K 1 >>"],
    );
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.len(), 2);
    rewrite_block(&mut doc, 0, 1, Some("Beta paragraph changed\nand more"), &BlockStyle::default()).unwrap();
    let after = shows(&doc);
    assert_eq!(after.iter().filter(|(m, _)| *m == Some(0)).map(|(_, t)| t.as_str()).collect::<Vec<_>>(), ["Alpha paragraph text"]);
    assert!(after.iter().filter(|(_, t)| t.contains("changed") || t.contains("more")).all(|(m, _)| *m == Some(1)), "{after:?}");
    let texts: Vec<String> = text_lines(&doc, 0).unwrap().into_iter().map(|l| l.text).collect();
    assert!(texts.contains(&"Alpha paragraph text".to_string()), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("changed")) && texts.iter().any(|t| t.contains("and more")), "{texts:?}");
}

#[test]
fn rewriting_a_text_box_keeps_the_body_text_under_it() {
    // A Word text box drawn over body text: editing the box must not erase the words under it.
    let mut doc = page(
        "BT /F1 12 Tf 50 700 Td (Body text runs under the box here) Tj ET \
         q 1 1 1 rg 100 692 90 24 re f Q \
         BT /F2 12 Tf 102 701 Td (Box label) Tj ET",
    );
    let blocks = text_blocks(&doc, 0).unwrap();
    let index = blocks.iter().position(|b| b.text == "Box label").unwrap();
    rewrite_block(&mut doc, 0, index, Some("Box label\nsecond"), &BlockStyle::default()).unwrap();
    let texts: Vec<String> = text_lines(&doc, 0).unwrap().into_iter().map(|l| l.text).collect();
    assert!(texts.contains(&"Body text runs under the box here".to_string()), "{texts:?}");
    assert!(texts.contains(&"second".to_string()), "{texts:?}");
}

#[test]
fn horizontal_scaling_a_hair_from_100_is_written_as_100() {
    let state = TextState {
        font: None,
        char_spacing: 0.0,
        word_spacing: 0.0,
        scale: 0.999_999,
        leading: 0.0,
        rise: 0.0,
        render: 0,
        fill: Vec::new(),
        stroke: Vec::new(),
        line_width: None,
    };
    let tz = |s: &TextState| s.ops().into_iter().find(|o| o.is("Tz")).and_then(|o| o.num(0)).unwrap();
    assert_eq!(tz(&state), 100.0);
    assert!((tz(&TextState { scale: 1.0137, ..state.clone() }) - 101.37).abs() < 1e-9);
}

#[test]
fn letters_a_subset_has_only_in_a_ligature_are_shown_with_it() {
    // Chrome subsets draw "fi" as one glyph and have no "f" or "i" of their own: "figures" is
    // still shown in the font (and measured), not in a fallback face.
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /X def 1 begincodespacerange <00> <FF> endcodespacerange \
                6 beginbfchar <01> <00660069> <02> <0067> <03> <0075> <04> <0072> <05> <0065> <06> <0073> endbfchar endcmap end end";
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        "<< /Length 0 >>\nstream\n\nendstream".into(),
        "<< /Type /Font /Subtype /TrueType /BaseFont /AAAAAA+Some /FirstChar 1 /LastChar 6 /Widths [556 500 500 333 444 389] /ToUnicode 6 0 R >>"
            .into(),
    ];
    objs.push(format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()));
    let doc = pdf(&objs);
    let font = doc.dict(&Object::Ref(pdfcraft_cos::ObjRef::new(5, 0))).unwrap();
    let m = Metrics::from_dict(&doc, &font);
    assert_eq!(m.ligatures().first().map(|(t, b)| (t.as_str(), b.clone())), Some(("fi", vec![1])));
    assert_eq!(own_encode(&m, "figures"), Some(vec![1, 2, 3, 4, 5, 6]));
    assert!(source_encodes(&m, "figures"));
    assert_eq!(own_encode(&m, "f"), None);
}

const RUNS_AWAY: &str = "BT /F1 12 Tf 50 700 Td (The quick brown fox jumps) Tj 0 -14 Td (over the lazy dog and) Tj 0 -14 Td (runs away.) Tj ET";

#[test]
fn a_row_that_grows_runs_on_into_the_rows_after_it() {
    // The grown row no longer fits: its last words start the next row, which wraps on in turn,
    // instead of a row of their own.
    let mut doc = page(RUNS_AWAY);
    let block = text_blocks(&doc, 0).unwrap()[0].clone();
    rewrite_block(&mut doc, 0, 0, Some(&block.editor_text.replace("quick", "very quickest")), &BlockStyle::default()).unwrap();
    let after = text_blocks(&doc, 0).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].editor_text, "The very quickest brown\nfox jumps over the lazy\ndog and runs away.");
}

#[test]
fn a_paragraph_with_text_right_below_condenses_a_grown_row_instead_of_drawing_over_it() {
    // A bold paragraph one row below: a fourth row would be drawn over it (and look bold).
    let mut doc = page(&format!("{RUNS_AWAY} BT /F2 12 Tf 50 658 Td (Next paragraph in bold) Tj ET"));
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.len(), 2);
    let draft = blocks[0].editor_text.replace("runs away.", "runs away very far into the wood");
    rewrite_block(&mut doc, 0, 0, Some(&draft), &BlockStyle::default()).unwrap();
    let lines = text_lines(&doc, 0).unwrap();
    let row = lines.iter().find(|l| l.text.contains("very far")).unwrap();
    assert!((row.origin_baseline() - 672.0).abs() < 0.01, "the row stays where it was");
    assert_eq!(row.text, "runs away very far into the wood");
    assert!(row.rect[2] <= blocks[0].rect[2] + 1.0, "condensed to the paragraph's width: {:?} {:?}", row.rect, blocks[0].rect);
    assert!(
        lines.iter().all(|l| l.text == "Next paragraph in bold" || (l.origin_baseline() - 658.0).abs() > 1.0),
        "nothing drawn over the next paragraph"
    );
}

#[test]
fn letters_of_a_cid_subset_at_its_default_width_are_its_own() {
    // Chrome leaves glyphs of the default width out of /W and maps runs of used glyphs with a
    // bfrange: "a" and "n" are in the subset and are not drawn in a fallback face.
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /X def 1 begincodespacerange <0000> <FFFF> endcodespacerange \
                1 beginbfchar <0003> <0020> endbfchar 1 beginbfrange <0044> <005A> <0061> endbfrange endcmap end end";
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        "<< /Length 0 >>\nstream\n\nendstream".into(),
        "<< /Type /Font /Subtype /Type0 /BaseFont /CAAAAA+Some-Italic /Encoding /Identity-H /DescendantFonts [7 0 R] /ToUnicode 6 0 R >>".into(),
    ];
    objs.push(format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()));
    objs.push("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /CAAAAA+Some-Italic /DW 500 /W [3 [250] 70 [443]] >>".into());
    let doc = pdf(&objs);
    let font = doc.dict(&Object::Ref(pdfcraft_cos::ObjRef::new(5, 0))).unwrap();
    let m = Metrics::from_dict(&doc, &font);
    assert_eq!(own_encode(&m, "an"), Some(vec![0, 0x44, 0, 0x51]));
}

/// The page's content after an edit, as text.
fn content(doc: &Document) -> String {
    let p = page_dict(doc, 0).unwrap();
    String::from_utf8_lossy(&content_streams(doc, &p.dict).into_iter().flat_map(|(_, d)| d).collect::<Vec<u8>>()).into_owned()
}

/// Whether the clip that clipping text (`Tr` 4 to 7) showing `word` adds is still in effect
/// where the page fills (`f`) after it: no `Q` between closes a `q` opened before its text.
fn clip_reaches_fill(doc: &Document, word: &str) -> bool {
    let p = page_dict(doc, 0).unwrap();
    let data: Vec<u8> = content_streams(doc, &p.dict).into_iter().flat_map(|(_, d)| d).collect();
    let (mut depth, mut mode, mut clip_depth) = (0i32, 0i64, None);
    for op in pdfcraft_content::parse(&data).ops {
        match op.op.as_slice() {
            b"q" => depth += 1,
            b"Q" => {
                depth -= 1;
                if clip_depth.is_some_and(|d| depth < d) {
                    return false;
                }
            }
            b"Tr" => mode = op.operands.first().and_then(Object::as_int).unwrap_or(0),
            b"Tj" | b"TJ"
                if (4..=7).contains(&mode)
                    && op.operands.iter().any(|o| match o {
                        Object::String(s) => String::from_utf8_lossy(&s.bytes).contains(word),
                        Object::Array(a) => a.iter().any(|x| matches!(x, Object::String(s) if String::from_utf8_lossy(&s.bytes).contains(word))),
                        _ => false,
                    }) =>
            {
                clip_depth = Some(depth)
            }
            b"f" if clip_depth.is_some() => return true,
            _ => {}
        }
    }
    false
}

#[test]
fn clipping_text_rewritten_still_clips_what_follows() {
    let source = "q BT 7 Tr /F1 48 Tf 50 600 Td (CLIP) Tj ET 0 0 1 rg 0 0 600 800 re f Q";
    for draft in ["CLIPS", "CLIP\nTWO"] {
        let mut doc = page(source);
        assert!(clip_reaches_fill(&doc, "CLIP"));
        rewrite_block(&mut doc, 0, 0, Some(draft), &BlockStyle::default()).unwrap();
        assert!(clip_reaches_fill(&doc, if draft == "CLIPS" { "CLIPS" } else { "TWO" }), "{draft:?}: {}", content(&doc));
    }
}

#[test]
fn a_clipping_paragraph_laid_out_again_still_clips_what_follows() {
    // Too long to patch in place: the paragraph is laid out again (one style).
    let mut doc = page("q BT 7 Tr /F1 48 Tf 50 600 Td (CLIP) Tj 0 -50 Td (MORE) Tj ET 0 0 1 rg 0 0 600 800 re f Q");
    rewrite_block(&mut doc, 0, 0, Some("CLIPPING WORDS AND MANY MORE WORDS"), &BlockStyle::default()).unwrap();
    assert!(clip_reaches_fill(&doc, "CLIPPING"), "{}", content(&doc));
}

#[test]
fn a_turned_paragraph_laid_out_again_keeps_its_direction_size_and_rows() {
    // Reading down the page (−90°) and up it (90°), two rows each.
    for (m, angle) in [("0 -1 1 0 100 700", -90.0), ("0 1 -1 0 300 300", 90.0)] {
        let source = format!("BT /F1 12 Tf {m} Tm (turned text in a row) Tj 0 -14 Td (and its second row) Tj ET");
        for draft in ["turned text in a row\nand its second row\nand a third", "turned words in a much longer row than before and its second row"] {
            let mut doc = page(&source);
            let before = text_lines(&doc, 0).unwrap();
            assert!(before.iter().all(|l| (l.angle - angle).abs() < 0.01), "{:?}", before.iter().map(|l| l.angle).collect::<Vec<_>>());
            rewrite_block(&mut doc, 0, 0, Some(draft), &BlockStyle::default()).unwrap();
            let after = text_lines(&doc, 0).unwrap();
            let blocks = text_blocks(&doc, 0).unwrap();
            assert_eq!(blocks.len(), 1, "{draft:?} {angle}: {:?}", blocks.iter().map(|b| &b.text).collect::<Vec<_>>());
            assert_eq!(blocks[0].text.split_whitespace().collect::<Vec<_>>(), draft.split_whitespace().collect::<Vec<_>>());
            for l in &after {
                assert!((l.angle - angle).abs() < 0.01 && (l.size - 12.0).abs() < 0.01, "{draft:?}: {:?} {} {}", l.text, l.angle, l.size);
            }
            // Every row is one line (not split into fragments).
            assert_eq!(after.len(), blocks[0].rows.len(), "{:?}", after.iter().map(|l| &l.text).collect::<Vec<_>>());
        }
    }
}

#[test]
fn right_to_left_words_of_two_table_cells_are_not_run_together() {
    // Two header cells of an Arabic table (each its own TH), 6 pt apart: two lines, not one
    // reading "الملالم" without a space; untagged, they are one line with a space between.
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /X def 1 begincodespacerange <00> <FF> endcodespacerange \
                3 beginbfchar <01> <0627> <02> <0644> <03> <0645> endbfchar endcmap end end";
    let cells = |tagged: bool| {
        let (open0, open1, close) = if tagged { ("/TH << /MCID 0 >> BDC ", "/TH << /MCID 1 >> BDC ", " EMC") } else { ("", "", "") };
        format!("{open0}BT /F9 12 Tf 200 700 Td <030201> Tj ET{close} {open1}BT /F9 12 Tf 182 700 Td <030201> Tj ET{close}")
    };
    for tagged in [true, false] {
        let content = cells(tagged);
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 8 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /Font << /F9 5 0 R >> >> /StructParents 0 >>".into(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /TrueType /BaseFont /AAAAAA+Arabic /FirstChar 1 /LastChar 3 /Widths [250 250 500] /ToUnicode 6 0 R >>".into(),
        ];
        objs.push(format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()));
        objs.push("null".into());
        objs.push("<< /Type /StructTreeRoot /ParentTree << /Nums [0 [9 0 R 10 0 R]] >> >>".into());
        objs.push("<< /Type /StructElem /S /TH /P 8 0 R /K 0 >>".into());
        objs.push("<< /Type /StructElem /S /TH /P 8 0 R /K 1 >>".into());
        let doc = pdf(&objs);
        let texts: Vec<String> = text_lines(&doc, 0).unwrap().into_iter().map(|l| l.text).collect();
        if tagged {
            assert_eq!(texts, ["\u{0627}\u{0644}\u{0645}", "\u{0627}\u{0644}\u{0645}"], "{texts:?}");
        } else {
            assert_eq!(texts.len(), 1, "{texts:?}");
            assert_eq!(texts[0].split(' ').count(), 2, "{texts:?}");
        }
    }
}

#[test]
fn arabic_drawn_with_presentation_forms_reads_and_edits_as_letters() {
    // "سلام" drawn as a shaping writer maps its glyphs (ToUnicode to presentation forms), left to
    // right: isolated meem, final lam-alef, initial seen.
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def \
                /CMapName /Forms def /CMapType 2 def 1 begincodespacerange <00> <FF> endcodespacerange \
                4 beginbfchar <20> <0020> <61> <FEE1> <62> <FEFC> <63> <FEB3> endbfchar endcmap CMapName currentdict /CMap defineresource pop end end";
    let content = "BT /F1 20 Tf 300 700 Td (abc) Tj ET";
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode 6 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
    ];
    let mut doc = pdf(&objs);
    let read = |doc: &Document| text_lines(doc, 0).unwrap().iter().map(|l| l.text.clone()).collect::<Vec<_>>().join("\n");
    assert_eq!(read(&doc), "سلام");
    assert_eq!(text_blocks(&doc, 0).unwrap()[0].editor_text, "سلام");
    // Typed letters are drawn with the font's own forms, and read back as typed, saved too.
    replace_line(&mut doc, 0, 0, "سلام سلام").unwrap();
    assert_eq!(read(&doc), "سلام سلام");
    let shown: String = shows(&doc).into_iter().map(|(_, t)| t).collect();
    assert_eq!(shown, "abc abc");
    let saved = pdfcraft_cos::write_incremental(&doc, &pdfcraft_cos::SaveOptions::default()).unwrap();
    let reopened = Document::open(std::sync::Arc::new(saved)).unwrap();
    assert_eq!(read(&reopened), "سلام سلام");
}
