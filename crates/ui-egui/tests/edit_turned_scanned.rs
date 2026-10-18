//! Edit text in the real shell (egui_kittest) for text that isn't upright and for recognised
//! text over scans: turned boxes and hit-testing, the floating editor with its turned preview,
//! resizing along the text's own baseline, one word or line of a scan, and "Recognize text to
//! edit it" on a page that is only a picture.

use egui::{Key, Modifiers, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_ui_egui::PdfCraftApp;
use pdfcraft_ui_egui::canvas::PageXform;

/// A PDF from its objects' bodies (numbered from 1; object 1 is the catalog).
fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut o = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    o.extend_from_slice(data);
    o.extend_from_slice(b"\nendstream");
    o
}

/// One 400 × 400 page of Helvetica text drawn by `content`.
fn text_page(content: &str) -> Vec<u8> {
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [4 0 R] /Count 1 /MediaBox [0 0 400 400] >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F1 3 0 R >> >> >>".to_vec(),
        stream("", content.as_bytes()),
    ])
}

/// A 400 × 200 page that is a grey-scale picture (1 px per point, paper with dark blocks where
/// the words are) with recognised words drawn invisibly over it, as Scan & OCR writes them:
/// "Hello scanned world" (a piece per word) and "Second line" (drawn in one piece).
fn scanned_page() -> Vec<u8> {
    let (w, h) = (400usize, 200usize);
    let mut px = vec![0xF2u8; w * h];
    // Word boxes in user space: [x0, y0, x1, y1].
    let words = [
        [40.0, 116.0, 90.0, 134.0],
        [120.0, 116.0, 195.0, 134.0],
        [230.0, 116.0, 280.0, 134.0],
        [40.0, 56.0, 105.0, 74.0],
        [140.0, 56.0, 175.0, 74.0],
    ];
    for b in words {
        for y in (h as f64 - b[3]) as usize..(h as f64 - b[1]) as usize {
            for x in (b[0] as usize..b[2] as usize).step_by(3) {
                if let Some(p) = px.get_mut(y * w + x) {
                    *p = 0x20;
                }
            }
        }
    }
    let text = "q 400 0 0 200 0 0 cm /Im1 Do Q BT 3 Tr /F1 20 Tf 40 120 Td (Hello) Tj 80 0 Td (scanned) Tj 110 0 Td (world) Tj ET \
                BT 3 Tr /F1 20 Tf 40 60 Td (Second line) Tj ET";
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [4 0 R] /Count 1 /MediaBox [0 0 400 200] >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F1 3 0 R >> /XObject << /Im1 6 0 R >> >> >>".to_vec(),
        stream("", text.as_bytes()),
        stream(&format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8"), &px),
    ])
}

fn open(bytes: Vec<u8>, inline: bool) -> Harness<'static, PdfCraftApp> {
    // Short steps, so a double click (two clicks within 0.3 s) is possible.
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 1000.0)).with_step_dt(0.05).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("doc.pdf", None, bytes).expect("fixture opens");
        app.run_inline = inline;
        app
    });
    h.run_steps(4);
    assert!(h.state_mut().execute("edit.edit_text"));
    h.run_steps(2);
    h
}

fn xform(h: &Harness<'static, PdfCraftApp>) -> PageXform {
    let app = h.state();
    let view = &app.views[0];
    let doc = app.session.get(view.id).unwrap();
    PageXform { rect: view.page_screen_rect(0).unwrap(), rot: view.rotation, pw: doc.info.pages[0].width, ph: doc.info.pages[0].height }
}

/// The user-space point `p` on screen.
fn screen(h: &Harness<'static, PdfCraftApp>, p: [f64; 2]) -> Pos2 {
    let app = h.state();
    let doc = app.session.get(app.views[0].id).unwrap();
    xform(h).user_point(&doc.info, 0, [p[0] as f32, p[1] as f32])
}

fn lines(h: &Harness<'static, PdfCraftApp>) -> Vec<pdfcraft_engine::TextLine> {
    let app = h.state();
    app.session.get(app.views[0].id).unwrap().text_lines(0)
}

fn click(h: &mut Harness<'static, PdfCraftApp>, at: Pos2) {
    h.hover_at(at);
    h.run_steps(1);
    h.drag_at(at);
    h.run_steps(1);
    h.drop_at(at);
    h.run_steps(1);
}

fn double_click(h: &mut Harness<'static, PdfCraftApp>, at: Pos2) {
    h.hover_at(at);
    h.run_steps(1);
    // kittest delivers one pointer button event per step; steps here are 1/20 s (see `open`).
    for pressed in [true, false, true, false] {
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    }
    h.run_steps(5);
}

fn drag(h: &mut Harness<'static, PdfCraftApp>, from: Pos2, to: Pos2) {
    h.hover_at(from);
    h.run_steps(1);
    h.drag_at(from);
    h.run_steps(1);
    for k in 1..=5 {
        h.hover_at(from + (to - from) * (k as f32 / 5.0));
        h.run_steps(1);
    }
    h.drop_at(to);
    h.run_steps(4);
}

/// A point of `l` at `s` of its length along the baseline and `t` of its height above the
/// descent, in user space (the box from its bounding box and axes, as the editor draws it).
fn along(l: &pdfcraft_engine::TextLine, s: f64, t: f64) -> [f64; 2] {
    let (a, u) = (l.advance_axis, l.up_axis);
    let (la, hu) = ([a[0] * l.length, a[1] * l.length], [u[0] * l.height, u[1] * l.height]);
    let p0 = [l.rect[0] - la[0].min(0.0) - hu[0].min(0.0), l.rect[1] - la[1].min(0.0) - hu[1].min(0.0)];
    [p0[0] + la[0] * s + hu[0] * t, p0[1] + la[1] * s + hu[1] * t]
}

fn shot(h: &mut Harness<'static, PdfCraftApp>, name: &str) {
    if let Ok(dir) = std::env::var("PDFCRAFT_EDITUI_SHOTS") {
        for _ in 0..60 {
            h.run_steps(2);
            if !h.state().render_pending() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        h.run_steps(2);
        std::fs::create_dir_all(&dir).unwrap();
        h.render().unwrap().save(std::path::Path::new(&dir).join(name)).unwrap();
    }
}

const TURNED: &str =
    "BT /F1 18 Tf 0.8660254 0.5 -0.5 0.8660254 120 80 Tm (Thirty degrees) Tj ET BT /F1 18 Tf 0 1 -1 0 340 40 Tm (Reading upwards here) Tj ET";

#[test]
fn turned_text_is_outlined_and_hit_along_its_own_box() {
    let mut h = open(text_page(TURNED), false);
    let all = lines(&h);
    let line = all.iter().find(|l| l.text == "Thirty degrees").unwrap().clone();
    assert!((line.angle - 30.0).abs() < 0.01, "{}", line.angle);
    // The box's outline is turned: segments, not an upright rectangle around the bounding box.
    let turned_outline = h.output().shapes.iter().any(|s| match &s.shape {
        egui::Shape::Path(p) => p.closed && p.points.len() == 4 && (p.points[0].y - p.points[1].y).abs() > 5.0,
        _ => false,
    });
    assert!(turned_outline, "turned paragraphs get a turned outline");
    // The bounding box's top-left corner lies outside the turned box: nothing opens there.
    let corner = screen(&h, [line.rect[0] + 3.0, line.rect[3] - 3.0]);
    click(&mut h, corner);
    h.run_steps(2);
    assert!(h.state().views[0].line_editor.is_none(), "a click beside turned text doesn't open it");
    // Inside the turned box it opens, in the floating editor with a turned live preview.
    let mid = screen(&h, along(&line, 0.5, 0.5));
    click(&mut h, mid);
    h.run_steps(3);
    let ed = h.state().views[0].line_editor.clone().expect("the turned line opens");
    assert_eq!(ed.text, "Thirty degrees");
    h.get_by_label("Edit the turned text here; the page shows a live preview.");
    h.state_mut().views[0].line_editor.as_mut().unwrap().text = "Thirty more degrees".into();
    // The page shows the engine's rewrite of the line, drawn turned by the page renderer itself.
    for _ in 0..200 {
        h.run_steps(2);
        if !h.state().render_pending() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let status = h.state().views[0].editor_draft().unwrap();
    assert!(status.drafting && status.current, "the draft is drawn turned to the line's angle on the page: {status:?}");
    shot(&mut h, "editui-rotated-editor.png");
    h.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
    h.run_steps(4);
    let after = lines(&h);
    let edited = after.iter().find(|l| l.text == "Thirty more degrees").expect("the edit is applied");
    assert!((edited.angle - 30.0).abs() < 0.01, "it keeps its angle: {}", edited.angle);
    assert_eq!(h.state().session.get(h.state().views[0].id).unwrap().can_undo(), Some("Edit text"));
}

#[test]
fn a_turned_paragraph_rewraps_from_the_handle_at_its_end() {
    let mut h = open(text_page(TURNED), false);
    let line = lines(&h).into_iter().find(|l| l.text == "Reading upwards here").unwrap();
    assert!((line.angle - 90.0).abs() < 0.01);
    // Hovering it shows its rewrap handles at its start and end (bottom and top on screen).
    h.hover_at(screen(&h, along(&line, 0.5, 0.5)));
    h.run_steps(1);
    shot(&mut h, "editui-rotated-selection.png");
    // Its end edge is at the top on screen; drag it down to about half the length.
    let end = screen(&h, along(&line, 1.0, 0.5)) + egui::vec2(0.0, -2.0);
    let k = xform(&h).rect.width() / 400.0;
    drag(&mut h, end, end + egui::vec2(0.0, (line.length * 0.45) as f32 * k));
    let after = lines(&h);
    assert!(after.len() >= 3, "rewrapped onto more lines: {:?}", after.iter().map(|l| &l.text).collect::<Vec<_>>());
    for l in after.iter().filter(|l| l.text != "Thirty degrees") {
        assert!((l.angle - 90.0).abs() < 0.01, "{:?} keeps its angle", l.text);
        assert!(l.length <= line.length * 0.6, "{:?} fits the new width: {} of {}", l.text, l.length, line.length);
    }
    assert!(h.state().views[0].line_editor.is_none());
}

#[test]
fn a_word_of_a_scan_is_edited_on_its_own() {
    let mut h = open(scanned_page(), false);
    let all = lines(&h);
    assert!(all.iter().all(|l| l.scanned), "the invisible words over the picture are recognised text");
    let first = all.iter().position(|l| l.text.starts_with("Hello")).unwrap();
    let line = all[first].clone();
    let words = pdfcraft_engine::word_boxes(&line);
    assert_eq!(words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hello", "scanned", "world"]);
    // Scanned text is outlined dashed: many short segments.
    let dashes = h.output().shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::LineSegment { .. })).count();
    assert!(dashes > 10, "recognised text has a dashed outline ({dashes} segments)");
    let q = words[1].quad;
    let mid = screen(&h, [(q[0][0] + q[2][0]) / 2.0, (q[0][1] + q[2][1]) / 2.0]);
    double_click(&mut h, mid);
    h.run_steps(2);
    let ed = h.state().views[0].line_editor.clone().expect("double-clicking a word opens it");
    assert_eq!(ed.text, "scanned");
    assert_eq!(format!("{:?}", ed.target), format!("Word {{ line: {first}, word: 1 }}"));
    h.state_mut().views[0].line_editor.as_mut().unwrap().text = "edited".into();
    h.run_steps(2);
    shot(&mut h, "editui-scanned-word.png");
    h.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
    h.run_steps(4);
    let app = h.state();
    let doc = app.session.get(app.views[0].id).unwrap();
    let toast = app.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
    assert_eq!(doc.can_undo(), Some("Edit text"), "{toast}");
    let text: Vec<String> = doc.text_lines(0).iter().map(|l| l.text.clone()).collect();
    assert!(text.iter().any(|t| t.contains("edited")) && !text.iter().any(|t| t.contains("scanned")), "{text:?}");
    assert!(text.iter().any(|t| t.contains("Second line")), "the other line is left alone: {text:?}");
}

#[test]
fn double_clicking_a_scanned_line_drawn_in_one_piece_edits_the_line() {
    let mut h = open(scanned_page(), false);
    let all = lines(&h);
    let second = all.iter().position(|l| l.text == "Second line").unwrap();
    assert_eq!(pdfcraft_engine::word_boxes(&all[second]).len(), 1, "its words can't be told apart");
    let at = screen(&h, along(&all[second], 0.8, 0.5));
    double_click(&mut h, at);
    h.run_steps(2);
    let ed = h.state().views[0].line_editor.clone().expect("the line opens");
    assert_eq!((ed.text.as_str(), format!("{:?}", ed.target)), ("Second line", format!("Line({second})")));
}

#[test]
fn dragging_along_a_scanned_line_picks_that_line() {
    let mut h = open(scanned_page(), false);
    let all = lines(&h);
    let second = all.iter().position(|l| l.text == "Second line").unwrap();
    let line = all[second].clone();
    let before = h.state().session.get(h.state().views[0].id).unwrap().bytes.clone();
    let (from, to) = (screen(&h, along(&line, 0.15, 0.5)), screen(&h, along(&line, 0.85, 0.5)));
    drag(&mut h, from, to);
    let ed = h.state().views[0].line_editor.clone().expect("the line opens for editing");
    assert_eq!(ed.text, "Second line");
    assert_eq!(format!("{:?}", ed.target), format!("Line({second})"));
    assert_eq!(h.state().session.get(h.state().views[0].id).unwrap().bytes, before, "dragging recognised text doesn't move it off its pixels");
    h.key_press(Key::Escape);
    h.run_steps(2);
    assert!(h.state().views[0].line_editor.is_none());
    assert!(h.state().session.get(h.state().views[0].id).unwrap().can_undo().is_none(), "Esc cancels");
}

#[test]
fn one_click_on_a_scan_opens_its_paragraph_once_it_isnt_a_double_click() {
    let mut h = open(scanned_page(), false);
    let line = lines(&h).into_iter().find(|l| l.text == "Second line").unwrap();
    let at = screen(&h, along(&line, 0.3, 0.5));
    click(&mut h, at);
    assert!(h.state().views[0].line_editor.is_none(), "it waits to see whether a second click follows");
    // The double-click window (0.3 s) passes.
    h.run_steps(8);
    let ed = h.state().views[0].line_editor.clone().expect("the paragraph opens");
    assert_eq!(format!("{:?}", ed.target), "Paragraph");
    assert!(ed.scanned);
}

/// A one-page PDF that is only a picture of a sentence.
fn picture_of_text() -> Vec<u8> {
    let mut s = pdfcraft_engine::Session::new();
    let text = s.create_from_text("t", "Recognize these scanned words").unwrap();
    let id = s.open("text.pdf", None, text, None).unwrap();
    let png = pdfcraft_engine::export::Exporter::new(s.get(id).unwrap()).png(0, 150.0).unwrap();
    s.create_from_images(&[("scan.png".into(), png)]).unwrap().to_vec()
}

#[test]
fn clicking_a_picture_only_page_offers_to_recognize_it_then_edits_there() {
    let mut h = open(picture_of_text(), true);
    let page = h.state().views[0].page_screen_rect(0).unwrap();
    let at = page.left_top() + egui::vec2(page.width() * 0.3, page.height() * 0.12);
    click(&mut h, at);
    h.run_steps(2);
    assert!(h.state().views[0].edit_text.scan_prompt.is_some(), "the prompt is offered");
    h.get_by_label("This page is a scan. Recognize its text to edit it.");
    shot(&mut h, "editui-scan-prompt.png");
    h.get_by_label("Not now").click();
    h.run_steps(2);
    assert!(h.state().views[0].edit_text.scan_prompt.is_none(), "Not now closes it");
    if !pdfcraft_engine::ocr::available() {
        eprintln!("skipped the recognition: OCR models not installed");
        return;
    }
    click(&mut h, at);
    h.run_steps(2);
    h.get_by_label("Recognize text").click();
    for _ in 0..6 {
        h.run_steps(2);
    }
    let app = h.state();
    assert!(app.ocr_run.is_none(), "recognition finished");
    assert!(app.views[0].edit_text.scan_prompt.is_none());
    let doc = app.session.get(app.views[0].id).unwrap();
    assert_eq!(doc.can_undo(), Some("Recognize text"));
    let ed = app.views[0].line_editor.clone().expect("the recognised paragraph opens where the page was clicked");
    assert!(ed.scanned && ed.text.contains("Recognize"), "{:?}", ed.text);
}

/// Screenshots on the shared corpus (not a check; run by hand):
/// `PDFCRAFT_EDITUI_CORPUS=<corpus> PDFCRAFT_EDITUI_SHOTS=<dir> cargo test --test edit_turned_scanned corpus -- --ignored`.
#[test]
#[ignore]
fn corpus_screenshots() {
    let (Ok(corpus), Ok(_)) = (std::env::var("PDFCRAFT_EDITUI_CORPUS"), std::env::var("PDFCRAFT_EDITUI_SHOTS")) else { return };
    let corpus = std::path::Path::new(&corpus);
    let file = |name: &str| std::fs::read(corpus.join(name)).unwrap();
    let find = |h: &Harness<'static, PdfCraftApp>, text: &str| lines(h).into_iter().find(|l| l.text == text).unwrap();
    // Rotated, mirrored and sheared lines: their turned boxes, a hovered one with its handles.
    let mut h = open(file("reportlab/tm-rotated-skewed.pdf"), false);
    let thirty = find(&h, "Rotated 30 degrees via Tm");
    h.hover_at(screen(&h, along(&thirty, 0.5, 0.5)));
    h.run_steps(1);
    shot(&mut h, "editui-corpus-rotated-selection.png");
    // The minus-45 line in the floating editor, with its turned live preview.
    let minus = find(&h, "Rotated minus 45 via Tm");
    let at = screen(&h, along(&minus, 0.5, 0.5));
    click(&mut h, at);
    h.run_steps(3);
    h.state_mut().views[0].line_editor.as_mut().unwrap().text = "Turned minus 45, edited".into();
    h.run_steps(3);
    shot(&mut h, "editui-corpus-rotated-editor.png");
    h.key_press(Key::Escape);
    h.run_steps(2);
    let skew = find(&h, "Skewed text via Tm shear");
    let at = screen(&h, along(&skew, 0.5, 0.5));
    click(&mut h, at);
    h.run_steps(3);
    h.state_mut().views[0].line_editor.as_mut().unwrap().text = "Skewed text, edited".into();
    h.run_steps(3);
    shot(&mut h, "editui-corpus-skewed-editor.png");
    // A searchable scan: one word of its invisible text layer.
    let mut h = open(file("reportlab/invisible-ocr-text-over-image.pdf"), false);
    let line = find(&h, "The visible glyphs are pixels in an image;");
    // This layer draws each line in one piece: a double click edits the line.
    let mid = screen(&h, along(&line, 0.3, 0.5));
    double_click(&mut h, mid);
    h.run_steps(2);
    h.state_mut().views[0].line_editor.as_mut().unwrap().text = "The visible letters are pixels in an image;".into();
    h.run_steps(2);
    shot(&mut h, "editui-corpus-scanned-word.png");
    // A picture-only scan: the prompt, then (with the OCR models) the recognised paragraph.
    let mut h = open(file("scans/clean-300dpi.pdf"), true);
    let page = h.state().views[0].page_screen_rect(0).unwrap();
    let at = page.left_top() + egui::vec2(page.width() * 0.3, page.height() * 0.15);
    click(&mut h, at);
    h.run_steps(2);
    shot(&mut h, "editui-corpus-scan-prompt.png");
    if pdfcraft_engine::ocr::available() {
        h.get_by_label("Recognize text").click();
        for _ in 0..10 {
            h.run_steps(2);
        }
        shot(&mut h, "editui-corpus-scan-recognized-editor.png");
        h.key_press(Key::Escape);
        h.run_steps(2);
        if let Some(line) = lines(&h).into_iter().find(|l| l.scanned && l.text.split_whitespace().count() > 3) {
            let words = pdfcraft_engine::word_boxes(&line);
            let q = words[1].quad;
            let mid = screen(&h, [(q[0][0] + q[2][0]) / 2.0, (q[0][1] + q[2][1]) / 2.0]);
            double_click(&mut h, mid);
            h.run_steps(2);
            if let Some(ed) = h.state_mut().views[0].line_editor.as_mut() {
                ed.text = "edited".into();
            }
            h.run_steps(2);
            shot(&mut h, "editui-corpus-scan-word.png");
            h.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
            h.run_steps(4);
            shot(&mut h, "editui-corpus-scan-word-applied.png");
        }
    }
}
