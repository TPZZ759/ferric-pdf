//! Editing text on synthetic scans: a page that is one image of "letters" (stems of a known
//! size), with an invisible text layer laid over it the way Scan & OCR writes one.

use std::sync::Arc;

use pdfcraft_cos::{Document, Object, SaveOptions, write_incremental};

use super::*;

/// Paper and ink grey levels of the synthetic scans.
const PAPER: u8 = 235;
const INK: u8 = 25;

/// A word on the synthetic scan: its text and box in image pixels `[left, top, right, bottom]`.
struct Word {
    text: &'static str,
    px: [f64; 4],
}

/// The synthetic scan's pixels: `w × h` grey, letters drawn for `words` (stems 4 px wide every
/// 12 px, x-height 20 px above the baseline 6 px over the box bottom, an ascender every 48 px).
fn draw(w: usize, h: usize, words: &[Word], grain: u8) -> Vec<u8> {
    let mut rng = Rng::new(11);
    let mut px: Vec<u8> = (0..w * h).map(|_| PAPER.saturating_sub((rng.next() % (u64::from(grain) * 2 + 1)) as u8).saturating_add(grain)).collect();
    for word in words {
        let [l, _, r, b] = word.px.map(|v| v as usize);
        let base = b - 6;
        for x in l + 4..r - 4 {
            if (x - l) % 12 >= 4 {
                continue;
            }
            let top = if (x - l) % 48 < 4 { base - 30 } else { base - 20 };
            for y in top..base {
                if let Some(p) = px.get_mut(y * w + x) {
                    *p = INK;
                }
            }
        }
    }
    px
}

fn num(v: f64) -> String {
    format!("{v:.4}")
}

/// The invisible text layer over `words` (as `pdfcraft_ocr::text_layer` writes it), for an
/// image drawn at `scale` points per pixel with its top-left at (0, `page_h`).
fn ocr_layer(words: &[Word], scale: f64, page_h: f64) -> String {
    let mut out = String::from("/OCR BMC\nBT\n3 Tr\n/PCHelv 1 Tf\n");
    for w in words {
        let [l, t, r, b] = w.px;
        let (ox, oy) = (l * scale, page_h - b * scale);
        let (across, up) = ((r - l) * scale, (b - t) * scale);
        let em = up / 0.93;
        let width = pdfcraft_fonts::helvetica_width(w.text, 1.0);
        out.push_str(&format!("{} 0 0 {} {} {} Tm ({}) Tj\n", num(across / width), num(em), num(ox), num(oy + em * 0.21), w.text));
    }
    out.push_str("ET\nEMC\n");
    out
}

/// A one-page PDF: `image` (an image XObject dictionary body and its stream bytes) drawn over
/// the whole `page_w × page_h` page, the OCR layer on top.
fn scan_pdf(page: (f64, f64), image_dict: &str, image: &[u8], draw_op: &str, layer: &str, extra: &[(String, Vec<u8>)]) -> Document {
    // A recognised layer is stamped the way Scan & OCR adds it (its own stream after the page's,
    // outside the q … Q put around them); other content goes in the page's stream.
    let ocr = layer.starts_with("/OCR");
    let content = if ocr { format!("q {draw_op} /Im0 Do Q\n") } else { format!("q {draw_op} /Im0 Do Q\n{layer}") };
    let mut objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /XObject << /Im0 5 0 R >> /Font << /PCHelv 6 0 R >> >> /Contents 4 0 R >>",
            page.0, page.1
        )
        .into_bytes(),
        [format!("<< /Length {} >>\nstream\n", content.len()).into_bytes(), content.into_bytes(), b"\nendstream".to_vec()].concat(),
        [format!("<< {image_dict} /Length {} >>\nstream\n", image.len()).into_bytes(), image.to_vec(), b"\nendstream".to_vec()].concat(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
    ];
    for (dict, data) in extra {
        objs.push([format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes(), data.clone(), b"\nendstream".to_vec()].concat());
    }
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    let mut doc = Document::open(Arc::new(out)).unwrap();
    if ocr {
        crate::stamp_invisible_text(&mut doc, 0, "OCR", layer.as_bytes().to_vec(), &[]).unwrap();
    }
    doc
}

fn two_lines() -> Vec<Word> {
    vec![
        Word { text: "Hello", px: [40.0, 34.0, 140.0, 76.0] },
        Word { text: "world", px: [160.0, 34.0, 260.0, 76.0] },
        Word { text: "Second", px: [40.0, 104.0, 150.0, 146.0] },
        Word { text: "line", px: [170.0, 104.0, 230.0, 146.0] },
    ]
}

/// A 600 × 200 grey scan on a 300 × 100 pt page (144 dpi), Flate-compressed.
fn flate_scan(grain: u8) -> (Document, Vec<u8>) {
    let words = two_lines();
    let px = draw(600, 200, &words, grain);
    let data = pdfcraft_filters::encode_flate(&px);
    let doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &data,
        "300 0 0 100 0 0 cm",
        &ocr_layer(&words, 0.5, 100.0),
        &[],
    );
    (doc, px)
}

/// The page image's pixels (grey or RGB, decoded) after an edit.
fn image_pixels(doc: &Document) -> (Raster, Dict) {
    let img = crate::images::page_images(doc, 0).unwrap().into_iter().find(|i| !i.is_form).unwrap();
    let obj = doc.get(img.object.unwrap());
    let Object::Stream(s) = &*obj else { panic!("not a stream") };
    (Raster::load(doc, s).unwrap(), s.dict.clone())
}

fn reopen(doc: &Document) -> Document {
    let bytes = write_incremental(doc, &SaveOptions::default()).unwrap();
    hayro_syntax::Pdf::new(bytes.clone()).expect("parses");
    Document::open(Arc::new(bytes)).unwrap()
}

/// The largest difference between two grey images inside and outside the pixel box `b`.
fn diff(a: &[u8], b: &[u8], w: usize, inside_box: [usize; 4]) -> (u8, u8) {
    let (mut inside, mut outside) = (0u8, 0u8);
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        let d = x.abs_diff(*y);
        let (px, py) = (i % w, i / w);
        if (inside_box[0]..=inside_box[2]).contains(&px) && (inside_box[1]..=inside_box[3]).contains(&py) {
            inside = inside.max(d);
        } else {
            outside = outside.max(d);
        }
    }
    (inside, outside)
}

#[test]
fn recognised_lines_over_a_scan_are_marked_scanned() {
    let (doc, _) = flate_scan(0);
    let lines = crate::text_lines(&doc, 0).unwrap();
    let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, ["Hello world", "Second line"]);
    assert!(lines.iter().all(|l| l.scanned), "{lines:?}");
    let blocks = crate::text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.len(), 1, "the two lines are one paragraph: {blocks:?}");
    assert!(blocks[0].scanned);
    // Visible text over the same scan is not scanned text.
    let words = two_lines();
    let px = pdfcraft_filters::encode_flate(&draw(600, 200, &words, 0));
    let plain = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &px,
        "300 0 0 100 0 0 cm",
        "BT /PCHelv 12 Tf 30 60 Td (Hi) Tj ET",
        &[],
    );
    let plain = crate::text_lines(&plain, 0).unwrap();
    assert_eq!(plain.len(), 1);
    assert!(!plain[0].scanned);
}

#[test]
fn the_look_of_a_scanned_line_is_measured() {
    let (doc, _) = flate_scan(4);
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let look = scan_look(&doc, 0, 0).unwrap();
    // Paper 235 ± 4, ink 25.
    assert!((look.background[0] * 255.0 - 235.0).abs() < 4.0, "{look:?}");
    assert!(look.ink[0] * 255.0 < 40.0, "{look:?}");
    // Baseline 6 px above the box bottom (y = 70 px → 65 pt); ascenders 30 px (15 pt) over a
    // 0.72 em capital height: about 20.8 pt.
    assert!((look.baseline[1] - 65.0).abs() < 1.0, "{look:?}");
    assert!((look.size - 20.8).abs() < 1.5, "{look:?}");
    // Stems 4 px of a 41.7 px size: about 0.096, regular; no serifs.
    assert_eq!(look.weight, Weight::Regular, "{look:?}");
    assert!(!look.serif);
    assert!(look.angle.abs() < 0.5);
    assert!(look.grain > 1.0 && look.grain < 6.0, "{look:?}");
}

#[test]
fn editing_a_scanned_line_repaints_the_scan_and_draws_real_text() {
    let (mut doc, before) = flate_scan(3);
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let old_image = crate::images::page_images(&doc, 0).unwrap()[0].object;
    let edit = crate::replace_line(&mut doc, 0, 0, "Goodbye moon").unwrap();
    assert_eq!(edit.substituted.as_deref(), Some("Helvetica"));
    let doc = reopen(&doc);
    // The image is a new object under the same name, still grey Flate.
    let (after, dict) = image_pixels(&doc);
    assert_ne!(crate::images::page_images(&doc, 0).unwrap()[0].object, old_image);
    assert_eq!(dict.name(b"Filter"), Some(&b"FlateDecode"[..]));
    assert_eq!((after.w, after.h, after.n), (600, 200, 1));
    // The first line's letters are gone; nothing outside its box changed.
    let (inside, outside) = diff(&before, &after.data, 600, [30, 20, 275, 82]);
    assert!(inside > 100, "the old letters were erased");
    assert_eq!(outside, 0, "pixels outside the edited line changed");
    for y in 40..70 {
        for x in 44..256 {
            assert!(after.data[y * 600 + x] > 200, "ink left at {x},{y}");
        }
    }
    // The second line is untouched.
    assert_eq!(after.data[130 * 600 + 52], INK);
    // The new text is visible page text; the old invisible words are gone.
    let lines = crate::text_lines(&doc, 0).unwrap();
    let texts: Vec<(&str, bool)> = lines.iter().map(|l| (l.text.as_str(), l.scanned)).collect();
    assert!(texts.contains(&("Goodbye moon", false)), "{texts:?}");
    assert!(texts.contains(&("Second line", true)), "{texts:?}");
    assert!(!texts.iter().any(|t| t.0.contains("Hello")), "{texts:?}");
    let new = lines.iter().find(|l| l.text == "Goodbye moon").unwrap();
    assert!((new.origin_baseline() - 65.0).abs() < 1.0, "{new:?}");
    assert!((new.size - 20.8).abs() < 1.5, "{new:?}");
    assert!(!new.invisible);
}

#[test]
fn editing_one_word_leaves_the_rest_of_the_line() {
    let (mut doc, before) = flate_scan(0);
    pdfcraft_fonts::faces::override_on_this_thread(None);
    crate::replace_word(&mut doc, 0, 0, 1, "earth").unwrap();
    let (after, _) = image_pixels(&doc);
    // "Hello" (x 40–140) keeps its pixels; "world" (160–260) is erased.
    let (inside, outside) = diff(&before, &after.data, 600, [148, 20, 275, 82]);
    assert!(inside > 100);
    assert_eq!(outside, 0);
    let lines = crate::text_lines(&doc, 0).unwrap();
    let texts: Vec<(&str, bool)> = lines.iter().map(|l| (l.text.as_str(), l.scanned)).collect();
    assert!(texts.contains(&("Hello", true)) && texts.contains(&("earth", false)), "{texts:?}");
    // A word that doesn't exist is refused.
    assert!(crate::replace_word(&mut doc, 0, 1, 7, "x").is_err());
}

#[test]
fn a_long_word_takes_the_rest_of_its_line_along() {
    let (mut doc, _) = flate_scan(0);
    pdfcraft_fonts::faces::override_on_this_thread(None);
    crate::replace_word(&mut doc, 0, 0, 0, "Extraordinarily").unwrap();
    let lines = crate::text_lines(&doc, 0).unwrap();
    let texts: Vec<(&str, bool)> = lines.iter().map(|l| (l.text.as_str(), l.scanned)).collect();
    assert!(texts.contains(&("Extraordinarily world", false)), "{texts:?}");
}

#[test]
fn editing_a_scanned_paragraph_rewraps_it_and_erases_every_line() {
    let (mut doc, before) = flate_scan(0);
    pdfcraft_fonts::faces::override_on_this_thread(None);
    crate::replace_block(&mut doc, 0, 0, "One two three four five six").unwrap();
    let (after, _) = image_pixels(&doc);
    let (_, outside) = diff(&before, &after.data, 600, [30, 20, 275, 152]);
    assert_eq!(outside, 0);
    assert!(after.data.iter().all(|v| *v > 200), "all the old ink is gone");
    let lines = crate::text_lines(&doc, 0).unwrap();
    assert!(lines.iter().all(|l| !l.scanned));
    let text: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    assert!(text.len() >= 2, "rewrapped to the paragraph's width: {text:?}");
    assert_eq!(text.join(" "), "One two three four five six");
    // Lines keep the paragraph's spacing (70 px = 35 pt).
    let gap = lines[0].origin_baseline() - lines[1].origin_baseline();
    assert!((gap - 35.0).abs() < 1.5, "{gap}");
}

#[test]
fn a_jpeg_scan_stays_a_jpeg() {
    let words = two_lines();
    let px = draw(600, 200, &words, 2);
    let mut jpg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 92).encode(&px, 600, 200, image::ExtendedColorType::L8).unwrap();
    let mut doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /DCTDecode",
        &jpg,
        "300 0 0 100 0 0 cm",
        &ocr_layer(&words, 0.5, 100.0),
        &[],
    );
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let (before, _) = image_pixels(&doc);
    crate::replace_line(&mut doc, 0, 1, "Changed").unwrap();
    let doc = reopen(&doc);
    let (after, dict) = image_pixels(&doc);
    assert_eq!(dict.name(b"Filter"), Some(&b"DCTDecode"[..]));
    let (_, outside) = diff(&before.data, &after.data, 600, [30, 95, 245, 152]);
    // Re-encoding a JPEG at quality 90 changes pixels a little everywhere.
    assert!(outside < 24, "{outside}");
    for y in 112..140 {
        for x in 46..226 {
            assert!(after.data[y * 600 + x] > 160, "ink left at {x},{y}: {}", after.data[y * 600 + x]);
        }
    }
}

#[test]
fn an_inverted_image_with_a_soft_mask_keeps_its_decode_and_mask() {
    let words = two_lines();
    // Stored inverted (0 = paper), shown upright through /Decode [1 0].
    let px: Vec<u8> = draw(600, 200, &words, 0).iter().map(|v| 255 - v).collect();
    let mask = vec![255u8; 600 * 200];
    let mut doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Decode [1 0] /SMask 7 0 R",
        &px,
        "300 0 0 100 0 0 cm",
        &ocr_layer(&words, 0.5, 100.0),
        &[("/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8".into(), mask)],
    );
    pdfcraft_fonts::faces::override_on_this_thread(None);
    crate::replace_line(&mut doc, 0, 0, "New").unwrap();
    let (after, dict) = image_pixels(&doc);
    assert!(matches!(dict.get(b"SMask"), Some(Object::Ref(r)) if r.num == 7), "{dict:?}");
    assert!(dict.get(b"Decode").is_some());
    // Erased to the stored paper value (0), not to 235.
    assert_eq!(after.data[60 * 600 + 44], 255 - PAPER);
    assert_eq!(after.data[130 * 600 + 52], 255 - INK, "the other line is untouched");
}

#[test]
fn a_scaled_and_offset_bilevel_scan_is_edited_in_its_own_pixels() {
    let words = two_lines();
    // 1-bit, 1 = paper, drawn at 0.4 pt per pixel with an offset (240 × 80 pt at 50, 20).
    let grey = draw(600, 200, &words, 0);
    let bits: Vec<u8> = grey.iter().map(|v| u8::from(*v > 128)).collect();
    let mut packed = vec![0u8; 75 * 200];
    for (i, b) in bits.iter().enumerate() {
        let (x, y) = (i % 600, i / 600);
        packed[y * 75 + x / 8] |= b << (7 - x % 8);
    }
    let layer = {
        // The words placed through the image's own placement.
        let mut l = String::from("/OCR BMC\nBT\n3 Tr\n/PCHelv 1 Tf\n");
        for w in &words {
            let [x0, t, x1, b] = w.px;
            let (ox, oy) = (50.0 + x0 * 0.4, 20.0 + (200.0 - b) * 0.4);
            let em = (b - t) * 0.4 / 0.93;
            let width = pdfcraft_fonts::helvetica_width(w.text, 1.0);
            l.push_str(&format!("{} 0 0 {} {} {} Tm ({}) Tj\n", num((x1 - x0) * 0.4 / width), num(em), num(ox), num(oy + em * 0.21), w.text));
        }
        l.push_str("ET\nEMC\n");
        l
    };
    let mut doc = scan_pdf(
        (350.0, 120.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 1",
        &packed,
        "240 0 0 80 50 20 cm",
        &layer,
        &[],
    );
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let look = scan_look(&doc, 0, 0).unwrap();
    assert!((look.size - 30.0 * 0.4 / 0.72).abs() < 1.0, "{look:?}");
    crate::replace_line(&mut doc, 0, 0, "Bits").unwrap();
    let (after, dict) = image_pixels(&doc);
    assert_eq!(dict.int(b"BitsPerComponent"), Some(1));
    assert_eq!(after.bpc, 1);
    let (_, outside) = diff(&bits, &after.data, 600, [30, 20, 275, 82]);
    assert_eq!(outside, 0);
    assert!((40..70).all(|y| (44..256).all(|x| after.data[y * 600 + x] == 1)));
}

#[test]
fn an_unsupported_scan_is_refused_without_changing_anything() {
    let words = two_lines();
    let mut doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /JPXDecode",
        b"\x00\x01",
        "300 0 0 100 0 0 cm",
        &ocr_layer(&words, 0.5, 100.0),
        &[],
    );
    let before = write_incremental(&doc, &SaveOptions::default()).unwrap();
    let e = crate::replace_line(&mut doc, 0, 0, "x").unwrap_err();
    assert!(e.to_string().contains("JPEG 2000"), "{e}");
    assert_eq!(write_incremental(&doc, &SaveOptions::default()).unwrap(), before);
}

/// The open look-alike for Arial from the models directory (`PDFCRAFT_MODELS`), so tests don't
/// depend on the fonts installed where they run; `None` (and the test skips) without it.
fn arimo() -> Option<Face> {
    let dir = std::env::var_os("PDFCRAFT_MODELS")?;
    let face = Face::from_file(&std::path::Path::new(&dir).join("lookalike-arimo.ttf"), "Arimo", pdfcraft_fonts::faces::Source::LookAlike);
    if face.is_none() {
        eprintln!("skipped: no Arimo in PDFCRAFT_MODELS");
    }
    face
}

/// The page's content streams, joined.
fn page_content(doc: &Document) -> String {
    let p = crate::text::page_dict(doc, 0).unwrap();
    crate::text::content_streams(doc, &p.dict).iter().map(|(_, d)| String::from_utf8_lossy(d).into_owned()).collect::<Vec<_>>().join(
        "
",
    )
}

#[test]
fn a_look_alike_face_draws_the_new_text_as_outlines_over_recognised_text() {
    let Some(face) = arimo() else { return };
    pdfcraft_fonts::faces::override_on_this_thread(Some(face));
    let (mut doc, _) = flate_scan(0);
    let style = BlockStyle { scan_ink: Some(ScanInk::Vector), ..Default::default() };
    let lines = crate::text_lines(&doc, 0).unwrap();
    let edit = edit(&mut doc, 0, &lines, Target::Line(0), "Grüße", &style).unwrap();
    assert!(edit.substituted.is_some_and(|s| s.contains("Arimo")));
    let doc = reopen(&doc);
    // The new text is recognised text over the scan (found once by search), drawn as outlines.
    let lines = crate::text_lines(&doc, 0).unwrap();
    let texts: Vec<(&str, bool)> = lines.iter().map(|l| (l.text.as_str(), l.scanned)).collect();
    assert_eq!(texts, [("Grüße", true), ("Second line", true)]);
    let content = page_content(&doc);
    assert_eq!(content.matches("/PCScanInk").count(), 1, "{content}");
    assert!(!content.contains(" Tr 0") && !content.contains("0 Tr"), "no visible text: {content}");
}

/// The synthetic scan turned by `degrees` about its centre (counter-clockwise as seen), with
/// the recognised words' boxes upright around their turned letters, as OCR reports them.
fn skewed_scan(degrees: f64, grain: u8) -> (Document, Vec<u8>) {
    let words = two_lines();
    let (w, h) = (600usize, 200usize);
    let flat = draw(w, h, &words, grain);
    let (sin, cos) = (-degrees).to_radians().sin_cos();
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    let mut px = vec![PAPER; w * h];
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = (x as f64 + 0.5 - cx, y as f64 + 0.5 - cy);
            let (sx, sy) = (cos * dx + sin * dy + cx - 0.5, -sin * dx + cos * dy + cy - 0.5);
            let (x0, y0) = (sx.floor(), sy.floor());
            let (fx, fy) = (sx - x0, sy - y0);
            let at = |xx: f64, yy: f64| -> f64 {
                if xx < 0.0 || yy < 0.0 || xx >= w as f64 || yy >= h as f64 {
                    f64::from(PAPER)
                } else {
                    f64::from(flat[yy as usize * w + xx as usize])
                }
            };
            let v = at(x0, y0) * (1.0 - fx) * (1.0 - fy)
                + at(x0 + 1.0, y0) * fx * (1.0 - fy)
                + at(x0, y0 + 1.0) * (1.0 - fx) * fy
                + at(x0 + 1.0, y0 + 1.0) * fx * fy;
            px[y * w + x] = v.round() as u8;
        }
    }
    let turn = |x: f64, y: f64| {
        let (dx, dy) = (x - cx, y - cy);
        (cos * dx - sin * dy + cx, sin * dx + cos * dy + cy)
    };
    let boxes: Vec<Word> = words
        .iter()
        .map(|wd| {
            let [l, t, r, b] = wd.px;
            let c = [turn(l, t), turn(r, t), turn(l, b), turn(r, b)];
            let xs = c.map(|p| p.0);
            let ys = c.map(|p| p.1);
            let lo = |v: [f64; 4]| v.iter().copied().fold(f64::MAX, f64::min);
            let hi = |v: [f64; 4]| v.iter().copied().fold(f64::MIN, f64::max);
            Word { text: wd.text, px: [lo(xs), lo(ys), hi(xs), hi(ys)] }
        })
        .collect();
    let data = pdfcraft_filters::encode_flate(&px);
    let doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &data,
        "300 0 0 100 0 0 cm",
        &ocr_layer(&boxes, 0.5, 100.0),
        &[],
    );
    (doc, px)
}

#[test]
fn a_word_edited_on_a_skewed_scan_stays_on_its_line() {
    let Some(face) = arimo() else { return };
    pdfcraft_fonts::faces::override_on_this_thread(Some(face));
    for degrees in [2.0, 4.0] {
        for ink in [ScanInk::Vector, ScanInk::Raster] {
            let (mut doc, _) = skewed_scan(degrees, 2);
            let lines = crate::text_lines(&doc, 0).unwrap();
            let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
            assert_eq!(texts, ["Hello world", "Second line"], "{degrees}°");
            let look = scan_look(&doc, 0, 0).unwrap();
            assert!((look.angle - degrees).abs() < 0.8, "{degrees}°: {look:?}");
            let style = BlockStyle { scan_ink: Some(ink), ..Default::default() };
            let groups = crate::text::word_groups(&lines[0]);
            edit(&mut doc, 0, &lines, Target::Word { line: 0, words: groups[1].clone() }, "earth", &style).unwrap();
            let doc = reopen(&doc);
            let after: Vec<(String, bool)> = crate::text_lines(&doc, 0).unwrap().iter().map(|l| (l.text.clone(), l.scanned)).collect();
            assert_eq!(after, [("Hello earth".to_string(), true), ("Second line".to_string(), true)], "{degrees}° {ink:?}");
            // The line follows its baseline, and can be edited again, a word at a time.
            let lines = crate::text_lines(&doc, 0).unwrap();
            assert!((lines[0].angle - degrees).abs() < 0.8, "{degrees}° {ink:?}: {}", lines[0].angle);
            let mut doc = doc;
            let groups = crate::text::word_groups(&lines[0]);
            assert_eq!(groups.len(), 2);
            edit(&mut doc, 0, &lines, Target::Word { line: 0, words: groups[0].clone() }, "Hi", &style).unwrap();
            let after: Vec<String> = crate::text_lines(&doc, 0).unwrap().iter().map(|l| l.text.clone()).collect();
            assert_eq!(after, ["Hi earth", "Second line"], "{degrees}° {ink:?}");
            // Vector letters drawn for a word go when it is edited again.
            if ink == ScanInk::Vector {
                assert_eq!(page_content(&doc).matches("/PCScanInk").count(), 2);
            }
        }
    }
}

#[test]
fn letters_of_a_tightly_set_line_below_are_kept() {
    // The second line's ascenders reach up past the first line's descender zone.
    let words = vec![Word { text: "Hello", px: [40.0, 34.0, 140.0, 76.0] }, Word { text: "below", px: [40.0, 70.0, 140.0, 112.0] }];
    let px = draw(600, 200, &words, 0);
    let mut doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8",
        &px,
        "300 0 0 100 0 0 cm",
        &ocr_layer(&words, 0.5, 100.0),
        &[],
    );
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let lines = crate::text_lines(&doc, 0).unwrap();
    assert_eq!(lines.len(), 2, "{lines:?}");
    crate::replace_line(&mut doc, 0, 0, "Bye").unwrap();
    let (after, _) = image_pixels(&doc);
    // The first line is gone (its ascender at x 88–91 ran from y 40 to 70); the second line's
    // ascender (x 88–91, y 76–106) is whole.
    assert!((40..70).all(|y| after.data[y * 600 + 89] > 200), "the first line's stem is erased");
    assert!((76..106).all(|y| after.data[y * 600 + 89] == INK), "the line below keeps its ascender");
}

/// Bi-level samples (1 = white) of the synthetic scan.
fn bilevel(words: &[Word]) -> Vec<u8> {
    draw(600, 200, words, 0).iter().map(|v| u8::from(*v > 128)).collect()
}

/// CCITT Group 4 data for `bits` (1 = white), `w` wide.
fn group4(bits: &[u8], w: usize) -> Vec<u8> {
    let mut enc = fax::encoder::Encoder::new(fax::VecWriter::new());
    for row in bits.chunks(w) {
        let row = row.iter().map(|b| if *b == 1 { fax::Color::White } else { fax::Color::Black });
        enc.encode_line(row, w as u16).unwrap();
    }
    enc.finish().unwrap().finish()
}

/// An embedded JBIG2 stream (T.88 Annex D.3): page information, one immediate lossless generic
/// region coded with MMR (Group 4), end of page.
fn jbig2(bits: &[u8], w: usize, h: usize) -> Vec<u8> {
    let segment = |number: u32, kind: u8, data: &[u8]| {
        let mut s = number.to_be_bytes().to_vec();
        s.extend([kind, 0x00, 0x01]);
        s.extend((data.len() as u32).to_be_bytes());
        s.extend_from_slice(data);
        s
    };
    let mut page = Vec::new();
    page.extend((w as u32).to_be_bytes());
    page.extend((h as u32).to_be_bytes());
    page.extend([0u8; 8]);
    page.extend([0u8, 0, 0]);
    let mut region = Vec::new();
    region.extend((w as u32).to_be_bytes());
    region.extend((h as u32).to_be_bytes());
    region.extend([0u8; 8]);
    region.push(0);
    region.push(0x01);
    region.extend(group4(bits, w));
    [segment(0, 48, &page), segment(1, 39, &region), segment(2, 49, &[])].concat()
}

#[test]
fn ccitt_and_jbig2_scans_are_edited_and_written_back_lossless() {
    let words = two_lines();
    let bits = bilevel(&words);
    for (filter, parms, data) in
        [("/CCITTFaxDecode", "/DecodeParms << /K -1 /Columns 600 /Rows 200 >>", group4(&bits, 600)), ("/JBIG2Decode", "", jbig2(&bits, 600, 200))]
    {
        let mut doc = scan_pdf(
            (300.0, 100.0),
            &format!("/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter {filter} {parms}"),
            &data,
            "300 0 0 100 0 0 cm",
            &ocr_layer(&words, 0.5, 100.0),
            &[],
        );
        pdfcraft_fonts::faces::override_on_this_thread(None);
        let (before, _) = image_pixels(&doc);
        assert_eq!(before.data, bits, "{filter} decodes to the scan");
        crate::replace_line(&mut doc, 0, 0, "Fax").unwrap();
        let doc = reopen(&doc);
        let (after, dict) = image_pixels(&doc);
        assert_eq!(dict.name(b"Filter"), Some(&b"FlateDecode"[..]), "{filter}");
        assert!(dict.get(b"DecodeParms").and_then(Object::as_dict).is_some_and(|p| p.int(b"Predictor") == Some(15)));
        let (_, outside) = diff(&bits, &after.data, 600, [30, 20, 275, 82]);
        assert_eq!(outside, 0, "{filter}");
        assert!((40..70).all(|y| (44..256).all(|x| after.data[y * 600 + x] == 1)), "{filter}");
    }
}

#[test]
fn a_word_drawn_in_pieces_is_edited_whole() {
    // "Hello" drawn as "Hel" + "lo" side by side (as text split across fonts is), then "world".
    let words = vec![
        Word { text: "Hel", px: [40.0, 34.0, 100.0, 76.0] },
        Word { text: "lo", px: [100.0, 34.0, 140.0, 76.0] },
        Word { text: "world", px: [160.0, 34.0, 260.0, 76.0] },
    ];
    let px = pdfcraft_filters::encode_flate(&draw(600, 200, &words, 0));
    let mut doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &px,
        "300 0 0 100 0 0 cm",
        &ocr_layer(&words, 0.5, 100.0),
        &[],
    );
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let lines = crate::text_lines(&doc, 0).unwrap();
    assert_eq!(lines[0].text, "Hello world");
    assert_eq!(crate::text::word_groups(&lines[0]), [0..2, 2..3]);
    crate::replace_word(&mut doc, 0, 0, 0, "Hi").unwrap();
    let texts: Vec<String> = crate::text_lines(&doc, 0).unwrap().iter().map(|l| l.text.clone()).collect();
    assert!(texts.contains(&"Hi".to_string()) && texts.contains(&"world".to_string()) && !texts.iter().any(|t| t.contains("lo")), "{texts:?}");
}

#[test]
fn a_mixed_script_word_on_a_scan_gets_a_face_per_script() {
    let found = pdfcraft_fonts::faces::look_alike_dirs()
        .iter()
        .any(|d| ["lookalike-arimo.ttf", "lookalike-bizudpgothic-regular.ttf"].iter().all(|f| d.join(f).is_file()));
    if !found {
        eprintln!("skipped: the look-alike fonts are not fetched (cargo xtask models, or set PDFCRAFT_MODELS)");
        return;
    }
    let (mut doc, _) = flate_scan(0);
    let lines = crate::text_lines(&doc, 0).unwrap();
    let groups = crate::text::word_groups(&lines[0]);
    let style = BlockStyle { scan_ink: Some(ScanInk::Vector), ..Default::default() };
    edit(&mut doc, 0, &lines, Target::Word { line: 0, words: groups[1].clone() }, "世界", &style).unwrap();
    let doc = reopen(&doc);
    let after: Vec<(String, bool)> = crate::text_lines(&doc, 0).unwrap().iter().map(|l| (l.text.clone(), l.scanned)).collect();
    assert_eq!(after[0], ("Hello 世界".to_string(), true), "{after:?}");
    // Both ideographs are drawn (as outlines from a Japanese face, the Latin face has none).
    let content = page_content(&doc);
    assert!(content.matches(" cm\n").count() >= 2, "{content}");
}
