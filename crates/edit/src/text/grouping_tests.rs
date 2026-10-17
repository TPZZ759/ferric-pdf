//! Paragraph grouping (`text_blocks`): a heading, body paragraphs, list items and tagged blocks
//! are separate paragraphs, so editing one word rewrites one paragraph, not the page.

use std::sync::Arc;

use pdfcraft_cos::Document;

use super::*;

/// A PDF from its objects (numbered from 1; object 1 is the catalog).
pub(super) fn pdf(objs: &[String]) -> Document {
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

pub(super) const FONTS: &str = "<< /Font << /F1 5 0 R /F2 6 0 R /F3 7 0 R >> >>";

pub(super) fn fonts() -> Vec<String> {
    ["Helvetica", "Helvetica-Bold", "Helvetica-Oblique"]
        .iter()
        .map(|f| format!("<< /Type /Font /Subtype /Type1 /BaseFont /{f} /Encoding /WinAnsiEncoding >>"))
        .collect()
}

pub(super) fn page(content: &str) -> Document {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources {FONTS} >>"),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    objs.extend(fonts());
    pdf(&objs)
}

fn texts(doc: &Document) -> Vec<String> {
    text_blocks(doc, 0).unwrap().into_iter().map(|b| b.text).collect()
}

#[test]
fn a_heading_and_paragraphs_of_one_style_are_separate_paragraphs() {
    // Chrome's layout: a 24 pt bold heading, then 12 pt paragraphs 16.5 pt apart with 9 pt more
    // between paragraphs, all left-aligned (once the whole page was one paragraph).
    let doc = page(
        "BT /F2 24 Tf 50 700 Td (Specimen) Tj ET \
         BT /F1 12 Tf 50 668 Td (The committee reviewed the figures) Tj 0 -16.5 Td (and found that revenue had grown.) Tj ET \
         BT /F1 12 Tf 50 626.5 Td (After a long discussion the members) Tj 0 -16.5 Td (agreed to postpone the decision.) Tj ET \
         BT /F2 12 Tf 50 585 Td (Bold: a quick brown fox jumps over) Tj 0 -16.5 Td (the lazy dog in a bold paragraph.) Tj ET \
         BT /F3 12 Tf 50 552 Td (Italic: typography is the art of) Tj 0 -16.5 Td (arranging type in an italic one.) Tj ET",
    );
    assert_eq!(
        texts(&doc),
        [
            "Specimen",
            "The committee reviewed the figures and found that revenue had grown.",
            "After a long discussion the members agreed to postpone the decision.",
            "Bold: a quick brown fox jumps over the lazy dog in a bold paragraph.",
            "Italic: typography is the art of arranging type in an italic one.",
        ]
    );
}

#[test]
fn a_bold_word_inside_a_row_keeps_its_paragraph_and_a_superscript_its_row() {
    let doc = page(
        "BT /F1 12 Tf 50 700 Td (Plain text with a ) Tj /F2 12 Tf (bold) Tj /F1 12 Tf ( word in it) Tj ET \
         BT /F1 12 Tf 50 684 Td (and E = mc) Tj ET BT /F1 8 Tf 1 0 0 1 112 689 Tm (2) Tj ET BT /F1 12 Tf 117 684 Td ( on its row.) Tj ET",
    );
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.len(), 1, "{:?}", texts(&doc));
    assert_eq!(blocks[0].rows.len(), 2);
}

#[test]
fn list_items_are_paragraphs_of_their_own() {
    let doc = page(
        "BT /F1 12 Tf 50 700 Td (\\225 First bullet) Tj 0 -15 Td (\\225 Second bullet that wraps onto) Tj 12 -15 Td (a second row) Tj -12 -15 Td (\\225 Third bullet) Tj ET \
         BT /F1 12 Tf 50 620 Td (1. Numbered step) Tj 0 -15 Td (2. Another step) Tj ET",
    );
    assert_eq!(
        texts(&doc),
        [
            "\u{2022} First bullet",
            "\u{2022} Second bullet that wraps onto a second row",
            "\u{2022} Third bullet",
            "1. Numbered step",
            "2. Another step"
        ]
    );
}

#[test]
fn a_first_line_indent_starts_a_paragraph() {
    // Justified rows share both edges; a new paragraph's first row is indented.
    let doc = page(
        "BT /F1 12 Tf 50 700 Td (aaaa aaaa aaaa aaaa aaaa aaaa aaaa aaaa) Tj ET \
         BT /F1 12 Tf 80 685 Td (bbbb bbbb bbbb bbbb bbbb bbbb bbbb) Tj ET \
         BT /F1 12 Tf 50 670 Td (dddd dddd dddd dddd dddd dddd dddd dddd) Tj ET",
    );
    let first = text_lines(&doc, 0).unwrap();
    // The fixture's rows end together (within half an em), as justified text does.
    assert!((first[0].rect[2] - first[1].rect[2]).abs() < 1.0, "{:?}", first.iter().map(|l| l.rect).collect::<Vec<_>>());
    assert_eq!(texts(&doc).len(), 2, "{:?}", texts(&doc));
}

#[test]
fn rows_of_two_tagged_blocks_are_two_paragraphs_whatever_their_tag() {
    // Chrome tags each block's content /NonStruct and names it only in the structure tree; the
    // second paragraph is a pitch below the first, so only the tags separate them. A link inside
    // the second paragraph (its own marked content) stays in it.
    let content = "/NonStruct << /MCID 0 >> BDC BT /F1 12 Tf 50 700 Td (First paragraph of text) Tj ET EMC \
                   /NonStruct << /MCID 1 >> BDC BT /F1 12 Tf 50 685 Td (Second paragraph with a ) Tj ET EMC \
                   /NonStruct << /MCID 2 >> BDC BT /F1 12 Tf 187.4 685 Td (link) Tj ET EMC \
                   /NonStruct << /MCID 3 >> BDC BT /F1 12 Tf 50 670 Td (and a second row.) Tj ET EMC";
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 8 0 R /MarkInfo << /Marked true >> >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources {FONTS} /StructParents 0 >>"),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    objs.extend(fonts());
    objs.extend([
        "<< /Type /StructTreeRoot /K [9 0 R 10 0 R] /ParentTree << /Nums [0 [9 0 R 10 0 R 11 0 R 10 0 R]] >> >>".to_string(),
        "<< /Type /StructElem /S /P /P 8 0 R /Pg 3 0 R /K 0 >>".into(),
        "<< /Type /StructElem /S /P /P 8 0 R /Pg 3 0 R /K [1 11 0 R 3] >>".into(),
        "<< /Type /StructElem /S /Link /P 10 0 R /Pg 3 0 R /K 2 >>".into(),
    ]);
    let doc = pdf(&objs);
    assert_eq!(texts(&doc), ["First paragraph of text", "Second paragraph with a link and a second row."]);
}

#[test]
fn a_run_in_heading_does_not_set_its_row_apart() {
    // tracemonkey's "Categories and Subject Descriptors" (bold) runs into the paragraph's text,
    // which goes on on the next row: one paragraph, as before its font was known to be bold.
    let doc = page(
        "BT /F2 9 Tf 50 700 Td (Categories and Subject Descriptors ) Tj /F1 9 Tf (D.3.4 [) Tj /F3 9 Tf (Programming Languages) Tj ET \
         BT /F3 9 Tf 50 689 Td (Processors and compilers in a longer italic run) Tj /F1 9 Tf (]: more) Tj ET",
    );
    assert_eq!(texts(&doc).len(), 1, "{:?}", texts(&doc));
    // A bold row of its own above body text is still a heading.
    let doc = page(
        "BT /F2 9 Tf 50 700 Td (Categories and Subject Descriptors) Tj ET \
         BT /F1 9 Tf 50 689 Td (Processors and compilers in a longer run) Tj ET",
    );
    assert_eq!(texts(&doc).len(), 2, "{:?}", texts(&doc));
}

#[test]
fn a_reference_s_rows_hang_under_its_text() {
    // "[1] …" then a row indented under the reference's text: one paragraph per reference.
    let doc = page(
        "BT /F1 9 Tf 308 700 Td ([1] Huber, P. J. 1964. Robust estimation of a location) Tj ET \
         BT /F1 9 Tf 322 689 Td (parameter. Ann. Math. Statist. 35, 73-101.) Tj ET \
         BT /F1 9 Tf 308 678 Td ([2] van der Vaart, A. W. 1998. Asymptotic Statistics.) Tj ET \
         BT /F1 9 Tf 322 667 Td (Cambridge University Press.) Tj ET",
    );
    assert_eq!(texts(&doc).len(), 2, "{:?}", texts(&doc));
}

#[test]
fn a_superscript_touching_a_subscript_stays_on_the_row() {
    // "and x" with a subscript i and a superscript 2 drawn right after it, each in its own text
    // object (Chrome): one row, one paragraph.
    let doc = page(
        "BT /F1 12 Tf 50 700 Td (and x) Tj ET BT /F1 10 Tf 79.4 697 Td (i) Tj ET \
         BT /F1 10 Tf 81.62 705 Td (2) Tj ET BT /F1 12 Tf 87.2 700 Td ( + y) Tj ET",
    );
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.len(), 1, "{:?}", texts(&doc));
    assert_eq!(blocks[0].rows.len(), 1);
}

#[test]
fn rows_around_a_drop_cap_are_one_paragraph() {
    // A floated drop cap three rows high: the rows beside it start right of it, those under it
    // at its left; one paragraph (the letter is its own).
    let doc = page(
        "BT /F1 48 Tf 50 660 Td (T) Tj ET \
         BT /F1 12 Tf 90 690 Td (he committee reviewed the quarterly) Tj ET \
         BT /F1 12 Tf 90 676 Td (figures and found that revenue had) Tj ET \
         BT /F1 12 Tf 90 662 Td (grown steadily, although operating) Tj ET \
         BT /F1 12 Tf 50 648 Td (costs rose faster than expected after) Tj ET \
         BT /F1 12 Tf 50 634 Td (a long discussion of the members.) Tj ET",
    );
    assert_eq!(texts(&doc).len(), 2, "{:?}", texts(&doc));
    // A drop cap on the first row's baseline pushes that row down from the next: still one
    // paragraph, not a paragraph break.
    let doc = page(
        "BT /F1 36 Tf 50 700 Td (T) Tj /F1 12 Tf (ypography is the art and technique) Tj ET \
         BT /F1 12 Tf 50 676 Td (of arranging type to make written) Tj ET \
         BT /F1 12 Tf 50 662 Td (language legible and readable when) Tj ET \
         BT /F1 12 Tf 50 648 Td (displayed on the page.) Tj ET",
    );
    assert_eq!(texts(&doc).len(), 1, "{:?}", texts(&doc));
}
