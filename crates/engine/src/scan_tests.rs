//! Edit text on scanned pages, end to end: a text page rendered to pixels, wrapped as a scan,
//! recognised (Scan & OCR), then edited a word, a line and a paragraph at a time. Each test
//! checks the image outside the edited text is unchanged, the old words are gone from the
//! picture and the new ones read back (by OCR of the rendered result and by text extraction).
//! They need the OCR models (`cargo xtask models`, or `PDFCRAFT_MODELS`) and skip without them.

use std::sync::Arc;
use std::time::Instant;

use super::*;

const PARAGRAPH: &str = "The quick brown fox jumps over the lazy dog. Pack my box with five dozen liquor jugs. How vexingly quick daft zebras jump.";

fn ocr_engine() -> Option<Arc<ocr::Ocr>> {
    if !ocr::available() {
        eprintln!("skipped: OCR models not installed");
        return None;
    }
    ocr::engine().ok()
}

/// A text page of `size` points with `text` in Helvetica 12 pt.
fn text_pdf(s: &Session, text: &str, size: (f64, f64)) -> Arc<Vec<u8>> {
    s.write_new(&pdfcraft_create::from_text("t", text, size, 12.0).unwrap()).unwrap()
}

/// Page `page` rendered at `dpi`: width, height, RGBA (premultiplied; pages are opaque).
fn render(bytes: &Arc<Vec<u8>>, page: usize, dpi: f64) -> (u32, u32, Vec<u8>) {
    let mut r = pdfcraft_render::PageRenderer::new(bytes.clone(), pdfcraft_render::RenderConfig::default());
    let out = r.render(pdfcraft_render::RenderRequest { page, scale: (dpi / 72.0) as f32, ..Default::default() });
    assert!(out.error.is_none(), "{:?}", out.error);
    (out.width, out.height, out.rgba.to_vec())
}

fn grey(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks(4).map(|p| ((u32::from(p[0]) * 299 + u32::from(p[1]) * 587 + u32::from(p[2]) * 114) / 1000) as u8).collect()
}

fn png_grey(w: u32, h: u32, px: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out).write_image(px, w, h, image::ExtendedColorType::L8).unwrap();
    out
}

use image::ImageEncoder;

/// A scanned document: `image` (a PNG or JPEG file) as a page at `dpi`, recognised.
fn scanned(s: &mut Session, name: &str, image: Vec<u8>, dpi: f64) -> DocId {
    let pdf = s.create_from_images_with_resolution(&[(name.into(), image)], ImageResolution::Dpi(dpi)).unwrap();
    let id = s.open("scan.pdf", None, pdf, None).unwrap();
    let found = s.recognize_text(id, &[], ocr::OcrSettings { dpi: dpi as f32, ..Default::default() }).unwrap();
    assert!(found.iter().any(|p| !p.words.is_empty()), "nothing was recognised");
    id
}

/// The page image's pixels as grey, and its size.
fn image_grey(s: &Session, id: DocId) -> (u32, u32, Vec<u8>) {
    let (_, bytes) = s.get(id).unwrap().page_image_file(0, 0).unwrap();
    let img = image::load_from_memory(&bytes).unwrap().into_luma8();
    (img.width(), img.height(), img.into_raw())
}

/// User-space box → image pixel box (the page image's placement inverted).
fn px_box(s: &Session, id: DocId, rect: [f64; 4], w: u32, h: u32) -> [f64; 4] {
    let [a, b, c, d, e, f] = s.get(id).unwrap().page_images(0)[0].matrix;
    let det = a * d - b * c;
    let corners = [(rect[0], rect[1]), (rect[2], rect[1]), (rect[0], rect[3]), (rect[2], rect[3])].map(|(x, y)| {
        let (x, y) = (x - e, y - f);
        let (u, v) = ((d * x - c * y) / det, (a * y - b * x) / det);
        (u * f64::from(w), (1.0 - v) * f64::from(h))
    });
    let xs = corners.map(|c| c.0);
    let ys = corners.map(|c| c.1);
    [
        xs.iter().copied().fold(f64::MAX, f64::min),
        ys.iter().copied().fold(f64::MAX, f64::min),
        xs.iter().copied().fold(f64::MIN, f64::max),
        ys.iter().copied().fold(f64::MIN, f64::max),
    ]
}

/// The largest and mean pixel difference outside `boxes` (pixels, grown by `grow`).
fn residual(a: &[u8], b: &[u8], w: u32, boxes: &[[f64; 4]], grow: f64) -> (u8, f64) {
    let (mut max, mut sum, mut n) = (0u8, 0u64, 0u64);
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        let (px, py) = ((i as u32 % w) as f64, (i as u32 / w) as f64);
        if boxes.iter().any(|r| px >= r[0] - grow && px <= r[2] + grow && py >= r[1] - grow && py <= r[3] + grow) {
            continue;
        }
        let d = x.abs_diff(*y);
        max = max.max(d);
        sum += u64::from(d);
        n += 1;
    }
    (max, sum as f64 / n.max(1) as f64)
}

/// What OCR reads on the rendered page, lower case.
fn read_back(ocr: &ocr::Ocr, s: &Session, id: DocId, dpi: f64) -> String {
    let (w, h, rgba) = render(&s.get(id).unwrap().bytes, 0, dpi);
    let lines = ocr.recognize_language(&rgba, w, h, "en").unwrap();
    lines.iter().map(|l| l.text()).collect::<Vec<_>>().join(" ").to_lowercase()
}

fn page_texts(s: &Session, id: DocId) -> Vec<String> {
    let doc = s.get(id).unwrap();
    let mut r = pdfcraft_render::PageRenderer::new(doc.bytes.clone(), doc.config.clone());
    (0..doc.info.pages.len())
        .map(|p| {
            let out =
                r.render(pdfcraft_render::RenderRequest { page: p, kind: pdfcraft_render::RequestKind::Text, scale: 1.0, ..Default::default() });
            out.text.map(|t| t.plain_text().trim().to_string()).unwrap_or_default()
        })
        .collect()
}

fn line_with(s: &Session, id: DocId, word: &str) -> (usize, pdfcraft_edit::TextLine) {
    let lines = s.get(id).unwrap().text_lines(0);
    let i = lines.iter().position(|l| l.text.to_lowercase().contains(word)).unwrap_or_else(|| panic!("no line has {word}: {lines:?}"));
    (i, lines[i].clone())
}

/// One edit on a scan, measured: the residual outside the edited lines' boxes, OCR read back
/// and the edit's time.
struct Outcome {
    max: u8,
    mean: f64,
    read: String,
    ms: u128,
}

fn edit_and_measure(ocr: &ocr::Ocr, s: &mut Session, id: DocId, dpi: f64, edit: Edit, boxes_user: &[[f64; 4]]) -> Outcome {
    let (w, h, before) = image_grey(s, id);
    let old_lines: Vec<String> = s.get(id).unwrap().text_lines(0).iter().map(|l| l.text.clone()).collect();
    let t = Instant::now();
    s.apply(id, edit).unwrap();
    let ms = t.elapsed().as_millis();
    // Letters drawn into the scan may reach past the old line (a longer word): the new lines'
    // boxes count as edited too.
    let mut boxes_user = boxes_user.to_vec();
    boxes_user.extend(s.get(id).unwrap().text_lines(0).iter().filter(|l| !old_lines.contains(&l.text)).map(|l| l.rect));
    let (w2, h2, after) = image_grey(s, id);
    assert_eq!((w, h), (w2, h2));
    if let Some(dir) = std::env::var_os("SCANEDIT_OUT") {
        let dir = std::path::Path::new(&dir);
        std::fs::write(dir.join("last-image-before.png"), png_grey(w, h, &before)).unwrap();
        std::fs::write(dir.join("last-image-after.png"), png_grey(w, h, &after)).unwrap();
    }
    let boxes: Vec<[f64; 4]> = boxes_user.iter().map(|r| px_box(s, id, *r, w, h)).collect();
    // The erase reaches a little past the word boxes (ascenders, descenders, anti-aliasing).
    let grow = dpi / 72.0 * 6.0;
    let (max, mean) = residual(&before, &after, w, &boxes, grow);
    let read = read_back(ocr, s, id, dpi);
    Outcome { max, mean, read, ms }
}

fn report(s: &Session, id: DocId, dpi: f64, name: &str, o: &Outcome) {
    eprintln!("SCANEDIT {name}: residual outside max {} mean {:.4} | {} ms | OCR: {}", o.max, o.mean, o.ms, o.read);
    dump(s, id, dpi, name);
}

/// With `SCANEDIT_OUT` set, the page rendered at `dpi` is written there as `name`.png.
fn dump(s: &Session, id: DocId, dpi: f64, name: &str) {
    let Some(dir) = std::env::var_os("SCANEDIT_OUT") else { return };
    let png = export::Exporter::new(s.get(id).unwrap()).png(0, dpi).unwrap();
    std::fs::write(std::path::Path::new(&dir).join(format!("{}.png", name.replace(' ', "-"))), png).unwrap();
}

/// Word, line and paragraph edits on a lossless (Flate) scan at `dpi`; each undone after.
fn word_line_paragraph(dpi: f64) {
    let Some(ocr) = ocr_engine() else { return };
    let mut s = Session::new().with_clock(|| 1_700_000_000);
    let text = text_pdf(&s, PARAGRAPH, (432.0, 230.0));
    let (w, h, rgba) = render(&text, 0, dpi);
    let id = scanned(&mut s, "scan.png", png_grey(w, h, &grey(&rgba)), dpi);
    let original = image_grey(&s, id).2;
    dump(&s, id, dpi, &format!("{dpi} dpi before"));
    let lines = s.get(id).unwrap().text_lines(0);
    assert!(lines.iter().all(|l| l.scanned), "{lines:?}");

    // One word.
    let (li, line) = line_with(&s, id, "brown");
    let wi = line.text.split_whitespace().position(|w| w.to_lowercase().contains("brown")).unwrap();
    let o = edit_and_measure(&ocr, &mut s, id, dpi, Edit::EditTextWord { page: 0, line: li, word: wi, text: "green".into() }, &[line.rect]);
    report(&s, id, dpi, &format!("{dpi} dpi word"), &o);
    assert_eq!(o.max, 0, "lossless scan: nothing outside the word changes");
    assert!(o.read.contains("green") && !o.read.contains("brown"), "{}", o.read);
    let extracted = page_texts(&s, id)[0].to_lowercase();
    assert!(extracted.contains("green") && !extracted.contains("brown"), "{extracted}");
    assert_eq!(extracted.matches("quick").count(), 2, "the other words are still found once: {extracted}");
    s.undo(id).unwrap();
    assert_eq!(image_grey(&s, id).2, original, "undo restores the scan");

    // One line.
    let (li, line) = line_with(&s, id, "liquor");
    let o = edit_and_measure(
        &ocr,
        &mut s,
        id,
        dpi,
        Edit::EditTextLine { page: 0, line: li, text: "Sphinx of black quartz, judge my vow".into() },
        &[line.rect],
    );
    report(&s, id, dpi, &format!("{dpi} dpi line"), &o);
    assert_eq!(o.max, 0);
    assert!(o.read.contains("sphinx") && o.read.contains("quartz") && !o.read.contains("liquor"), "{}", o.read);
    s.undo(id).unwrap();

    // The paragraph.
    let blocks = s.get(id).unwrap().text_blocks(0);
    let (bi, block) = blocks.iter().enumerate().max_by_key(|(_, b)| b.lines.len()).map(|(i, b)| (i, b.clone())).unwrap();
    assert!(block.scanned && block.lines.len() >= 2, "{blocks:?}");
    let all = s.get(id).unwrap().text_lines(0);
    let rects: Vec<[f64; 4]> = block.lines.iter().map(|i| all[*i].rect).collect();
    let new = "Editing scanned text works like editing any other text in the document now.";
    let o = edit_and_measure(
        &ocr,
        &mut s,
        id,
        dpi,
        Edit::EditTextBlock { page: 0, block: bi, text: new.into(), style: pdfcraft_edit::BlockStyle::default() },
        &rects,
    );
    report(&s, id, dpi, &format!("{dpi} dpi paragraph"), &o);
    assert_eq!(o.max, 0);
    assert!(o.read.contains("scanned") && o.read.contains("editing") && !o.read.contains("zebras"), "{}", o.read);
    if let Some(dir) = std::env::var_os("SCANEDIT_OUT") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::write(dir.join(format!("paragraph-{dpi}.pdf")), s.save_bytes(id).unwrap().as_slice()).unwrap();
        s.undo(id).unwrap();
        std::fs::write(dir.join(format!("before-{dpi}.pdf")), s.save_bytes(id).unwrap().as_slice()).unwrap();
    }
}

#[test]
fn scan_edit_word_line_paragraph_150_dpi() {
    word_line_paragraph(150.0);
}

#[test]
fn scan_edit_word_line_paragraph_300_dpi() {
    word_line_paragraph(300.0);
}

#[test]
fn scan_edit_jpeg_page() {
    let Some(ocr) = ocr_engine() else { return };
    let dpi = 200.0;
    let mut s = Session::new().with_clock(|| 1_700_000_000);
    let text = text_pdf(&s, PARAGRAPH, (432.0, 230.0));
    let (w, h, rgba) = render(&text, 0, dpi);
    let rgb: Vec<u8> = rgba.chunks(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut jpg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 85).encode(&rgb, w, h, image::ExtendedColorType::Rgb8).unwrap();
    let id = scanned(&mut s, "scan.jpg", jpg, dpi);
    let (li, line) = line_with(&s, id, "liquor");
    let o = edit_and_measure(&ocr, &mut s, id, dpi, Edit::EditTextLine { page: 0, line: li, text: "Sphinx of black quartz".into() }, &[line.rect]);
    report(&s, id, dpi, "jpeg line", &o);
    // Re-encoding at quality 90 moves pixels a little everywhere; on average less than a level.
    assert!(o.mean < 1.0 && o.max < 48, "max {} mean {}", o.max, o.mean);
    assert!(o.read.contains("sphinx") && !o.read.contains("liquor"), "{}", o.read);
    let (ext, _) = s.get(id).unwrap().page_image_file(0, 0).unwrap();
    assert_eq!(ext, "jpg", "a JPEG scan stays a JPEG");
}

/// A crooked, noisy scan: 2° skew and grain.
#[test]
fn scan_edit_degraded_page() {
    let Some(ocr) = ocr_engine() else { return };
    let dpi = 300.0;
    let mut s = Session::new().with_clock(|| 1_700_000_000);
    let text = text_pdf(&s, PARAGRAPH, (432.0, 230.0));
    let (w, h, rgba) = render(&text, 0, dpi);
    let g = grey(&rgba);
    let (sin, cos) = 2f64.to_radians().sin_cos();
    let (cx, cy) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
    let mut seed = 12345u64;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % 25) as i32 - 12
    };
    let mut out = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = (f64::from(x) - cx, f64::from(y) - cy);
            let (sx, sy) = (cos * dx + sin * dy + cx, -sin * dx + cos * dy + cy);
            // Bilinear sample; white outside.
            let (x0, y0) = (sx.floor(), sy.floor());
            let (fx, fy) = (sx - x0, sy - y0);
            let at = |xx: f64, yy: f64| -> f64 {
                if xx < 0.0 || yy < 0.0 || xx >= f64::from(w) || yy >= f64::from(h) {
                    255.0
                } else {
                    f64::from(g[(yy as u32 * w + xx as u32) as usize])
                }
            };
            let v = at(x0, y0) * (1.0 - fx) * (1.0 - fy)
                + at(x0 + 1.0, y0) * fx * (1.0 - fy)
                + at(x0, y0 + 1.0) * (1.0 - fx) * fy
                + at(x0 + 1.0, y0 + 1.0) * fx * fy;
            out[(y * w + x) as usize] = (v * 0.92 + 8.0 + f64::from(noise())).clamp(0.0, 255.0) as u8;
        }
    }
    let id = scanned(&mut s, "scan.png", png_grey(w, h, &out), dpi);
    let (li, line) = line_with(&s, id, "liquor");
    let wi = line.text.split_whitespace().position(|w| w.to_lowercase().contains("liquor")).unwrap();
    let o = edit_and_measure(&ocr, &mut s, id, dpi, Edit::EditTextWord { page: 0, line: li, word: wi, text: "orange".into() }, &[line.rect]);
    report(&s, id, dpi, "degraded word", &o);
    if let Some(dir) = std::env::var_os("SCANEDIT_OUT") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::write(dir.join("degraded-after.pdf"), s.save_bytes(id).unwrap().as_slice()).unwrap();
        s.undo(id).unwrap();
        std::fs::write(dir.join("degraded-before.pdf"), s.save_bytes(id).unwrap().as_slice()).unwrap();
        s.redo(id).unwrap();
    }
    assert_eq!(o.max, 0);
    assert!(o.read.contains("orange") && !o.read.contains("liquor"), "{}", o.read);
}

/// The scan drawn smaller than the page and moved (a page with margins around the image).
#[test]
fn scan_edit_scaled_and_offset_image() {
    let Some(ocr) = ocr_engine() else { return };
    let dpi = 200.0;
    let mut s = Session::new().with_clock(|| 1_700_000_000);
    let text = text_pdf(&s, PARAGRAPH, (432.0, 230.0));
    let (w, h, rgba) = render(&text, 0, dpi);
    let pdf = s.create_from_images_with_resolution(&[("scan.png".into(), png_grey(w, h, &grey(&rgba)))], ImageResolution::Dpi(dpi)).unwrap();
    // Draw it at 80% with a 40 × 30 pt offset on a bigger page.
    let mut doc = pdfcraft_cos::Document::open(pdf).unwrap();
    let page = pdfcraft_model::pages(&doc)[0].clone();
    let content =
        doc.add(pdfcraft_cos::Object::Stream(pdfcraft_cos::Stream::flate(pdfcraft_cos::Dict::new(), b"q 345.6 0 0 184 40 30 cm /Im0 Do Q\n")));
    doc.update_dict(page.obj, |d| {
        d.set(b"Contents".to_vec(), pdfcraft_cos::Object::Ref(content));
        d.set(b"MediaBox".to_vec(), pdfcraft_cos::Object::Array([0, 0, 450, 260].map(pdfcraft_cos::Object::Int).to_vec()));
    })
    .unwrap();
    let id = s.open("scaled.pdf", None, s.write_new(&doc).unwrap(), None).unwrap();
    s.recognize_text(id, &[], ocr::OcrSettings { dpi: 300.0, ..Default::default() }).unwrap();
    let (li, line) = line_with(&s, id, "liquor");
    assert!(line.scanned);
    let o = edit_and_measure(&ocr, &mut s, id, 300.0, Edit::EditTextLine { page: 0, line: li, text: "Sphinx of black quartz".into() }, &[line.rect]);
    report(&s, id, dpi, "scaled+offset line", &o);
    assert_eq!(o.max, 0);
    assert!(o.read.contains("sphinx") && !o.read.contains("liquor"), "{}", o.read);
    // The new text sits where the old line was.
    let (_, new) = line_with(&s, id, "sphinx");
    assert!((new.origin_baseline() - line.origin_baseline()).abs() < 3.0 && (new.rect[0] - line.rect[0]).abs() < 6.0, "{new:?} vs {line:?}");
}

/// An image with a soft mask (a PNG with alpha): the mask is kept.
#[test]
fn scan_edit_image_with_soft_mask() {
    let Some(ocr) = ocr_engine() else { return };
    let dpi = 200.0;
    let mut s = Session::new().with_clock(|| 1_700_000_000);
    let text = text_pdf(&s, PARAGRAPH, (432.0, 230.0));
    let (w, h, rgba) = render(&text, 0, dpi);
    let la: Vec<u8> = grey(&rgba).iter().enumerate().flat_map(|(i, v)| [*v, if (i as u32 / w) < 20 { 128 } else { 255 }]).collect();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(&la, w, h, image::ExtendedColorType::La8).unwrap();
    let id = scanned(&mut s, "scan.png", png, dpi);
    let smask = |s: &Session| {
        let doc = s.get(id).unwrap();
        let img = doc.page_images(0)[0].object.unwrap();
        let cos = &doc.editor.as_ref().unwrap().cos;
        match &*cos.get(img) {
            pdfcraft_cos::Object::Stream(st) => st.dict.get(b"SMask").cloned(),
            _ => None,
        }
    };
    let mask = smask(&s);
    assert!(mask.is_some(), "the PNG's alpha became a soft mask");
    let (li, line) = line_with(&s, id, "liquor");
    let o = edit_and_measure(&ocr, &mut s, id, dpi, Edit::EditTextLine { page: 0, line: li, text: "Sphinx of black quartz".into() }, &[line.rect]);
    report(&s, id, dpi, "smask line", &o);
    assert_eq!(smask(&s), mask, "the soft mask is kept");
    assert_eq!(o.max, 0);
    assert!(o.read.contains("sphinx") && !o.read.contains("liquor"), "{}", o.read);
}

/// Timing on a full A4 page scanned at 300 dpi (2480 × 3508 pixels).
#[test]
fn scan_edit_timing_a4_300_dpi() {
    let Some(ocr) = ocr_engine() else { return };
    let dpi = 300.0;
    let mut s = Session::new().with_clock(|| 1_700_000_000);
    let body = std::iter::repeat_n(PARAGRAPH, 12).collect::<Vec<_>>().join("\n\n");
    let text = text_pdf(&s, &body, (595.28, 841.89));
    let (w, h, rgba) = render(&text, 0, dpi);
    let t = Instant::now();
    let id = scanned(&mut s, "a4.png", png_grey(w, h, &grey(&rgba)), dpi);
    let ocr_ms = t.elapsed().as_millis();
    let (li, line) = line_with(&s, id, "liquor");
    let wi = line.text.split_whitespace().position(|w| w.to_lowercase().contains("liquor")).unwrap();
    let t = Instant::now();
    s.apply(id, Edit::EditTextWord { page: 0, line: li, word: wi, text: "orange".into() }).unwrap();
    let word_ms = t.elapsed().as_millis();
    let (li, _) = line_with(&s, id, "zebras");
    let t = Instant::now();
    s.apply(id, Edit::EditTextLine { page: 0, line: li, text: "How quickly daft jumping zebras vex".into() }).unwrap();
    let line_ms = t.elapsed().as_millis();
    let read = read_back(&ocr, &s, id, dpi);
    eprintln!("SCANEDIT A4 300 dpi ({w}×{h}): OCR {ocr_ms} ms, word edit {word_ms} ms, line edit {line_ms} ms");
    assert!(read.contains("orange") && read.contains("vex"), "{read}");
}

/// The scan ink mode chosen per edit: outlines over the scan (with the look they were drawn in
/// stored beside them) or letters drawn into its pixels; undoable like any edit.
#[test]
fn scan_edit_ink_mode_is_chosen_per_edit() {
    let Some(_ocr) = ocr_engine() else { return };
    let dpi = 200.0;
    let mut s = Session::new().with_clock(|| 1_700_000_000);
    let text = text_pdf(&s, PARAGRAPH, (432.0, 230.0));
    let (w, h, rgba) = render(&text, 0, dpi);
    let id = scanned(&mut s, "scan.png", png_grey(w, h, &grey(&rgba)), dpi);
    let contents = |s: &Session| {
        let doc = pdfcraft_cos::Document::open(s.get(id).unwrap().bytes.clone()).unwrap();
        let page = pdfcraft_model::pages(&doc).into_iter().next().unwrap();
        let list = match page.dict.get(b"Contents").map(|c| doc.resolve(c)) {
            Some(o) => match &*o {
                pdfcraft_cos::Object::Array(a) => a.clone(),
                other => vec![other.clone()],
            },
            None => Vec::new(),
        };
        list.iter()
            .filter_map(|o| match &*doc.resolve(o) {
                pdfcraft_cos::Object::Stream(st) => st.decoded().ok().map(|b| String::from_utf8_lossy(&b).into_owned()),
                _ => None,
            })
            .collect::<String>()
    };
    let (li, line) = line_with(&s, id, "liquor");
    let wi = line.text.split_whitespace().position(|w| w.to_lowercase().contains("liquor")).unwrap();
    s.apply(id, Edit::EditScanText { page: 0, line: li, word: Some(wi), text: "orange".into(), ink: ScanInk::Vector }).unwrap();
    let vector = contents(&s);
    assert!(vector.contains("/PCScanInk") && vector.contains("/PCLook"), "outlines with their look");
    assert!(page_texts(&s, id)[0].contains("orange"));
    s.undo(id).unwrap();
    let (li, _) = line_with(&s, id, "liquor");
    s.apply(id, Edit::EditScanText { page: 0, line: li, word: Some(wi), text: "orange".into(), ink: ScanInk::Raster }).unwrap();
    assert!(!contents(&s).contains("/PCScanInk"), "drawn into the scan, no outlines");
    assert!(page_texts(&s, id)[0].contains("orange"));
    let (li, _) = line_with(&s, id, "orange");
    s.apply(id, Edit::EditScanText { page: 0, line: li, word: None, text: "A whole new line".into(), ink: ScanInk::Auto }).unwrap();
    assert!(page_texts(&s, id)[0].contains("A whole new line"));
    assert!(s.apply(id, Edit::EditScanText { page: 0, line: 999, word: None, text: "x".into(), ink: ScanInk::Auto }).is_err());
}

/// One truth line of a corpus scan: its box (user space), source font, bold and italic.
struct TruthLine {
    rect: [f64; 4],
    font: String,
    bold: bool,
    italic: bool,
    /// The source size in points (on the scan's page), when the truth gives it.
    size: Option<f64>,
}

/// A corpus scan's truth, as `truth_tsv.py` writes it: `#dpi N`, then one line per text line
/// (`x0 y0 x1 y1 TAB font TAB bold TAB italic TAB text [TAB size]`).
fn read_truth(path: &std::path::Path) -> Option<(f64, Vec<TruthLine>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut dpi = 300.0;
    let mut lines = Vec::new();
    for l in text.lines() {
        if let Some(d) = l.strip_prefix("#dpi ") {
            dpi = d.trim().parse().unwrap_or(300.0);
            continue;
        }
        let f: Vec<&str> = l.split('\t').collect();
        let [b, font, bold, italic, ..] = f.as_slice() else { continue };
        let r: Vec<f64> = b.split(' ').filter_map(|v| v.parse().ok()).collect();
        let Ok(rect) = <[f64; 4]>::try_from(r) else { continue };
        let size = f.get(5).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| *v > 0.0);
        lines.push(TruthLine { rect, font: font.to_string(), bold: *bold == "1", italic: *italic == "1", size });
    }
    Some((dpi, lines))
}

/// A source font's kind: 0 sans, 1 serif, 2 monospaced; `None` for scripts and CJK faces.
fn font_kind(font: &str) -> Option<usize> {
    let f = font.to_lowercase();
    if ["courier", "consolas", "cousine", "mono"].iter().any(|k| f.contains(k)) {
        Some(2)
    } else if ["times", "georgia", "cambria", "garamond", "palatino", "book", "caladea", "tinos", "serif"].iter().any(|k| f.contains(k)) {
        Some(1)
    } else if ["arial", "helvetica", "calibri", "trebuchet", "aptos", "segoeui", "verdana", "tahoma", "comic", "carlito", "arimo"]
        .iter()
        .any(|k| f.contains(k))
    {
        Some(0)
    } else {
        None
    }
}

fn iou(a: [f64; 4], b: [f64; 4]) -> f64 {
    let ix = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let iy = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    let inter = ix * iy;
    let area = |r: [f64; 4]| (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0);
    let u = area(a) + area(b) - inter;
    if u > 0.0 { inter / u } else { 0.0 }
}

/// Ink statistics of a region of a grey page image: edge sharpness (90th percentile gradient
/// over the contrast), ink density (how dark the ink pixels are, as a share of the contrast),
/// ink grain (standard deviation in the ink's core, over the contrast) and the paper and ink
/// levels.
#[derive(Clone, Copy, Debug, Default)]
struct InkStats {
    sharp: f64,
    density: f64,
    grain: f64,
    paper: f64,
    ink: f64,
}

fn ink_stats(g: &[u8], w: usize, h: usize, r: [usize; 4]) -> Option<InkStats> {
    let [x0, y0, x1, y1] = r;
    let (x1, y1) = (x1.min(w.saturating_sub(1)), y1.min(h.saturating_sub(1)));
    if x1 <= x0 + 2 || y1 <= y0 + 2 {
        return None;
    }
    let mut v: Vec<u8> = (y0..=y1).flat_map(|y| (x0..=x1).map(move |x| g[y * w + x])).collect();
    v.sort_unstable();
    let paper = f64::from(v[v.len() * 9 / 10]);
    let ink = f64::from(v[v.len() * 3 / 100]);
    let contrast = paper - ink;
    if contrast < 30.0 {
        return None;
    }
    let (mut dens, mut n_ink, mut core) = (0.0, 0usize, Vec::new());
    let mut grads = Vec::new();
    for y in y0 + 1..y1 {
        for x in x0 + 1..x1 {
            let l = f64::from(g[y * w + x]);
            if l < paper - 0.5 * contrast {
                dens += (paper - l) / contrast;
                n_ink += 1;
            }
            if l < paper - 0.75 * contrast {
                core.push(l);
            }
            let gx = (f64::from(g[y * w + x + 1]) - f64::from(g[y * w + x - 1])) / 2.0;
            let gy = (f64::from(g[(y + 1) * w + x]) - f64::from(g[(y - 1) * w + x])) / 2.0;
            let m = gx.hypot(gy);
            if m > 0.05 * contrast {
                grads.push(m);
            }
        }
    }
    if n_ink < 10 || grads.len() < 10 {
        return None;
    }
    grads.sort_by(f64::total_cmp);
    let mean = core.iter().sum::<f64>() / core.len().max(1) as f64;
    let sd = (core.iter().map(|c| (c - mean).powi(2)).sum::<f64>() / core.len().max(1) as f64).sqrt();
    Some(InkStats { sharp: grads[grads.len() * 9 / 10] / contrast, density: dens / n_ink as f64, grain: sd / contrast, paper, ink })
}

/// How "pasted on" an edited word looks next to its neighbours: the mean absolute log ratio of
/// edge sharpness, ink density and ink grain (0 when they read alike).
fn pasted_on(e: &InkStats, n: &InkStats) -> f64 {
    let lr = |a: f64, b: f64| ((a + 0.01) / (b + 0.01)).ln().abs();
    (lr(e.sharp, n.sharp) + lr(e.density, n.density) + lr(e.grain, n.grain)) / 3.0
}

fn mean_stats(v: &[InkStats]) -> Option<InkStats> {
    if v.is_empty() {
        return None;
    }
    let n = v.len() as f64;
    Some(InkStats {
        sharp: v.iter().map(|s| s.sharp).sum::<f64>() / n,
        density: v.iter().map(|s| s.density).sum::<f64>() / n,
        grain: v.iter().map(|s| s.grain).sum::<f64>() / n,
        paper: v.iter().map(|s| s.paper).sum::<f64>() / n,
        ink: v.iter().map(|s| s.ink).sum::<f64>() / n,
    })
}

/// User-space box → pixel box of a page rendered at `k` pixels per point, `page_h` points tall.
fn to_px_box(r: [f64; 4], k: f64, page_h: f64, pad: f64) -> [usize; 4] {
    let c = |v: f64| v.max(0.0) as usize;
    [c((r[0] - pad) * k), c((page_h - r[3] - pad) * k), c((r[2] + pad) * k), c((page_h - r[1] + pad) * k)]
}

/// The word's letters reversed, keeping its pattern of capitals.
fn reversed_word(w: &str) -> String {
    w.chars()
        .zip(w.chars().rev())
        .flat_map(|(a, b)| if a.is_uppercase() { b.to_uppercase().collect::<Vec<_>>() } else { b.to_lowercase().collect() })
        .collect()
}

/// The report for M10 (scan2): on the corpus scans (`SCAN2_CORPUS`, truth TSVs in
/// `SCAN2_TRUTH`), the serif/sans, italic and bold decisions against the source fonts, and the
/// "pasted-on" score of an edited word drawn as outlines (vector) and into the scan (raster).
/// Crops (original, vector, raster) go to `SCAN2_OUT/crops`; recognised PDFs are cached in
/// `SCAN2_OUT/ocr`.
#[test]
#[ignore = "corpus report: set SCAN2_CORPUS, SCAN2_TRUTH and SCAN2_OUT"]
fn scan_corpus_report() {
    use pdfcraft_edit::{BlockStyle, ScanInk};
    let Some(_ocr) = ocr_engine() else { return };
    let (Some(dir), Some(truth_dir), Some(out)) = (std::env::var_os("SCAN2_CORPUS"), std::env::var_os("SCAN2_TRUTH"), std::env::var_os("SCAN2_OUT"))
    else {
        eprintln!("skipped: SCAN2_CORPUS / SCAN2_TRUTH / SCAN2_OUT not set");
        return;
    };
    let (dir, truth_dir, out) = (std::path::PathBuf::from(dir), std::path::PathBuf::from(truth_dir), std::path::PathBuf::from(out));
    std::fs::create_dir_all(out.join("ocr")).unwrap();
    std::fs::create_dir_all(out.join("crops")).unwrap();
    let only = std::env::var("SCAN2_ONLY").ok();
    let verbose = std::env::var_os("SCAN2_VERBOSE").is_some();
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".pdf").map(str::to_string))
        .filter(|n| truth_dir.join(format!("{n}.tsv")).is_file())
        .filter(|n| only.as_deref().is_none_or(|o| o.split(',').any(|x| x == n)))
        .collect();
    names.sort();
    // Truth kind (sans, serif, mono) × decision (sans, serif); italic and bold, truth × decision.
    let mut serif = [[0usize; 2]; 3];
    let mut italic = [[0usize; 2]; 2];
    let mut bold = [[0usize; 2]; 2];
    // Fixed pitch: truth (proportional, mono) × decision; family: lines whose source font has a
    // look-alike, and those whose matched family has the same one.
    let mut mono = [[0usize; 2]; 2];
    let (mut fam_n, mut fam_ok) = (0usize, 0usize);
    let mut fam_confusion: std::collections::BTreeMap<(String, String), usize> = Default::default();
    let mut pasted: Vec<(String, f64, f64, f64, u128, u128, bool)> = Vec::new();
    // Size: per line, the log ratio of the measured size over the truth's (and which line).
    let mut sizes: Vec<(f64, f64, String)> = Vec::new();
    let mut false_bold: Vec<String> = Vec::new();
    for name in &names {
        let Some((dpi, truth)) = read_truth(&truth_dir.join(format!("{name}.tsv"))) else { continue };
        let cached = out.join("ocr").join(format!("{name}.pdf"));
        let bytes = if cached.is_file() {
            Arc::new(std::fs::read(&cached).unwrap())
        } else {
            let mut s = Session::new().with_clock(|| 1_700_000_000);
            let id = s.open("scan.pdf", None, Arc::new(std::fs::read(dir.join(format!("{name}.pdf"))).unwrap()), None).unwrap();
            if s.recognize_text(id, &[0], ocr::OcrSettings { dpi: dpi as f32, ..Default::default() }).is_err() {
                continue;
            }
            let b = s.save_bytes(id).unwrap();
            std::fs::write(&cached, b.as_slice()).unwrap();
            b
        };
        let doc = pdfcraft_cos::Document::open(bytes.clone()).unwrap();
        let lines = pdfcraft_edit::text_lines(&doc, 0).unwrap_or_default();
        let mut usable = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            if !l.scanned {
                continue;
            }
            let Some(t) = truth.iter().max_by(|a, b| iou(a.rect, l.rect).total_cmp(&iou(b.rect, l.rect))) else { continue };
            if iou(t.rect, l.rect) < 0.3 {
                continue;
            }
            let Ok(look) = pdfcraft_edit::scan_look(&doc, 0, i) else { continue };
            let it = t.italic || t.font.contains("Italic") || t.font.contains("Oblique");
            italic[usize::from(it)][usize::from(look.italic)] += 1;
            let tb = t.bold || t.font.contains("Bold");
            bold[usize::from(tb)][usize::from(look.weight == pdfcraft_edit::Weight::Bold)] += 1;
            if !tb && look.weight == pdfcraft_edit::Weight::Bold {
                false_bold.push(format!(
                    "{name}#{i} {:?} truth {} | stroke/xh {:.4} face {:?} family {:?} dpi {:.0} blur {:.2}",
                    l.text.chars().take(40).collect::<String>(),
                    t.font,
                    look.stroke_xh,
                    look.face_stroke,
                    look.family,
                    look.dpi,
                    look.blur
                ));
            }
            if let Some(ts) = t.size.filter(|_| look.size.is_finite() && look.size > 0.0) {
                let o = |v: Option<f64>| v.map_or(f64::NAN, |v| v / ts);
                if verbose {
                    eprintln!(
                        "SIZEFROM	{name}	{i}	{dpi}	{ts:.3}	{:.4}	{:.4}	{:.4}	{:.4}	{}",
                        look.size / ts,
                        o(look.size_from[0]),
                        o(look.size_from[1]),
                        o(look.size_from[2]),
                        l.text.chars().take(40).collect::<String>()
                    );
                }
                sizes.push((
                    (look.size / ts).ln(),
                    dpi,
                    format!("{name}#{i} {:?} truth {ts:.2} got {:.2}", l.text.chars().take(40).collect::<String>(), look.size),
                ));
            }
            if let Some(k) = font_kind(&t.font) {
                serif[k][usize::from(look.serif)] += 1;
                mono[usize::from(k == 2)][usize::from(look.monospace)] += 1;
                usable.push(i);
            }
            let truth_alike = pdfcraft_fonts::faces::look_alike_family(&t.font);
            if let Some(ta) = truth_alike.filter(|_| font_kind(&t.font).is_some()) {
                fam_n += 1;
                let got = look.family.as_deref().and_then(pdfcraft_fonts::faces::look_alike_family).unwrap_or("-");
                fam_ok += usize::from(got == ta);
                *fam_confusion.entry((ta.to_string(), got.to_string())).or_default() += 1;
            }
            if verbose {
                eprintln!(
                    "  {name} line {i} {:?} truth {} italic={it} | serif {} italic {} slant {:.1} bold {:?} blur {:.2} dpi {:.0}",
                    l.text, t.font, look.serif, look.italic, look.slant, look.weight, look.blur, look.dpi
                );
                eprintln!(
                    "FEAT	{name}	{}	{}	{}	{}	{}	{}	{:.4}	{:.3}	{:.0}	{:.2}	{}",
                    t.font,
                    font_kind(&t.font).map_or(-1, |k| k as i64),
                    usize::from(t.bold || t.font.contains("Bold")),
                    usize::from(it),
                    look.feet.unwrap_or(-1.0),
                    look.contrast.unwrap_or(-1.0),
                    look.stroke,
                    look.slant,
                    look.dpi,
                    look.blur,
                    l.text.chars().count()
                );
                let fams: Vec<String> = look
                    .families
                    .iter()
                    .map(|f| {
                        let o = |v: Option<f64>| v.unwrap_or(f64::NAN);
                        format!("{}:{:.4}:{:.4}:{:.4}:{:.4}:{:.4}", f.name, f.width, f.spread, o(f.shape), o(f.letters), o(f.stretch))
                    })
                    .collect();
                eprintln!(
                    "WEIGHT	{name}	{i}	{}	{:.5}	{:.5}	{:.5}	{:.4}	{:.0}	{}",
                    usize::from(t.bold || t.font.contains("Bold")),
                    look.stroke_xh,
                    look.face_stroke.map_or(f64::NAN, |f| f[0]),
                    look.face_stroke.map_or(f64::NAN, |f| f[1]),
                    look.page_weight.unwrap_or(f64::NAN),
                    look.dpi,
                    usize::from(look.weight == pdfcraft_edit::Weight::Bold)
                );
                eprintln!(
                    "FAM	{name}	{i}	{}	{}	{:.4}	{:.4}	{:.4}	{}",
                    t.font,
                    look.serif,
                    look.stroke_xh,
                    look.face_stroke.map_or(f64::NAN, |f| f[0]),
                    look.face_stroke.map_or(f64::NAN, |f| f[1]),
                    fams.join("	")
                );
            }
        }
        // Pasted-on: the middle word of up to two lines of three or more words, letters reversed.
        let k = dpi / 72.0;
        let mut done = 0;
        // SCAN2_NOPASTE: the style decisions only.
        let paste = std::env::var_os("SCAN2_NOPASTE").is_none();
        for &i in usable.iter().filter(|_| paste) {
            if done >= 2 {
                break;
            }
            let l = &lines[i];
            let words: Vec<&str> = l.text.split_whitespace().collect();
            if words.len() < 3 {
                continue;
            }
            let wi = words.len() / 2;
            let Some(w) = words.get(wi).filter(|w| w.chars().count() >= 4 && w.chars().all(char::is_alphabetic)) else { continue };
            let new = reversed_word(w);
            let auto_raster = pdfcraft_edit::scan_look(&doc, 0, i).is_ok_and(|l| l.scan_matched);
            // Word boxes along the line by their share of its characters.
            let total: usize = words.iter().map(|w| w.chars().count() + 1).sum();
            let span = l.rect[2] - l.rect[0];
            let mut at = 0usize;
            let mut boxes = Vec::new();
            for ww in &words {
                let n = ww.chars().count();
                let x0 = l.rect[0] + span * at as f64 / total as f64;
                let x1 = l.rect[0] + span * (at + n) as f64 / total as f64;
                boxes.push([x0, l.rect[1], x1, l.rect[3]]);
                at += n + 1;
            }
            let render_grey = |b: &Arc<Vec<u8>>| -> (usize, usize, Vec<u8>) {
                let (w, h, rgba) = render(b, 0, dpi);
                (w as usize, h as usize, grey(&rgba))
            };
            let (w0, h0, orig) = render_grey(&bytes);
            let page_h = h0 as f64 / k;
            let mut results = Vec::new();
            let mut crops = vec![orig.clone()];
            for ink in [ScanInk::Vector, ScanInk::Raster] {
                let mut d = pdfcraft_cos::Document::open(bytes.clone()).unwrap();
                let t = Instant::now();
                let r = pdfcraft_edit::edit_scanned(&mut d, 0, i, Some(wi), &new, &BlockStyle { scan_ink: Some(ink), ..Default::default() });
                let ms = t.elapsed().as_millis();
                if let Err(e) = r {
                    eprintln!("  {name} line {i}: {ink:?} edit failed: {e}");
                    results.clear();
                    break;
                }
                let b = Arc::new(pdfcraft_cos::write_incremental(&d, &pdfcraft_cos::SaveOptions::default()).unwrap());
                let (w, h, g) = render_grey(&b);
                let edited = ink_stats(&g, w, h, to_px_box(boxes[wi], k, page_h, 1.0));
                let neigh: Vec<InkStats> = boxes
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != wi)
                    .filter_map(|(_, bx)| ink_stats(&g, w, h, to_px_box(*bx, k, page_h, 1.0)))
                    .collect();
                match (edited, mean_stats(&neigh)) {
                    (Some(e), Some(n)) => results.push((pasted_on(&e, &n), ms, e, n)),
                    _ => {
                        results.clear();
                        break;
                    }
                }
                crops.push(g);
            }
            let [(pv, tv, ev, nv), (pr, tr, er, nr)] = results.as_slice() else { continue };
            eprintln!(
                "PASTED {name} line {i} {w:?}->{new:?}: vector {pv:.3} (sharp {:.2}/{:.2} dens {:.2}/{:.2} grain {:.3}/{:.3}) | raster {pr:.3} (sharp {:.2}/{:.2} dens {:.2}/{:.2} grain {:.3}/{:.3})",
                ev.sharp, nv.sharp, ev.density, nv.density, ev.grain, nv.grain, er.sharp, nr.sharp, er.density, nr.density, er.grain, nr.grain
            );
            pasted.push((format!("{name}#{i}"), *pv, *pr, dpi, *tv, *tr, auto_raster));
            // Crop: the line, padded; original, vector and raster stacked.
            let [x0, y0, x1, y1] = to_px_box(l.rect, k, page_h, 6.0);
            let (x1, y1) = (x1.min(w0 - 1), y1.min(h0 - 1));
            let cw = x1 - x0 + 1;
            let mut img = Vec::new();
            for (n, g) in crops.iter().enumerate() {
                if n > 0 {
                    img.extend(std::iter::repeat_n(128u8, cw * 2));
                }
                for y in y0..=y1 {
                    img.extend_from_slice(&g[y * w0 + x0..=y * w0 + x1]);
                }
            }
            let total_h = (img.len() / cw) as u32;
            std::fs::write(out.join("crops").join(format!("{name}-{i}.png")), png_grey(cw as u32, total_h, &img)).unwrap();
            done += 1;
        }
    }
    let both = |r: &[usize; 2]| r[0] + r[1];
    eprintln!("SERIF confusion (rows truth sans/serif/mono, cols decided sans/serif): {serif:?}");
    let correct = serif[0][0] + serif[1][1];
    let n = both(&serif[0]) + both(&serif[1]);
    eprintln!("SERIF accuracy on sans+serif lines: {correct}/{n} = {:.3}", correct as f64 / n.max(1) as f64);
    eprintln!("ITALIC confusion (rows truth upright/italic, cols decided upright/italic): {italic:?}");
    eprintln!("ITALIC accuracy: {:.3}", (italic[0][0] + italic[1][1]) as f64 / (both(&italic[0]) + both(&italic[1])).max(1) as f64);
    eprintln!("BOLD confusion (rows truth regular/bold, cols decided regular/bold): {bold:?}");
    for f in &false_bold {
        eprintln!("FALSEBOLD {f}");
    }
    if !sizes.is_empty() {
        let mut abs: Vec<f64> = sizes.iter().map(|s| s.0.abs()).collect();
        abs.sort_by(f64::total_cmp);
        let n = abs.len() as f64;
        let bias = sizes.iter().map(|s| s.0).sum::<f64>() / n;
        let within = |k: f64| abs.iter().filter(|a| **a <= k).count() as f64 / n;
        eprintln!(
            "SIZE error (|ln measured/truth|) over {} lines: mean {:.3}, median {:.3}, bias {bias:+.3}, within 5% {:.3}, within 10% {:.3}",
            abs.len(),
            abs.iter().sum::<f64>() / n,
            abs.get(abs.len() / 2).copied().unwrap_or(0.0),
            within(0.05),
            within(0.10)
        );
        let mut by_dpi: std::collections::BTreeMap<i64, Vec<f64>> = Default::default();
        for s in &sizes {
            by_dpi.entry(s.1 as i64).or_default().push(s.0);
        }
        for (d, v) in &by_dpi {
            let n = v.len() as f64;
            eprintln!(
                "SIZE  dpi {d:>4}: {} lines, mean |err| {:.3}, bias {:+.3}",
                v.len(),
                v.iter().map(|e| e.abs()).sum::<f64>() / n,
                v.iter().sum::<f64>() / n
            );
        }
        let mut worst: Vec<&(f64, f64, String)> = sizes.iter().collect();
        worst.sort_by(|a, b| b.0.abs().total_cmp(&a.0.abs()));
        for w in worst.iter().take(25) {
            eprintln!("SIZE  worst {:+.3} {}", w.0, w.2);
        }
    }
    eprintln!("MONO confusion (rows truth proportional/mono, cols decided proportional/mono): {mono:?}");
    eprintln!("FAMILY match (same look-alike as the source font): {fam_ok}/{fam_n} = {:.3}", fam_ok as f64 / fam_n.max(1) as f64);
    for ((t, g), n) in &fam_confusion {
        eprintln!("FAMILY  {t:<20} -> {g:<20} {n}");
    }
    if !pasted.is_empty() {
        let n = pasted.len() as f64;
        let (mv, mr) = (pasted.iter().map(|p| p.1).sum::<f64>() / n, pasted.iter().map(|p| p.2).sum::<f64>() / n);
        let ma = pasted.iter().map(|p| if p.6 { p.2 } else { p.1 }).sum::<f64>() / n;
        let picked = pasted.iter().filter(|p| p.6).count();
        eprintln!("PASTED-ON mean over {} edits: vector {mv:.3}, raster {mr:.3}, auto {ma:.3} (raster chosen for {picked})", pasted.len());
        let med = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v.get(v.len() / 2).copied().unwrap_or(0.0)
        };
        eprintln!(
            "PASTED-ON median: vector {:.3}, raster {:.3}, auto {:.3}",
            med(pasted.iter().map(|p| p.1).collect()),
            med(pasted.iter().map(|p| p.2).collect()),
            med(pasted.iter().map(|p| if p.6 { p.2 } else { p.1 }).collect())
        );
        for p in &pasted {
            eprintln!(
                "PASTED  {:<48} dpi {:>4} vector {:.3} raster {:.3} auto={} ({} ms / {} ms)",
                p.0,
                p.3,
                p.1,
                p.2,
                if p.6 { "raster" } else { "vector" },
                p.4,
                p.5
            );
        }
    }
}
