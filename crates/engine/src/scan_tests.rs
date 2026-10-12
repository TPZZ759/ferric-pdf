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
    let t = Instant::now();
    s.apply(id, edit).unwrap();
    let ms = t.elapsed().as_millis();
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
