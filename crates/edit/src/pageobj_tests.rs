//! Vector paths, inline images, arranging and per-object moves (M7 objects).

use std::sync::Arc;

use pdfcraft_cos::{Document, SaveOptions, write_incremental};

use crate::arrange::{Arrange, arrange_objects};
use crate::objects::{ObjectKind, ObjectTarget, editable_objects, move_objects, move_objects_each};
use crate::pageobj::{PathChange, PathStyle, edit_path, edit_paths, path_objects};

fn page_with(content: &str) -> Document {
    page_with_streams(&[content])
}

fn page_with_streams(content: &[&str]) -> Document {
    let mut objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents [{}] /Resources << /Font << /F1 4 0 R >> /XObject << /Im0 5 0 R >> /ExtGState << /GS1 << /ca 0.5 >> >> >> >>",
            (0..content.len()).map(|i| format!("{} 0 R", 6 + i)).collect::<Vec<_>>().join(" ")
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /XObject /Subtype /Image /Width 4 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 8 >>\nstream\n\u{0}\u{0}\u{0}\u{0}\u{0}\u{0}\u{0}\u{0}\nendstream".into(),
    ];
    for c in content {
        objs.push(format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len()));
    }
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

fn content(doc: &Document) -> String {
    let p = pdfcraft_model::pages(doc).swap_remove(0);
    let list = match p.dict.get(b"Contents").map(|c| (c.clone(), doc.resolve(c))) {
        Some((_, resolved)) if matches!(&*resolved, pdfcraft_cos::Object::Array(_)) => resolved.as_array().cloned().unwrap_or_default(),
        Some((one, _)) => vec![one],
        None => Vec::new(),
    };
    list.iter()
        .map(|o| match &*doc.resolve(o) {
            pdfcraft_cos::Object::Stream(s) => String::from_utf8_lossy(&s.decoded().unwrap()).into_owned(),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn close(a: [f64; 4], b: [f64; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6)
}

const SHAPES: &str = "1 0 0 rg 100 100 200 100 re f\n0 0 1 rg 150 150 200 100 re f\nq 2 0 0 2 0 0 cm 0 1 0 rg 200 200 50 50 re f Q\n0 0 0 RG 4 w 50 600 m 300 600 l S\nBT /F1 12 Tf 72 700 Td (Caption) Tj ET";

fn colours(doc: &Document) -> Vec<(Option<[f64; 3]>, [f64; 4])> {
    path_objects(doc, 0).unwrap().into_iter().map(|p| (p.fill, p.rect)).collect()
}

#[test]
fn paths_are_listed_with_colours_widths_and_bounds() {
    let doc = page_with(SHAPES);
    let paths = path_objects(&doc, 0).unwrap();
    assert_eq!(paths.len(), 4);
    assert!(close(paths[0].rect, [100.0, 100.0, 300.0, 200.0]));
    assert_eq!(paths[0].fill, Some([1.0, 0.0, 0.0]));
    assert!(paths[0].filled && !paths[0].stroked);
    assert_eq!(paths[1].fill, Some([0.0, 0.0, 1.0]));
    // Drawn under a 2x matrix.
    assert!(close(paths[2].rect, [400.0, 400.0, 500.0, 500.0]), "{:?}", paths[2].rect);
    assert_eq!(paths[2].fill, Some([0.0, 1.0, 0.0]));
    // A 4 pt line is 2 pt thicker than its path on both sides.
    assert!(paths[3].stroked && !paths[3].filled);
    assert_eq!(paths[3].line_width, 4.0);
    assert!(close(paths[3].rect, [48.0, 598.0, 302.0, 602.0]), "{:?}", paths[3].rect);
    assert_eq!(paths[3].stroke, Some([0.0; 3]));
    // Hit testing: inside a fill, on a line within its width, and in empty space.
    assert!(paths[0].contains([150.0, 120.0], 1.0));
    assert!(!paths[0].contains([20.0, 20.0], 1.0));
    assert!(paths[3].contains([100.0, 601.0], 0.5));
    assert!(!paths[3].contains([100.0, 640.0], 0.5));
}

#[test]
fn a_shape_moves_scales_and_deletes_without_touching_anything_else() {
    let mut doc = page_with(SHAPES);
    let before = colours(&doc);
    edit_path(&mut doc, 0, 1, &PathChange::Transform([1.0, 0.0, 0.0, 1.0, 50.0, -30.0])).unwrap();
    let doc = reopen(&doc);
    let after = colours(&doc);
    assert!(close(after[1].1, [200.0, 120.0, 400.0, 220.0]), "{:?}", after[1].1);
    for i in [0, 2, 3] {
        assert_eq!(after[i], before[i]);
    }
    assert!(content(&doc).contains("(Caption) Tj"), "text untouched");
    // A shape under a scaling matrix: the move is in page space, not the matrix's.
    let mut doc = doc;
    edit_path(&mut doc, 0, 2, &PathChange::Transform([1.0, 0.0, 0.0, 1.0, 10.0, 0.0])).unwrap();
    assert!(close(colours(&doc)[2].1, [410.0, 400.0, 510.0, 500.0]));
    // Resize about the corner: scale by 2 around (400, 400).
    edit_path(&mut doc, 0, 0, &PathChange::Transform([2.0, 0.0, 0.0, 2.0, -100.0, -100.0])).unwrap();
    assert!(close(colours(&doc)[0].1, [100.0, 100.0, 500.0, 300.0]), "{:?}", colours(&doc)[0].1);
    edit_path(&mut doc, 0, 3, &PathChange::Delete).unwrap();
    assert_eq!(path_objects(&doc, 0).unwrap().len(), 3);
    assert!(edit_path(&mut doc, 0, 9, &PathChange::Delete).is_err());
    assert!(edit_path(&mut doc, 0, 0, &PathChange::Transform([f64::NAN, 0.0, 0.0, 1.0, 0.0, 0.0])).is_err());
}

#[test]
fn recolouring_changes_fill_stroke_and_width_through_the_paint_operator() {
    let mut doc = page_with(SHAPES);
    edit_path(&mut doc, 0, 0, &PathChange::Style(PathStyle { fill: Some(Some([0.0, 0.5, 0.0])), ..PathStyle::default() })).unwrap();
    let p = &path_objects(&doc, 0).unwrap()[0];
    assert_eq!(p.fill, Some([0.0, 0.5, 0.0]));
    assert_eq!(path_objects(&doc, 0).unwrap()[1].fill, Some([0.0, 0.0, 1.0]), "the colour stays inside the shape's own q ... Q");
    // Add an outline to a fill-only shape: it becomes fill and stroke.
    edit_path(&mut doc, 0, 0, &PathChange::Style(PathStyle { stroke: Some(Some([1.0, 0.0, 1.0])), line_width: Some(3.0), ..PathStyle::default() }))
        .unwrap();
    let p = &path_objects(&doc, 0).unwrap()[0];
    assert!(p.filled && p.stroked);
    assert_eq!((p.stroke, p.line_width), (Some([1.0, 0.0, 1.0]), 3.0));
    assert!(close(p.rect, [98.5, 98.5, 301.5, 201.5]), "{:?}", p.rect);
    // Remove the fill; remove the outline of the line: nothing left, which is refused.
    edit_path(&mut doc, 0, 0, &PathChange::Style(PathStyle { fill: Some(None), ..PathStyle::default() })).unwrap();
    assert!(!path_objects(&doc, 0).unwrap()[0].filled);
    assert!(edit_path(&mut doc, 0, 3, &PathChange::Style(PathStyle { stroke: Some(None), ..PathStyle::default() })).is_err());
    assert!(edit_path(&mut doc, 0, 3, &PathChange::Style(PathStyle { line_width: Some(-1.0), ..PathStyle::default() })).is_err());
    // Even-odd fills stay even-odd.
    let mut eo = page_with("1 0 0 rg 0 0 100 100 re 25 25 50 50 re f*");
    edit_path(&mut eo, 0, 0, &PathChange::Style(PathStyle { stroke: Some(Some([0.0; 3])), ..PathStyle::default() })).unwrap();
    assert!(content(&eo).contains("B*"), "{}", content(&eo));
}

#[test]
fn a_shape_in_its_own_group_moves_with_its_clip() {
    let mut doc = page_with("q 100 100 100 100 re W n 1 0 0 rg 0 0 400 400 re f Q 0 0 1 rg 300 300 50 50 re f");
    let paths = path_objects(&doc, 0).unwrap();
    assert!(close(paths[0].visible_rect, [100.0, 100.0, 200.0, 200.0]));
    edit_path(&mut doc, 0, 0, &PathChange::Transform([1.0, 0.0, 0.0, 1.0, 20.0, 0.0])).unwrap();
    let moved = &path_objects(&doc, 0).unwrap()[0];
    assert!(close(moved.visible_rect, [120.0, 100.0, 220.0, 200.0]), "{:?}", moved.visible_rect);
    // A shape that also clips what follows can be deleted (the clip stays) but not recoloured.
    let mut clipper = page_with("0 0 100 100 re W f 1 0 0 rg 50 50 200 200 re f");
    assert!(edit_path(&mut clipper, 0, 0, &PathChange::Style(PathStyle { fill: Some(Some([0.0; 3])), ..PathStyle::default() })).is_err());
    assert!(edit_path(&mut clipper, 0, 0, &PathChange::Transform([1.0, 0.0, 0.0, 1.0, 1.0, 0.0])).is_err());
    edit_path(&mut clipper, 0, 0, &PathChange::Delete).unwrap();
    assert!(
        content(&clipper).contains(
            "
n
"
        ),
        "{}",
        content(&clipper)
    );
    let rest = path_objects(&clipper, 0).unwrap();
    assert_eq!(rest.len(), 1);
    assert!(close(rest[0].visible_rect, [50.0, 50.0, 100.0, 100.0]), "the deleted shape's clip still applies: {:?}", rest[0].visible_rect);
}

#[test]
fn inline_images_are_objects_that_move_and_delete() {
    let mut doc = page_with("q 100 0 0 50 200 300 cm BI /W 2 /H 1 /CS /G /BPC 8 ID \u{1}\u{2} EI Q 1 0 0 rg 10 10 20 20 re f");
    let paths = path_objects(&doc, 0).unwrap();
    assert_eq!(paths.len(), 2);
    assert!(paths[0].inline_image);
    assert!(close(paths[0].rect, [200.0, 300.0, 300.0, 350.0]), "{:?}", paths[0].rect);
    assert!(edit_path(&mut doc, 0, 0, &PathChange::Style(PathStyle { fill: Some(None), ..PathStyle::default() })).is_err());
    edit_path(&mut doc, 0, 0, &PathChange::Transform([1.0, 0.0, 0.0, 1.0, 0.0, -100.0])).unwrap();
    assert!(close(path_objects(&doc, 0).unwrap()[0].rect, [200.0, 200.0, 300.0, 250.0]));
    edit_path(&mut doc, 0, 0, &PathChange::Delete).unwrap();
    assert_eq!(path_objects(&doc, 0).unwrap().len(), 1);
}

#[test]
fn mixed_selection_includes_shapes_and_moves_them_with_the_rest() {
    let mut doc = page_with(&format!("{SHAPES}\nq 100 0 0 50 400 600 cm /Im0 Do Q"));
    let objects = editable_objects(&doc, 0).unwrap();
    let kinds: Vec<_> = objects.iter().map(|o| o.target.kind).collect();
    assert_eq!(kinds.iter().filter(|k| **k == ObjectKind::Path).count(), 4);
    let shape = objects.iter().find(|o| o.target.kind == ObjectKind::Path && o.content_type == "path").unwrap().target;
    let image = objects.iter().find(|o| o.target.kind == ObjectKind::Image).unwrap().target;
    move_objects(&mut doc, 0, &[shape, image], [10.0, 20.0]).unwrap();
    assert!(close(colours(&doc)[0].1, [110.0, 120.0, 310.0, 220.0]));
    assert!(close(crate::images::page_images(&doc, 0).unwrap()[0].rect, [410.0, 620.0, 510.0, 670.0]));
    // A different offset for each object (align / distribute).
    let moves = [(shape, [5.0, 0.0]), (image, [0.0, -20.0])];
    move_objects_each(&mut doc, 0, &moves).unwrap();
    assert!(close(colours(&doc)[0].1, [115.0, 120.0, 315.0, 220.0]));
    assert!(close(crate::images::page_images(&doc, 0).unwrap()[0].rect, [410.0, 600.0, 510.0, 650.0]));
    let before = content(&doc);
    assert!(move_objects_each(&mut doc, 0, &[(shape, [0.0, 0.0])]).is_err(), "nothing to do is reported");
    assert!(move_objects_each(&mut doc, 0, &[(shape, [f64::NAN, 0.0])]).is_err());
    assert_eq!(content(&doc), before, "a refusal changes nothing");
}

fn shape(index: usize) -> ObjectTarget {
    ObjectTarget { kind: ObjectKind::Path, index }
}

#[test]
fn arranging_reorders_objects_and_keeps_every_one_looking_the_same() {
    let doc = page_with(SHAPES);
    let before = colours(&doc);
    let looks = |doc: &Document| {
        let mut v = colours(doc);
        v.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
        v
    };
    let mut sorted_before = before.clone();
    sorted_before.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    // To front: the red rectangle goes above the line and the caption; it keeps its red.
    let mut front = doc.clone();
    arrange_objects(&mut front, 0, &[shape(0)], Arrange::Front).unwrap();
    let front = reopen(&front);
    assert_eq!(colours(&front)[3], before[0], "{:?}", colours(&front));
    assert_eq!(colours(&front)[0], before[1]);
    assert_eq!(looks(&front), sorted_before);
    assert!(content(&front).contains("(Caption) Tj"));
    // The caption now comes before the red rectangle in the stream.
    let c = content(&front);
    assert!(c.find("Caption").unwrap() < c.rfind("100 100 200 100 re").unwrap(), "{c}");
    // To back: the line goes under everything and keeps its colour, width and place.
    let mut back = doc.clone();
    arrange_objects(&mut back, 0, &[shape(3)], Arrange::Back).unwrap();
    let back = reopen(&back);
    assert_eq!(colours(&back)[0], before[3]);
    let line = &path_objects(&back, 0).unwrap()[0];
    assert_eq!((line.stroke, line.line_width), (Some([0.0; 3]), 4.0));
    assert_eq!(looks(&back), sorted_before);
    // One step forward / backward.
    let mut forward = doc.clone();
    arrange_objects(&mut forward, 0, &[shape(0)], Arrange::Forward).unwrap();
    assert_eq!(colours(&forward)[1], before[0]);
    assert_eq!(colours(&forward)[0], before[1]);
    arrange_objects(&mut forward, 0, &[shape(1)], Arrange::Backward).unwrap();
    assert_eq!(colours(&forward), before);
    // A shape inside a scaled group (the green one, under `2 0 0 2 cm`) keeps its page position.
    let mut green = doc.clone();
    arrange_objects(&mut green, 0, &[shape(2)], Arrange::Back).unwrap();
    assert_eq!(colours(&green)[0], before[2]);
    assert_eq!(looks(&green), sorted_before);
    // Several at once keep their relative order.
    let mut many = doc.clone();
    arrange_objects(&mut many, 0, &[shape(0), shape(1)], Arrange::Front).unwrap();
    assert_eq!(colours(&many)[2], before[0]);
    assert_eq!(colours(&many)[3], before[1]);
    // Already there.
    let mut top = doc.clone();
    let mut lone = page_with("1 0 0 rg 0 0 10 10 re f");
    assert!(arrange_objects(&mut lone, 0, &[shape(0)], Arrange::Front).is_err());
    assert!(arrange_objects(&mut top, 0, &[shape(0)], Arrange::Back).is_err());
    assert!(arrange_objects(&mut top, 0, &[ObjectTarget { kind: ObjectKind::Text, index: 0 }], Arrange::Front).is_err());
    assert!(arrange_objects(&mut top, 0, &[], Arrange::Front).is_err());
}

#[test]
fn arranging_restores_transparency_line_style_and_images() {
    let content = "/GS1 gs 1 0 0 rg 0 0 100 100 re f\n0 1 0 rg 50 50 100 100 re f\nq 100 0 0 50 400 600 cm /Im0 Do Q\n2 J [3 1] 0 d 0 0 1 RG 60 w 10 700 m 500 700 l S";
    let mut doc = page_with(content);
    let before = colours(&doc);
    // The first shape is half transparent through the page state; moved to the front it must
    // stay so, and the shapes it passes must not become so.
    arrange_objects(&mut doc, 0, &[shape(0)], Arrange::Front).unwrap();
    let c = content_text(&doc);
    assert!(c.contains("PCGsReset") || c.contains("/GS1 gs"), "{c}");
    let after = colours(&doc);
    assert_eq!(after[2], before[0]);
    // The stroked line keeps its dash, cap and width after it is sent to the back.
    arrange_objects(&mut doc, 0, &[shape(1)], Arrange::Back).unwrap();
    let c = content_text(&doc);
    assert!(c.contains("[3 1] 0 d") && c.contains("60 w") && c.contains("2 J"), "{c}");
    // An image is arranged too, with its crop group.
    let mut pic = page_with("q 100 100 50 50 re W n 100 0 0 50 100 100 cm /Im0 Do Q 1 0 0 rg 90 90 80 80 re f");
    let images = crate::images::page_images(&pic, 0).unwrap();
    assert_eq!(images.len(), 1);
    arrange_objects(&mut pic, 0, &[ObjectTarget { kind: ObjectKind::Image, index: 0 }], Arrange::Front).unwrap();
    let moved = crate::images::page_images(&pic, 0).unwrap();
    assert_eq!(moved[0].visible_rect, images[0].visible_rect, "the crop travelled with the image");
    let c = content_text(&pic);
    assert!(c.find("90 90 80 80 re").unwrap() < c.find("/Im0 Do").unwrap(), "{c}");
    // And back down again.
    arrange_objects(&mut pic, 0, &[ObjectTarget { kind: ObjectKind::Image, index: 0 }], Arrange::Back).unwrap();
    assert_eq!(crate::images::page_images(&pic, 0).unwrap()[0].visible_rect, images[0].visible_rect);
}

fn content_text(doc: &Document) -> String {
    content(doc)
}

#[test]
fn arranging_stays_out_of_clipping_groups_it_cannot_leave_or_enter() {
    // Two shapes in a clipped group and one outside it: the outsider can still go below both
    // (before the group), and one inside can be reordered within.
    let c = "q 0 0 300 300 re W n 1 0 0 rg 10 10 100 100 re f 0 1 0 rg 20 20 100 100 re f Q 0 0 1 rg 400 400 100 100 re f";
    let mut doc = page_with(c);
    let before = colours(&doc);
    arrange_objects(&mut doc, 0, &[shape(2)], Arrange::Back).unwrap();
    assert_eq!(colours(&doc)[0], before[2]);
    assert_eq!(colours(&doc)[1], before[0]);
    // Inside the group, the red one goes forward over the green one; the clip still applies.
    let mut doc = page_with(c);
    arrange_objects(&mut doc, 0, &[shape(0)], Arrange::Forward).unwrap();
    assert_eq!(colours(&doc)[1], before[0]);
    // Forward for the green one, over the outsider, is a different group: the destination
    // needs the clip, so it is refused or placed after the group, never inside the wrong clip.
    let mut doc = page_with(c);
    arrange_objects(&mut doc, 0, &[shape(1)], Arrange::Front).unwrap();
    let paths = path_objects(&doc, 0).unwrap();
    assert_eq!(paths.last().unwrap().fill, Some([0.0, 1.0, 0.0]));
    assert!(close(paths.last().unwrap().visible_rect, [20.0, 20.0, 120.0, 120.0]), "{:?}", paths.last().unwrap().visible_rect);
}

#[test]
fn objects_in_layers_are_not_pulled_out_of_them() {
    let c = "/OC /L1 BDC 1 0 0 rg 0 0 50 50 re f EMC 0 0 1 rg 100 100 50 50 re f";
    let mut doc = page_with(c);
    assert!(arrange_objects(&mut doc, 0, &[shape(0)], Arrange::Front).is_err(), "a layer's content stays in its layer");
    assert!(arrange_objects(&mut doc, 0, &[shape(1)], Arrange::Back).is_err());
}

#[test]
fn objects_across_content_streams_are_arranged() {
    let mut doc = page_with_streams(&["1 0 0 rg 0 0 50 50 re f", "0 1 0 rg 100 100 50 50 re f", "0 0 1 rg 200 200 50 50 re f"]);
    let before = colours(&doc);
    arrange_objects(&mut doc, 0, &[shape(0)], Arrange::Front).unwrap();
    let doc = reopen(&doc);
    assert_eq!(colours(&doc)[2], before[0]);
    assert_eq!(colours(&doc)[0], before[1]);
}

#[test]
fn hostile_content_never_panics() {
    // Unbalanced q/Q, stray operators, NaN-ish and huge numbers, truncated inline images, and a
    // path with a clip but no painting: each is listed or refused, never a panic.
    for c in [
        "Q Q Q 1 0 0 rg 0 0 10 10 re f q q q",
        "1e30 0 0 1e30 0 0 cm 0 0 1 1 re f",
        "0 0 m 1 1 l W n W n 5 5 20 20 re f",
        "BI /W 1 /H 1 ID",
        "q ".repeat(300).as_str(),
        "0 0 0 0 re f 0 0 m h f",
        "re re re f S B b",
    ] {
        let mut doc = page_with(c);
        let _ = path_objects(&doc, 0);
        let _ = editable_objects(&doc, 0);
        let _ = edit_paths(&mut doc, 0, &[(0, PathChange::Delete), (1, PathChange::Transform([1.0, 0.0, 0.0, 1.0, 1.0, 1.0]))]);
        let _ = arrange_objects(&mut doc, 0, &[shape(0)], Arrange::Front);
        let _ = arrange_objects(&mut doc, 0, &[shape(0), shape(0)], Arrange::Back);
    }
}

#[test]
fn an_image_is_cropped_with_a_clip_or_replaced_by_a_part_of_itself() {
    use crate::images::{ImageChange, change_image, page_images};
    let mut doc = page_with("q 200 0 0 100 100 100 cm /Im0 Do Q 1 0 0 rg 0 0 5 5 re f");
    let full = page_images(&doc, 0).unwrap()[0].clone();
    assert!(close(full.rect, [100.0, 100.0, 300.0, 200.0]));
    change_image(&mut doc, 0, 0, &ImageChange::Crop([150.0, 120.0, 250.0, 180.0])).unwrap();
    let cropped = &page_images(&doc, 0).unwrap()[0];
    assert!(close(cropped.visible_rect.unwrap(), [150.0, 120.0, 250.0, 180.0]), "{:?}", cropped.visible_rect);
    assert!(close(cropped.rect, full.rect), "the placement itself is unchanged: the pixels are only hidden");
    // Cropping again can only trim further.
    change_image(&mut doc, 0, 0, &ImageChange::Crop([100.0, 100.0, 200.0, 150.0])).unwrap();
    assert!(close(page_images(&doc, 0).unwrap()[0].visible_rect.unwrap(), [150.0, 120.0, 200.0, 150.0]));
    assert!(change_image(&mut doc, 0, 0, &ImageChange::Crop([0.0, 0.0, 10.0, 10.0])).is_err(), "outside the image");
    assert!(change_image(&mut doc, 0, 0, &ImageChange::Crop([5.0, 5.0, 1.0, 1.0])).is_err());
    assert!(change_image(&mut doc, 0, 0, &ImageChange::Crop([f64::NAN, 0.0, 1.0, 1.0])).is_err());
    // A smaller picture drawn where that part of the original was.
    let mut doc = page_with("q 200 0 0 100 100 100 cm /Im0 Do Q");
    let part = doc.add(pdfcraft_cos::Object::Stream(pdfcraft_cos::Stream::from_raw(
        {
            let mut d = pdfcraft_cos::Dict::new();
            for (k, v) in [
                (&b"Subtype"[..], pdfcraft_cos::Object::name("Image")),
                (b"Width", pdfcraft_cos::Object::Int(1)),
                (b"Height", pdfcraft_cos::Object::Int(1)),
            ] {
                d.set(k.to_vec(), v);
            }
            d
        },
        vec![0],
    )));
    change_image(&mut doc, 0, 0, &ImageChange::ReplaceCropped(part, [0.5, 0.0, 0.0, 0.5, 0.25, 0.25])).unwrap();
    let image = &page_images(&doc, 0).unwrap()[0];
    assert_eq!(image.object, Some(part));
    assert!(close(image.rect, [150.0, 125.0, 250.0, 175.0]), "{:?}", image.rect);
}

#[test]
fn arranging_never_splits_a_clipping_group_and_ignores_unbalanced_tagging() {
    // Word writes a bare grey fill, then a group that clips a second fill and the text: moving the
    // grey one forward would have to land inside that group (which clips it), or jump over its
    // text. Neither is a one-step move, so it is refused and nothing changes.
    let c = "0.851 g 72 694 89 24 re f*
q 72 694 89 24 re W* n 0 0 1 rg 78 694 78 24 re f* BT /F1 12 Tf 1 0 0 1 78 700 Tm (A) Tj ET Q";
    let mut doc = page_with(c);
    let before = content(&doc);
    assert!(arrange_objects(&mut doc, 0, &[shape(0)], Arrange::Forward).is_err());
    assert_eq!(content(&doc), before);
    // Tagging (BDC with a structure item, BMC) that is not balanced across q/Q does not pin an
    // object; only optional content does. Chrome writes it that way.
    let tagged = "q 0 0 300 300 re W n /Span <</MCID 0>> BDC 1 0 0 rg 0 0 50 50 re f Q
q 0 0 300 300 re W n 0 0 1 rg 100 100 50 50 re f EMC Q";
    let mut doc = page_with(tagged);
    let looks = colours(&doc);
    arrange_objects(&mut doc, 0, &[shape(0)], Arrange::Front).unwrap();
    assert_eq!(colours(&doc)[1], looks[0]);
    assert_eq!(colours(&doc)[0], looks[1]);
}

/// pdf.js issue 3263: a glyph with no advance makes a text block with no width, and listing the
/// page's objects refused the whole page ("an object has invalid geometry"). Such an object gets a
/// sliver of width and stays selectable and movable.
#[test]
fn objects_without_extent_do_not_hide_the_page() {
    let mut doc = page_with("BT /F1 12 Tf 72 700 Td (B) Tj ET q 2 w 300 100 m 500 100 l S Q");
    let font = pdfcraft_cos::ObjRef::new(4, 0);
    let mut d = doc.get(font).as_dict().unwrap().clone();
    d.set(b"FirstChar".to_vec(), pdfcraft_cos::Object::Int(66));
    d.set(b"LastChar".to_vec(), pdfcraft_cos::Object::Int(66));
    d.set(b"Widths".to_vec(), pdfcraft_cos::Object::Array(vec![pdfcraft_cos::Object::Int(0)]));
    doc.set(font, pdfcraft_cos::Object::Dict(d));
    let objects = editable_objects(&doc, 0).unwrap();
    let text = objects.iter().find(|o| o.target.kind == ObjectKind::Text).expect("the zero-width text is listed");
    assert!(text.rect[2] > text.rect[0] && text.rect[3] > text.rect[1], "{:?}", text.rect);
    move_objects(&mut doc, 0, &[text.target], [5.0, 5.0]).unwrap();
}
