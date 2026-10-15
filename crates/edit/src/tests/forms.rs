//! Edit text inside Form XObjects and FreeText appearances (`crate::forms`).

use std::sync::Arc;

use pdfcraft_cos::{Document, SaveOptions, write_incremental};

use super::*;

fn stream(dict: &str, content: &str) -> String {
    format!("<< {dict} /Length {} >>\nstream\n{content}\nendstream", content.len())
}

fn pdf(objs: &[String]) -> Document {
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

fn reopen(doc: &Document) -> Document {
    let bytes = write_incremental(doc, &SaveOptions::default()).unwrap();
    hayro_syntax::Pdf::new(bytes.clone()).expect("parses");
    Document::open(Arc::new(bytes)).unwrap()
}

const HELVETICA: &str = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";

fn texts(doc: &Document, page: usize) -> Vec<String> {
    text_lines(doc, page).unwrap().into_iter().map(|l| l.text).collect()
}

/// The XObject `name` in page `page`'s resources (or in `inside`'s, a form object).
fn xobject(doc: &Document, page: usize, inside: Option<ObjRef>, name: &str) -> ObjRef {
    let res = match inside {
        None => {
            let p = &pdfcraft_model::pages(doc)[page];
            doc.dict(p.dict.get(b"Resources").unwrap()).unwrap()
        }
        Some(r) => match &*doc.get(r) {
            Object::Stream(s) => doc.dict(s.dict.get(b"Resources").unwrap()).unwrap(),
            _ => panic!("not a stream"),
        },
    };
    doc.dict(res.get(b"XObject").unwrap()).unwrap().get(name.as_bytes()).unwrap().as_ref().unwrap()
}

fn form_dict(doc: &Document, r: ObjRef) -> Dict {
    match &*doc.get(r) {
        Object::Stream(s) => s.dict.clone(),
        _ => panic!("not a stream"),
    }
}

/// Two pages drawing one header form, with resources both inherit from the page tree.
fn shared_form() -> Document {
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 600 800] /Resources 8 0 R >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 9 0 R >>".into(),
        stream("", "BT /F1 12 Tf 50 700 Td (Body one) Tj ET q 1 0 0 1 0 0 cm /Fm1 Do Q"),
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 600 100] /Resources << /Font << /F1 7 0 R >> >>",
            "BT /F1 10 Tf 50 30 Td (Shared header) Tj ET",
        ),
        HELVETICA.into(),
        "<< /Font << /F1 7 0 R >> /XObject << /Fm1 6 0 R >> >>".into(),
        stream("", "BT /F1 12 Tf 50 700 Td (Body two) Tj ET /Fm1 Do"),
    ])
}

#[test]
fn form_text_is_listed_after_the_page_text_in_page_space() {
    let doc = shared_form();
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Body one", "Shared header"]);
    // The page's own numbering is unchanged.
    assert_eq!(text::text_lines(&doc, 0).unwrap().len(), 1);
    let header = &lines[1];
    assert!((header.baseline()[0] - 50.0).abs() < 1e-6 && (header.baseline()[1] - 30.0).abs() < 1e-6, "{header:?}");
    assert!((header.size - 10.0).abs() < 1e-6);
    // It paints where the page draws the form: `Do` is operator 7 of the page's only stream.
    assert_eq!(header.paint_pos(), (0, 7));
    let blocks = text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[1].lines, [1]);
    assert_eq!(blocks[1].text, "Shared header");
}

#[test]
fn editing_a_shared_form_changes_only_this_page() {
    let mut doc = shared_form();
    let edit = replace_line(&mut doc, 0, 1, "Changed header").unwrap();
    assert_eq!(edit.substituted, None);
    assert_eq!(texts(&doc, 0), ["Body one", "Changed header"]);
    assert_eq!(texts(&doc, 1), ["Body two", "Shared header"]);
    // The original form and the shared resources are untouched; page 1 draws a copy.
    assert!(!doc.is_edited(6) && !doc.is_edited(8) && !doc.is_edited(4));
    assert_ne!(xobject(&doc, 0, None, "Fm1"), ObjRef::new(6, 0));
    assert_eq!(xobject(&doc, 1, None, "Fm1"), ObjRef::new(6, 0));
    let doc = reopen(&doc);
    assert_eq!(texts(&doc, 0), ["Body one", "Changed header"]);
    assert_eq!(texts(&doc, 1), ["Body two", "Shared header"]);
    // Still on its baseline.
    let l = &text_lines(&doc, 0).unwrap()[1];
    assert!((l.baseline()[1] - 30.0).abs() < 1e-6);
}

#[test]
fn the_page_text_is_still_edited_in_the_page() {
    let mut doc = shared_form();
    replace_line(&mut doc, 0, 0, "Body new").unwrap();
    assert_eq!(texts(&doc, 0), ["Body new", "Shared header"]);
    assert_eq!(xobject(&doc, 0, None, "Fm1"), ObjRef::new(6, 0));
}

#[test]
fn a_forms_own_text_changes_nothing() {
    let mut doc = shared_form();
    replace_line(&mut doc, 0, 1, "Shared header").unwrap();
    rewrite_block(&mut doc, 0, 1, Some("Shared header"), &BlockStyle::default()).unwrap();
    assert!(!doc.is_modified());
}

#[test]
fn paragraphs_words_previews_and_layouts_reach_form_text() {
    let mut doc = shared_form();
    let layout = text_edit_layout(&doc, 0, 1, "Shared footer", &BlockStyle::default()).unwrap();
    assert!((layout.source_rect[1] - 30.0).abs() < 5.0, "{layout:?}");
    assert!(layout.draft_rect.is_some());
    let mut preview = doc.clone();
    clear_block(&mut preview, 0, 1).unwrap();
    assert_eq!(texts(&preview, 0), ["Body one"]);
    replace_word(&mut doc, 0, 1, 1, "footer").unwrap();
    assert_eq!(texts(&doc, 0), ["Body one", "Shared footer"]);
    rewrite_block(&mut doc, 0, 1, Some("Page footer"), &BlockStyle::default()).unwrap();
    assert_eq!(texts(&doc, 0), ["Body one", "Page footer"]);
    assert_eq!(texts(&doc, 1), ["Body two", "Shared header"]);
    let missing = replace_line(&mut doc, 0, 2, "x").unwrap_err();
    assert!(missing.to_string().contains("no line 3"), "{missing}");
}

fn nested() -> Document {
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /XObject << /Outer 5 0 R >> >> >>".into(),
        stream("", "q 1 0 0 1 100 200 cm /Outer Do Q"),
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 300 100] /Matrix [2 0 0 2 0 0] /Resources << /XObject << /Inner 6 0 R >> /Font << /F1 7 0 R >> >>",
            "/Inner Do BT /F1 5 Tf 0 40 Td (Outer label) Tj ET",
        ),
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 200 50] /Matrix [1 0 0 1 10 10] /Resources << /Font << /F1 7 0 R >> >>",
            "BT /F1 10 Tf 0 0 Td (Nested words) Tj ET",
        ),
        HELVETICA.into(),
    ])
}

#[test]
fn nested_forms_compose_their_matrices() {
    let doc = nested();
    let lines = text_lines(&doc, 0).unwrap();
    // A form's own lines come before the forms it draws.
    assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Outer label", "Nested words"]);
    let (outer, inner) = (&lines[0], &lines[1]);
    assert!((outer.baseline()[0] - 100.0).abs() < 1e-6 && (outer.baseline()[1] - 280.0).abs() < 1e-6, "{outer:?}");
    // Inner (0,0) → its matrix (10,10) → Outer's ×2 (20,20) → the page's cm (120,220).
    assert!((inner.baseline()[0] - 120.0).abs() < 1e-6 && (inner.baseline()[1] - 220.0).abs() < 1e-6, "{inner:?}");
    assert!((inner.size - 20.0).abs() < 1e-6);
}

#[test]
fn editing_a_nested_form_copies_the_forms_on_the_way() {
    let mut doc = nested();
    let blocks = text_blocks(&doc, 0).unwrap();
    let b = blocks.iter().position(|b| b.text == "Nested words").unwrap();
    rewrite_block(&mut doc, 0, b, Some("Nested change"), &BlockStyle::default()).unwrap();
    let doc = reopen(&doc);
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Outer label", "Nested change"]);
    assert!((lines[1].baseline()[0] - 120.0).abs() < 1e-6 && (lines[1].baseline()[1] - 220.0).abs() < 1e-6);
    let outer = xobject(&doc, 0, None, "Outer");
    assert_ne!(outer, ObjRef::new(5, 0));
    let inner = xobject(&doc, 0, Some(outer), "Inner");
    assert_ne!(inner, ObjRef::new(6, 0));
    // The copies keep their matrices; the originals are as they were.
    let m = form_dict(&doc, inner);
    assert_eq!(doc.resolve(m.get(b"Matrix").unwrap()).as_array().unwrap().len(), 6);
    assert!(!doc.is_edited(5) && !doc.is_edited(6));
}

#[test]
fn a_form_without_resources_uses_the_pages() {
    let mut doc = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /Font << /F1 6 0 R >> /XObject << /Fm 5 0 R >> >> >>"
            .into(),
        stream("", "/Fm Do"),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 600 800]", "BT /F1 12 Tf 72 72 Td (Borrowed font) Tj ET"),
        HELVETICA.into(),
    ]);
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].base_font, "Helvetica");
    replace_line(&mut doc, 0, 0, "Borrowed text").unwrap();
    let doc = reopen(&doc);
    assert_eq!(texts(&doc, 0), ["Borrowed text"]);
    // Nothing new was needed in the resources, so the copy still borrows the page's.
    let copy = xobject(&doc, 0, None, "Fm");
    assert_ne!(copy, ObjRef::new(5, 0));
    assert!(form_dict(&doc, copy).get(b"Resources").is_none());
    assert_eq!(text_lines(&doc, 0).unwrap()[0].base_font, "Helvetica");
}

fn boxed() -> Document {
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /XObject << /Fm 5 0 R >> >> >>".into(),
        stream("", "q 1 0 0 1 100 500 cm /Fm Do Q"),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 80 20] /Resources << /Font << /F1 6 0 R >> >>", "BT /F1 10 Tf 2 5 Td (Short) Tj ET"),
        HELVETICA.into(),
    ])
}

#[test]
fn new_text_past_the_forms_box_grows_the_box() {
    let mut doc = boxed();
    replace_line(&mut doc, 0, 0, "Short text that is much longer than the box").unwrap();
    let doc = reopen(&doc);
    let line = text_lines(&doc, 0).unwrap().remove(0);
    assert_eq!(line.text, "Short text that is much longer than the box");
    let bbox = form_dict(&doc, xobject(&doc, 0, None, "Fm"));
    let b: Vec<f64> = doc.resolve(bbox.get(b"BBox").unwrap()).as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
    // The new line ends past x = 180 on the page (80 in the form); the box holds all of it.
    assert!(line.rect[2] > 180.0, "{line:?}");
    assert!(b[2] + 100.0 >= line.rect[2] && b[0] <= 0.0 && b[1] <= 0.0 && b[3] >= 20.0, "{b:?} {line:?}");
}

#[test]
fn text_inside_the_box_keeps_the_box() {
    let mut doc = boxed();
    replace_line(&mut doc, 0, 0, "Shrt").unwrap();
    let bbox = form_dict(&doc, xobject(&doc, 0, None, "Fm"));
    let b: Vec<f64> = doc.resolve(bbox.get(b"BBox").unwrap()).as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
    assert_eq!(b, [0.0, 0.0, 80.0, 20.0]);
}

#[test]
fn a_form_drawn_twice_on_a_page_changes_only_where_it_was_edited() {
    let mut doc = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /XObject << /Fm 5 0 R >> >> >>".into(),
        stream("", "q 1 0 0 1 0 100 cm /Fm Do Q q 1 0 0 1 0 400 cm /Fm Do Q"),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 600 50] /Resources << /Font << /F1 6 0 R >> >>", "BT /F1 10 Tf 50 10 Td (Twice) Tj ET"),
        HELVETICA.into(),
    ]);
    assert_eq!(texts(&doc, 0), ["Twice", "Twice"]);
    replace_line(&mut doc, 0, 1, "Once").unwrap();
    let doc = reopen(&doc);
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Twice", "Once"]);
    assert!((lines[0].baseline()[1] - 110.0).abs() < 1e-6 && (lines[1].baseline()[1] - 410.0).abs() < 1e-6);
    assert_eq!(xobject(&doc, 0, None, "Fm"), ObjRef::new(5, 0));
}

#[test]
fn a_form_drawing_itself_is_read_once() {
    let mut doc = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /XObject << /Fm 5 0 R >> >> >>".into(),
        stream("", "/Fm Do"),
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 600 800] /Resources << /Font << /F1 6 0 R >> /XObject << /Fm 5 0 R >> >>",
            "BT /F1 10 Tf 50 50 Td (Loop) Tj ET /Fm Do",
        ),
        HELVETICA.into(),
    ]);
    assert_eq!(texts(&doc, 0), ["Loop"]);
    replace_line(&mut doc, 0, 0, "Pool").unwrap();
    assert_eq!(texts(&doc, 0), ["Pool"]);
}

#[test]
fn hostile_forms_never_panic() {
    for (matrix, content) in [
        ("[0 0 0 0 0 0]", "BT /F1 10 Tf (Flat) Tj ET"),
        ("[1e308 0 0 1e308 0 0]", "q 1e308 0 0 1e308 0 0 cm BT /F1 10 Tf (Huge) Tj ET Q"),
        ("[1 0 0]", "BT /F1 10 Tf (Short matrix) Tj ET"),
        ("[1 0 0 1 0 0]", "BT /F1 10 Tf (Unbalanced) Tj Q Q Q /Missing Do"),
    ] {
        let mut doc = pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /XObject << /Fm 5 0 R >> >> >>".into(),
            stream("", "/Fm Do /Fm Do"),
            stream(&format!("/Type /XObject /Subtype /Form /BBox [0 0 1 1] /Matrix {matrix} /Resources << /Font << /F1 6 0 R >> >>"), content),
            HELVETICA.into(),
        ]);
        let lines = text_lines(&doc, 0).unwrap();
        for i in 0..lines.len() {
            let _ = replace_line(&mut doc, 0, i, "Changed");
        }
        let _ = text_blocks(&doc, 0).unwrap();
    }
}

fn free_text() -> Document {
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Annots [5 0 R] /Resources << /Font << /F1 7 0 R >> >> >>".into(),
        stream("", "BT /F1 12 Tf 50 700 Td (Page text) Tj ET"),
        "<< /Type /Annot /Subtype /FreeText /Rect [100 100 300 130] /Contents (Old note here) /RC (<?xml version=\"1.0\"?><body><p>Old note here</p></body>) /DA (/Helv 12 Tf 0 g) /AP << /N 6 0 R >> >>".into(),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 200 30] /Resources << /Font << /Helv 7 0 R >> >>", "BT /Helv 12 Tf 2 10 Td (Old note here) Tj ET"),
        HELVETICA.into(),
    ])
}

#[test]
fn free_text_appearances_are_listed_and_edited_with_their_contents() {
    let mut doc = free_text();
    let lines = text_lines(&doc, 0).unwrap();
    assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Page text", "Old note here"]);
    assert!((lines[1].baseline()[0] - 102.0).abs() < 1e-6 && (lines[1].baseline()[1] - 110.0).abs() < 1e-6, "{:?}", lines[1]);
    // Annotations paint after the page.
    assert_eq!(lines[1].paint_pos(), (usize::MAX, usize::MAX));
    replace_word(&mut doc, 0, 1, 1, "memo").unwrap();
    let doc = reopen(&doc);
    assert_eq!(texts(&doc, 0), ["Page text", "Old memo here"]);
    let annot = doc.dict(&Object::Ref(ObjRef::new(5, 0))).unwrap();
    let text = |k: &[u8]| match &*doc.resolve(annot.get(k).unwrap()) {
        Object::String(s) => s.to_text(),
        _ => panic!("not a string"),
    };
    assert_eq!(text(b"Contents"), "Old memo here");
    assert!(text(b"RC").contains("<p>Old memo here</p>"), "{}", text(b"RC"));
    let ap = doc.dict(annot.get(b"AP").unwrap()).unwrap();
    assert_ne!(ap.get(b"N").unwrap().as_ref(), Some(ObjRef::new(6, 0)));
    let rect: Vec<f64> = doc.resolve(annot.get(b"Rect").unwrap()).as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
    assert_eq!(rect, [100.0, 100.0, 300.0, 130.0]);
}

#[test]
fn a_longer_free_text_grows_the_annotation_with_its_box() {
    let mut doc = free_text();
    replace_line(&mut doc, 0, 1, "A much longer note that runs well past the annotation box").unwrap();
    let doc = reopen(&doc);
    let line = text_lines(&doc, 0).unwrap().remove(1);
    let annot = doc.dict(&Object::Ref(ObjRef::new(5, 0))).unwrap();
    let rect: Vec<f64> = doc.resolve(annot.get(b"Rect").unwrap()).as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
    assert!(rect[2] >= line.rect[2] && rect[2] > 300.0, "{rect:?} {line:?}");
    assert_eq!(rect[0], 100.0);
    // The appearance still maps onto the annotation 1:1, so the text stayed where it was.
    assert!((line.baseline()[0] - 102.0).abs() < 1e-6 && (line.baseline()[1] - 110.0).abs() < 1e-6, "{line:?}");
}

#[test]
fn changed_words_are_found_in_annotation_text() {
    assert_eq!(replace_changed("Old note here", "Old note here", "Old memo here").as_deref(), Some("Old memo here"));
    assert_eq!(replace_changed("Intro.\nOld note here", "Old note here", "Old notes here").as_deref(), Some("Intro.\nOld notes here"));
    // Ambiguous or missing: no guess.
    assert_eq!(replace_changed("note note", "note", "memo"), None);
    assert_eq!(replace_changed("something else", "Old note", "Old memo"), None);
    assert_eq!(replace_changed("x", "", ""), None);
}
