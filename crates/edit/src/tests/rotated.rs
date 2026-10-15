//! Rotated, mirrored and sheared text, and text on pages with `/Rotate`: lines and paragraphs are
//! listed, grouped and edited along their own direction (see `geometry`).

use pdfcraft_content::Matrix;

use super::*;

const PARAGRAPH: &str = "PdfCraft rewraps a turned paragraph along its own lines when the text changes, keeping the font and spacing.";

/// One 600 × 800 page (optionally `/Rotate`d) with Helvetica as /F1.
fn rot_page(content: &str, rotate: i64) -> Document {
    let objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Rotate {rotate} /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>"),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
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

/// Where each line of text starts in user space, read off the content operators (the position
/// the text matrix and CTM give a show operator that follows a positioning operator).
fn show_origins(doc: &Document) -> Vec<(f64, f64)> {
    let (_, ops) = joined_ops(doc);
    let (mut ctm, mut stack) = (Matrix::IDENTITY, Vec::new());
    let (mut tm, mut tlm, mut lead, mut moved) = (Matrix::IDENTITY, Matrix::IDENTITY, 0.0, false);
    let mut out = Vec::new();
    let shift = |x: f64, y: f64, from: &Matrix| Matrix([1.0, 0.0, 0.0, 1.0, x, y]).then(from);
    for op in &ops {
        match op.op.as_slice() {
            b"q" => stack.push(ctm),
            b"Q" => ctm = stack.pop().unwrap_or(ctm),
            b"cm" => ctm = op.nums::<6>().map_or(ctm, |m| Matrix(m).then(&ctm)),
            b"BT" => (tm, tlm, moved) = (Matrix::IDENTITY, Matrix::IDENTITY, true),
            b"TL" => lead = op.num(0).unwrap_or(lead),
            b"Tm" => {
                tlm = Matrix(op.nums::<6>().unwrap());
                (tm, moved) = (tlm, true);
            }
            b"Td" => {
                let [x, y] = op.nums::<2>().unwrap();
                tlm = shift(x, y, &tlm);
                (tm, moved) = (tlm, true);
            }
            b"T*" => {
                tlm = shift(0.0, -lead, &tlm);
                (tm, moved) = (tlm, true);
            }
            b"Tj" | b"TJ" if moved => {
                // A TJ of numbers only moves the text position; it doesn't show anything.
                let shows = op.operands.first().and_then(Object::as_array).is_none_or(|a| a.iter().any(|o| matches!(o, Object::String(_))));
                if shows {
                    out.push(tm.then(&ctm).apply(0.0, 0.0));
                    moved = false;
                }
            }
            _ => {}
        }
    }
    out
}

fn near(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

fn near2(a: (f64, f64), b: (f64, f64)) -> bool {
    near(a.0, b.0, 1e-6) && near(a.1, b.1, 1e-6)
}

/// A line's coordinates (along its baseline, up) of the user-space point `p`, from its origin `o`.
fn along_up(l: &text::TextLine, o: (f64, f64), p: (f64, f64)) -> (f64, f64) {
    let (dx, dy) = (p.0 - o.0, p.1 - o.1);
    let (a, u) = (l.advance_axis, l.up_axis);
    let det = a[0] * u[1] - a[1] * u[0];
    ((dx * u[1] - dy * u[0]) / det, (a[0] * dy - a[1] * dx) / det)
}

/// The corners of the line's frame-aligned box in user space, from its starting point `o`.
fn corners(l: &text::TextLine, o: (f64, f64), descent: f64, ascent: f64) -> [(f64, f64); 4] {
    let at = |s: f64, t: f64| (o.0 + l.advance_axis[0] * s + l.up_axis[0] * t, o.1 + l.advance_axis[1] * s + l.up_axis[1] * t);
    [at(0.0, descent), at(l.length, descent), at(0.0, ascent), at(l.length, ascent)]
}

fn encloses(rect: [f64; 4], pts: &[(f64, f64)]) -> bool {
    pts.iter().all(|p| p.0 >= rect[0] - 0.01 && p.0 <= rect[2] + 0.01 && p.1 >= rect[1] - 0.01 && p.1 <= rect[3] + 0.01)
}

#[test]
fn a_rotated_page_lists_and_edits_text_exactly_like_an_unrotated_one() {
    let content = "BT /F1 12 Tf 72 700 Td (Hello) Tj ET";
    for rotate in [0, 90, 180, 270] {
        let mut doc = rot_page(content, rotate);
        let lines = text::text_lines(&doc, 0).unwrap();
        assert_eq!(lines.len(), 1);
        // User-space maths: the text is upright in user space whatever /Rotate shows.
        assert_eq!((lines[0].angle, lines[0].advance_axis, lines[0].up_axis), (0.0, [1.0, 0.0], [0.0, 1.0]));
        assert!(near(lines[0].rect[0], 72.0, 0.01) && near(lines[0].length, lines[0].rect[2] - lines[0].rect[0], 1e-9), "{rotate}");
        // A single line grows to the right, up to the page edge less 36: ~ (600 - 36 - 72) wide.
        text::rewrite_block(&mut doc, 0, 0, Some(PARAGRAPH), &BlockStyle::default()).unwrap();
        let lines = text::text_lines(&reopen(&doc), 0).unwrap();
        assert!(lines.len() >= 2, "wrapped: {}", lines.len());
        let widest = lines.iter().map(|l| l.length).fold(0.0, f64::max);
        assert!(widest <= 600.0 - 36.0 - 72.0 + 0.5 && widest > 300.0, "rotate {rotate}: widest {widest}");
        assert!(lines.iter().all(|l| near(l.rect[0], 72.0, 0.01)));
    }
}

#[test]
fn a_line_turned_90_degrees_is_listed_along_its_direction_and_edited_on_its_baseline() {
    let mut doc = rot_page("BT /F1 12 Tf 0 1 -1 0 100 100 Tm (Rotated text) Tj ET", 0);
    let lines = text::text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 1);
    let l = &lines[0];
    assert!(near(l.angle, 90.0, 1e-9), "{}", l.angle);
    assert!(near(l.advance_axis[0], 0.0, 1e-9) && near(l.advance_axis[1], 1.0, 1e-9) && near(l.up_axis[0], -1.0, 1e-9));
    // Reading upwards from (100, 100): the box is `length` tall and `height` wide on the page.
    assert!(near(l.rect[1], 100.0, 1e-6) && near(l.rect[3], 100.0 + l.length, 1e-6), "{:?} {}", l.rect, l.length);
    assert!(near(l.rect[2] - l.rect[0], l.height, 1e-6) && l.rect[0] < 100.0 && l.rect[2] > 100.0);
    assert!(encloses(l.rect, &corners(l, (100.0, 100.0), -0.2 * 12.0, 0.9 * 12.0)));
    let before = show_origins(&doc);
    assert_eq!(before, [(100.0, 100.0)]);
    let old_length = l.length;
    text::replace_line(&mut doc, 0, 0, "A much longer replacement line").unwrap();
    let doc = reopen(&doc);
    assert!(near2(show_origins(&doc)[0], before[0]), "{:?}", show_origins(&doc));
    let lines = text::text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].text, "A much longer replacement line");
    // Longer along the page's y axis, not wider: the baseline and the line's height are kept.
    assert!(lines[0].length > old_length * 1.5 && near(lines[0].height, l.height, 1e-6));
    assert!(near(lines[0].rect[1], 100.0, 1e-6) && near(lines[0].rect[0], l.rect[0], 1e-6));
}

#[test]
fn a_line_at_30_degrees_has_a_frame_box_inside_its_bounding_rect() {
    let (c, s) = (30f64.to_radians().cos(), 30f64.to_radians().sin());
    let mut doc = rot_page(&format!("BT /F1 12 Tf {c} {s} {} {c} 100 100 Tm (Diagonal stamp) Tj ET", -s), 0);
    let lines = text::text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 1);
    let l = &lines[0];
    assert!(near(l.angle, 30.0, 1e-9));
    let end = (100.0 + c * l.length, 100.0 + s * l.length);
    assert!(encloses(l.rect, &[(100.0, 100.0), end]));
    assert!(encloses(l.rect, &corners(l, (100.0, 100.0), -0.2 * 12.0, 0.9 * 12.0)));
    // The bounding box is bigger than the text's own box.
    assert!((l.rect[2] - l.rect[0]) * (l.rect[3] - l.rect[1]) > l.length * l.height * 1.5);
    let width = pdfcraft_fonts::pdf::standard_text_width("Helvetica", "Diagonal stamp", 12.0);
    assert!(near(l.length, width, 0.5), "{} vs {width}", l.length);
    let before = show_origins(&doc);
    text::replace_line(&mut doc, 0, 0, "Shorter").unwrap();
    let doc = reopen(&doc);
    assert!(near2(show_origins(&doc)[0], before[0]));
    let lines = text::text_lines(&doc, 0).unwrap();
    assert!(near(lines[0].angle, 30.0, 1e-9) && lines[0].text == "Shorter" && lines[0].length < l.length);
}

const THIRTY: &str =
    "BT /F1 12 Tf 14 TL 0.8660254 0.5 -0.5 0.8660254 200 100 Tm (The quick brown fox) Tj T* (jumps over the) Tj T* (lazy dog.) Tj ET";

#[test]
fn a_paragraph_at_30_degrees_is_one_block_with_its_lines_in_order() {
    let doc = rot_page(THIRTY, 0);
    let lines = text::text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 3);
    let blocks = text::text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.len(), 1, "{blocks:?}");
    assert_eq!(blocks[0].lines, [0, 1, 2]);
    assert_eq!(blocks[0].text, "The quick brown fox jumps over the lazy dog.");
    assert!(near(blocks[0].angle, 30.0, 1e-4));
    // Each line starts one leading further along -up: (14 sin 30, -14 cos 30) = (7, -12.12).
    let o = show_origins(&doc);
    assert!(near(o[1].0 - o[0].0, 7.0, 1e-6) && near(o[1].1 - o[0].1, -14.0 * 0.8660254, 1e-6), "{o:?}");
    // A neighbouring line's rectangle overlaps this one's bounding box heavily, but replacing a
    // line leaves its neighbours alone.
    let mut doc = doc;
    text::replace_line(&mut doc, 0, 1, "leaps").unwrap();
    let texts: Vec<String> = text::text_lines(&reopen(&doc), 0).unwrap().into_iter().map(|l| l.text).collect();
    assert_eq!(texts, ["The quick brown fox", "leaps", "lazy dog."]);
}

#[test]
fn a_rewritten_paragraph_at_30_degrees_rewraps_along_its_own_direction() {
    let mut doc = rot_page(THIRTY, 0);
    let width = text::text_lines(&doc, 0).unwrap().iter().map(|l| l.length).fold(0.0, f64::max);
    let first = show_origins(&doc)[0];
    text::replace_block(&mut doc, 0, 0, PARAGRAPH).unwrap();
    let doc = reopen(&doc);
    let lines = text::text_lines(&doc, 0).unwrap();
    let blocks = text::text_blocks(&doc, 0).unwrap();
    assert_eq!((blocks.len(), blocks[0].text.as_str()), (1, PARAGRAPH));
    assert!(lines.len() > 3, "{}", lines.len());
    // Every line fits the old width along its own direction, and lines share the left edge and
    // step down by the 14 pt leading along the up vector.
    let origins = show_origins(&doc);
    assert_eq!(origins.len(), lines.len());
    assert!(near2(origins[0], first));
    for (i, (l, o)) in lines.iter().zip(&origins).enumerate() {
        assert!(l.length <= width + 1.0, "line {i} is {} long, {width} allowed", l.length);
        assert!(near(l.angle, 30.0, 1e-5));
        let (along, up) = along_up(&lines[0], first, *o);
        assert!(near(along, 0.0, 1e-6) && near(up, -14.0 * i as f64, 1e-6), "line {i}: {along} {up}");
    }
    // The same paragraph upright wraps into the same lines.
    let mut upright = rot_page("BT /F1 12 Tf 14 TL 1 0 0 1 200 100 Tm (The quick brown fox) Tj T* (jumps over the) Tj T* (lazy dog.) Tj ET", 0);
    text::replace_block(&mut upright, 0, 0, PARAGRAPH).unwrap();
    let upright: Vec<String> = text::text_lines(&upright, 0).unwrap().into_iter().map(|l| l.text).collect();
    assert_eq!(lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>(), upright);
}

#[test]
fn a_paragraph_turned_90_degrees_grows_and_aligns_along_the_page_height() {
    // One line reading upwards grows along +y up to the page edge less 36 (800 - 36 - 100).
    let mut doc = rot_page("BT /F1 12 Tf 0 1 -1 0 300 100 Tm (Short) Tj ET", 0);
    text::rewrite_block(&mut doc, 0, 0, Some(PARAGRAPH), &BlockStyle::default()).unwrap();
    let lines = text::text_lines(&reopen(&doc), 0).unwrap();
    let widest = lines.iter().map(|l| l.length).fold(0.0, f64::max);
    // (Along x it would stop at 600 - 36 - 300 = 264.)
    assert!(widest <= 800.0 - 36.0 - 100.0 + 0.5 && widest > 400.0, "{} {widest}", lines.len());
    // Right alignment pushes a short line to the far end of the width, along y.
    let mut doc = rot_page("BT /F1 12 Tf 14 TL 0 1 -1 0 300 100 Tm (The quick brown fox) Tj T* (jumps) Tj ET", 0);
    let width = text::text_lines(&doc, 0).unwrap()[0].length;
    let style = BlockStyle { align: Some(Align::Right), ..BlockStyle::default() };
    text::rewrite_block(&mut doc, 0, 0, Some("The quick brown fox jumps"), &style).unwrap();
    let doc = reopen(&doc);
    let lines = text::text_lines(&doc, 0).unwrap();
    for l in &lines {
        // Right edges coincide on the page: the same y.
        assert!(near(l.rect[3], 100.0 + width, 0.5), "{:?} vs {width}", l.rect);
    }
}

#[test]
fn a_mirrored_line_keeps_its_matrix_and_its_place() {
    let mut doc = rot_page("BT /F1 12 Tf -1 0 0 1 300 100 Tm (Mirror) Tj ET", 0);
    let lines = text::text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 1);
    let l = &lines[0];
    assert!(near(l.angle, 180.0, 1e-9) && l.advance_axis == [-1.0, 0.0] && l.up_axis == [0.0, 1.0]);
    assert!(!l.upright());
    // It runs left from x = 300.
    assert!(near(l.rect[2], 300.0, 1e-6) && near(l.rect[0], 300.0 - l.length, 1e-6));
    text::replace_line(&mut doc, 0, 0, "Mirrored again").unwrap();
    let doc = reopen(&doc);
    let (joined, _) = joined_ops(&doc);
    assert!(joined.contains("-1 0 0 1 300 100 Tm"), "the matrix is kept as it is: {joined}");
    assert!(near2(show_origins(&doc)[0], (300.0, 100.0)));
    let lines = text::text_lines(&doc, 0).unwrap();
    assert!(near(lines[0].rect[2], 300.0, 1e-6) && lines[0].text == "Mirrored again" && lines[0].length > l.length);
    // Flipped vertically (y down), the lines of a mirrored paragraph still group in text order.
    let doc = rot_page("BT /F1 12 Tf 14 TL 1 0 0 -1 100 500 Tm (Upside one) Tj T* (Upside two) Tj ET", 0);
    let blocks = text::text_blocks(&doc, 0).unwrap();
    assert_eq!((blocks.len(), blocks[0].lines.clone()), (1, vec![0, 1]));
    let lines = text::text_lines(&doc, 0).unwrap();
    assert_eq!(lines[0].up_axis, [0.0, -1.0]);
}

#[test]
fn a_skewed_paragraph_groups_and_rewrites_in_text_space() {
    // A strong shear: each line starts 14 further to the side in user space, yet the lines are
    // left-aligned in the text's own space.
    let content = "BT /F1 12 Tf 14 TL 1 0 1 1 100 400 Tm (Slanted first line) Tj T* (second line) Tj ET";
    let mut doc = rot_page(content, 0);
    let lines = text::text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!((lines[0].angle, lines[0].advance_axis), (0.0, [1.0, 0.0]));
    assert!(near(lines[0].up_axis[0], 0.5f64.sqrt(), 1e-9) && !lines[0].upright());
    let blocks = text::text_blocks(&doc, 0).unwrap();
    assert_eq!((blocks.len(), blocks[0].lines.clone()), (1, vec![0, 1]));
    text::replace_block(&mut doc, 0, 0, "Slanted lines are rewrapped in text space, never straightened out.").unwrap();
    let doc = reopen(&doc);
    let (joined, _) = joined_ops(&doc);
    assert!(joined.contains("1 0 1 1 100 400 Tm"), "{joined}");
    let origins = show_origins(&doc);
    assert!(origins.len() >= 3, "{origins:?}");
    for (i, o) in origins.iter().enumerate() {
        // Line i is i × the leading down text space's y: (-14 i, -14 i) in user space.
        assert!(near(o.0, 100.0 - 14.0 * i as f64, 1e-6) && near(o.1, 400.0 - 14.0 * i as f64, 1e-6), "{i}: {o:?}");
    }
    assert_eq!(text::text_blocks(&doc, 0).unwrap().len(), 1);
}

#[test]
fn a_right_to_left_line_keeps_its_right_edge_along_a_turned_baseline() {
    pdfcraft_fonts::faces::override_on_this_thread(None);
    // Hebrew "אבג דא" in display order, one run, turned 90° and reading upwards from y = 400.
    let mut doc = mapped_page("BT /F3 10 Tf 0 1 -1 0 300 400 Tm (ad cba) Tj ET", ['א', 'ב', 'ג', 'ד']);
    let lines = text::text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].rtl && lines[0].text == "אבג דא" && near(lines[0].angle, 90.0, 1e-9));
    let end = lines[0].rect[3];
    assert!(near(end, 400.0 + 6.0 * 6.0, 1e-6), "six glyphs of 6 pt: {end}");
    text::replace_line(&mut doc, 0, 0, "בג דא").unwrap();
    let doc = reopen(&doc);
    let (joined, ops) = joined_ops(&doc);
    assert!(ops.iter().any(|o| o.is("TJ") && o.operands.first().and_then(|a| a.as_array()).is_some_and(|a| a.len() == 1)), "{joined}");
    let lines = text::text_lines(&doc, 0).unwrap();
    assert_eq!((lines.len(), lines[0].text.as_str()), (1, "בג דא"));
    // Shorter along y, ending where it did (not where its start is).
    assert!(lines[0].length < 36.0 && near(lines[0].rect[3], end, 0.5), "{:?} vs {end}", lines[0].rect);
}

#[test]
fn upright_text_geometry_is_the_page_axes() {
    let doc = rot_page("BT /F1 12 Tf 72 700 Td (Hello) Tj 0 -20 Td (Second line) Tj ET", 0);
    let lines = text::text_lines(&doc, 0).unwrap();
    for l in &lines {
        assert_eq!((l.angle, l.advance_axis, l.up_axis), (0.0, [1.0, 0.0], [0.0, 1.0]));
        assert!(near(l.length, l.rect[2] - l.rect[0], 1e-9) && near(l.height, l.rect[3] - l.rect[1], 1e-9));
        assert!(l.upright());
    }
}
