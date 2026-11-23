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
        out.push_str(&format!("{} 0 0 {} {} {} Tm ({}) Tj\n", num(across / width), num(em), num(ox), num(oy + em * 0.21), win_ansi_literal(w.text)));
    }
    out.push_str("ET\nEMC\n");
    out
}

/// `text` in WinAnsiEncoding as the inside of a literal string, bytes other than printable ASCII
/// escaped.
fn win_ansi_literal(text: &str) -> String {
    pdfcraft_fonts::win_ansi(text)
        .into_iter()
        .map(|b| if (b.is_ascii_graphic() || b == b' ') && !b"()\\".contains(&b) { char::from(b).to_string() } else { format!("\\{b:03o}") })
        .collect()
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

/// How far right (whole pixels, up to `max`) the picture's pixels in box `b` (`[left, top, right,
/// bottom]`) of `before` now stand in `after`, every one of them unchanged; `None` when they don't.
fn moved_right(before: &[u8], after: &[u8], w: usize, b: [usize; 4], max: usize) -> Option<usize> {
    (1..=max).find(|d| (b[1]..=b[3]).all(|y| (b[0]..=b[2]).all(|x| before.get(y * w + x) == after.get(y * w + x + d))))
}

#[test]
fn a_long_word_moves_the_rest_of_its_line_along_in_its_own_pixels() {
    let (mut doc, before) = flate_scan(0);
    pdfcraft_fonts::faces::override_on_this_thread(None);
    crate::replace_word(&mut doc, 0, 0, 0, "Extraordinarily").unwrap();
    let lines = crate::text_lines(&doc, 0).unwrap();
    let texts: Vec<(&str, bool)> = lines.iter().map(|l| (l.text.as_str(), l.scanned)).collect();
    // "world" is not redrawn from its recognised text: it stays recognised text over its own
    // letters, which moved along to make room.
    assert!(texts.contains(&("Extraordinarily", false)) && texts.contains(&("world", true)), "{texts:?}");
    let (after, _) = image_pixels(&doc);
    let d = moved_right(&before, &after.data, 600, [156, 30, 264, 80], 300).expect("\"world\" moved along, every pixel kept");
    assert!(d > 20, "{d}");
    let world = lines.iter().find(|l| l.text == "world").unwrap();
    assert!((world.rect[0] - (82.0 + d as f64 / 2.0)).abs() < 6.0, "its recognised text moved along too: {:?} by {d}", world.rect);
    // The second line is untouched.
    let (_, outside) = diff(&before, &after.data, 600, [0, 0, 599, 90]);
    assert_eq!(outside, 0);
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
fn a_paragraph_retyped_in_one_word_repaints_only_that_word() {
    let (mut doc, before) = flate_scan(0);
    pdfcraft_fonts::faces::override_on_this_thread(None);
    // The paragraph's text with one word changed: only "world" (x 160–260) is repainted, and the
    // paragraph's other words and its second line stay as they are in the scan and the layer.
    crate::replace_block(&mut doc, 0, 0, "Hello earth Second line").unwrap();
    let (after, _) = image_pixels(&doc);
    let (inside, outside) = diff(&before, &after.data, 600, [148, 20, 275, 82]);
    assert!(inside > 100);
    assert_eq!(outside, 0);
    let lines = crate::text_lines(&doc, 0).unwrap();
    let texts: Vec<(&str, bool)> = lines.iter().map(|l| (l.text.as_str(), l.scanned)).collect();
    assert!(texts.contains(&("Hello", true)) && texts.contains(&("earth", false)) && texts.contains(&("Second line", true)), "{texts:?}");
    // Two words of one line: that line is redrawn, the other stays.
    let (mut doc, before) = flate_scan(0);
    crate::replace_block(&mut doc, 0, 0, "Goodbye moon Second line").unwrap();
    let (after, _) = image_pixels(&doc);
    let (_, outside) = diff(&before, &after.data, 600, [30, 20, 275, 82]);
    assert_eq!(outside, 0);
    let texts: Vec<String> = crate::text_lines(&doc, 0).unwrap().into_iter().map(|l| l.text).collect();
    assert!(texts.contains(&"Goodbye moon".to_string()) && texts.contains(&"Second line".to_string()), "{texts:?}");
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

fn one_line() -> Vec<Word> {
    vec![Word { text: "Hello", px: [40.0, 34.0, 140.0, 76.0] }, Word { text: "world", px: [160.0, 34.0, 260.0, 76.0] }]
}

#[test]
fn a_jpeg2000_scan_is_decoded_edited_and_written_back_as_flate() {
    let words = one_line();
    let mut doc = scan_pdf(
        (150.0, 50.0),
        "/Type /XObject /Subtype /Image /Width 300 /Height 100 /Filter /JPXDecode",
        JPX_LINE,
        "150 0 0 50 0 0 cm",
        &ocr_layer(&words, 0.5, 50.0),
        &[],
    );
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let (before, _) = image_pixels(&doc);
    assert_eq!((before.w, before.h, before.n), (300, 100, 1));
    assert_eq!(before.data, draw(300, 100, &words, 0), "lossless JPEG 2000 decodes to the scan");
    crate::replace_line(&mut doc, 0, 0, "Changed").unwrap();
    let doc = reopen(&doc);
    let (after, dict) = image_pixels(&doc);
    // Few grey levels: written back losslessly, with the colour space the codestream implied.
    assert_eq!(dict.name(b"Filter"), Some(&b"FlateDecode"[..]));
    assert_eq!(dict.name(b"ColorSpace"), Some(&b"DeviceGray"[..]));
    assert!((40..70).all(|y| (44..256).all(|x| after.data[y * 300 + x] > 200)), "the letters are erased");
}

#[test]
fn a_cmyk_jpeg_scan_keeps_its_raw_samples_and_decode() {
    let words = one_line();
    let mut doc = scan_pdf(
        (150.0, 50.0),
        "/Type /XObject /Subtype /Image /Width 300 /Height 100 /ColorSpace /DeviceCMYK /BitsPerComponent 8 /Decode [1 0 1 0 1 0 1 0] /Filter /DCTDecode",
        CMYK_LINE,
        "150 0 0 50 0 0 cm",
        &ocr_layer(&words, 0.5, 50.0),
        &[],
    );
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let (before, _) = image_pixels(&doc);
    assert_eq!((before.w, before.h, before.n), (300, 100, 4));
    // Paper reads light and the ink dark through the inverting /Decode.
    assert!(before.lum(10 * 300 + 10) > 150.0 && before.lum(60 * 300 + 52) < 80.0, "{} {}", before.lum(10 * 300 + 10), before.lum(60 * 300 + 52));
    let paper = before.data[(10 * 300 + 10) * 4..(10 * 300 + 10) * 4 + 4].to_vec();
    crate::replace_line(&mut doc, 0, 0, "Changed").unwrap();
    let doc = reopen(&doc);
    let (after, dict) = image_pixels(&doc);
    assert_eq!(dict.name(b"Filter"), Some(&b"FlateDecode"[..]), "CMYK isn't put through JPEG again");
    assert!(dict.get(b"Decode").is_some());
    for y in 40..70 {
        for x in 44..256 {
            let p = &after.data[(y * 300 + x) * 4..(y * 300 + x) * 4 + 4];
            assert!(p.iter().zip(&paper).all(|(a, b)| a.abs_diff(*b) < 24), "ink left at {x},{y}: {p:?} vs {paper:?}");
        }
    }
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
        // One bit a pixel: no predictor (it gains nothing on packed samples, and slows drawing).
        assert!(dict.get(b"DecodeParms").is_none(), "{filter}");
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
fn a_scanned_paragraph_or_line_given_its_own_text_is_left_as_it_was() {
    let (mut doc, _) = flate_scan(0);
    let before = pdfcraft_cos::write_incremental(&doc, &pdfcraft_cos::SaveOptions::default()).unwrap();
    let blocks = crate::text_blocks(&doc, 0).unwrap();
    crate::text::replace_block(&mut doc, 0, 0, &blocks[0].text).unwrap();
    crate::text::replace_line(&mut doc, 0, 0, "Hello world").unwrap();
    let after = pdfcraft_cos::write_incremental(&doc, &pdfcraft_cos::SaveOptions::default()).unwrap();
    assert_eq!(before, after, "an unchanged scanned paragraph must not repaint the scan");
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

/// A 300 × 100 grey JPEG 2000 codestream (lossless, made with OpenJPEG through Pillow) of the
/// synthetic scan's first line: "Hello" at x 40–140 and "world" at 160–260, rows 34–76.
const JPX_LINE: &[u8] = &[
    0xff, 0x4f, 0xff, 0x51, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x01, 0x2c, 0x00, 0x00, 0x00, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x01, 0x2c, 0x00, 0x00, 0x00, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x01, 0xff, 0x52, 0x00,
    0x0c, 0x00, 0x00, 0x00, 0x01, 0x00, 0x05, 0x04, 0x04, 0x00, 0x01, 0xff, 0x5c, 0x00, 0x13, 0x40, 0x40, 0x48, 0x48, 0x50, 0x48, 0x48, 0x50, 0x48,
    0x48, 0x50, 0x48, 0x48, 0x50, 0x48, 0x48, 0x50, 0xff, 0x64, 0x00, 0x25, 0x00, 0x01, 0x43, 0x72, 0x65, 0x61, 0x74, 0x65, 0x64, 0x20, 0x62, 0x79,
    0x20, 0x4f, 0x70, 0x65, 0x6e, 0x4a, 0x50, 0x45, 0x47, 0x20, 0x76, 0x65, 0x72, 0x73, 0x69, 0x6f, 0x6e, 0x20, 0x32, 0x2e, 0x35, 0x2e, 0x34, 0xff,
    0x90, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x06, 0x76, 0x00, 0x01, 0xff, 0x93, 0xdf, 0x81, 0x30, 0x1e, 0xe3, 0x70, 0x1c, 0xcc, 0x82, 0x4f, 0x15,
    0x5d, 0xc2, 0x44, 0x91, 0x1b, 0x91, 0x3c, 0xdf, 0xbb, 0x47, 0xe3, 0x97, 0xf5, 0x46, 0xc2, 0xa7, 0x44, 0xe3, 0x17, 0x7e, 0xe4, 0x41, 0x65, 0x9f,
    0x15, 0x5e, 0x56, 0xd7, 0xe6, 0xa3, 0xc7, 0xda, 0x35, 0x1f, 0x68, 0xac, 0x3e, 0xd1, 0x70, 0x32, 0x50, 0xbe, 0x61, 0x08, 0x9d, 0xee, 0x06, 0x05,
    0x78, 0x68, 0xef, 0x16, 0x32, 0x6d, 0x87, 0xa6, 0xb8, 0x4f, 0x3e, 0x19, 0x9a, 0x41, 0x56, 0x54, 0x7f, 0x19, 0xd7, 0xd0, 0x27, 0x80, 0xba, 0x4f,
    0x2f, 0x02, 0x77, 0x22, 0x6f, 0x2e, 0x76, 0xd5, 0x4c, 0xa8, 0xd3, 0xe6, 0xdd, 0xb3, 0x32, 0xa8, 0x50, 0x17, 0x4d, 0x6c, 0x3c, 0xba, 0x97, 0x15,
    0x5f, 0x74, 0x8c, 0x6e, 0x3b, 0xc7, 0xbb, 0x18, 0xcb, 0xc2, 0xb1, 0x20, 0xdf, 0xcf, 0xc0, 0xea, 0x1f, 0x51, 0x8c, 0x1f, 0x51, 0xa8, 0x2f, 0x21,
    0x20, 0x0e, 0x8b, 0xfc, 0xc5, 0x9b, 0x3d, 0xeb, 0xff, 0x4b, 0xf3, 0x6e, 0x34, 0xfa, 0xfb, 0x67, 0x63, 0x5f, 0x95, 0xb5, 0x3b, 0xcd, 0x6d, 0xdd,
    0x83, 0x38, 0x83, 0x61, 0x6d, 0x0b, 0x4e, 0xb3, 0x96, 0x08, 0xc7, 0xe0, 0x72, 0x43, 0x99, 0x80, 0xed, 0xe0, 0xd2, 0x9b, 0x62, 0x1f, 0x85, 0xc3,
    0x1f, 0xa2, 0x11, 0xad, 0xed, 0xeb, 0x14, 0x43, 0x29, 0xe6, 0x2c, 0xcc, 0x11, 0x50, 0xe5, 0xea, 0x3a, 0xc4, 0xb5, 0x9e, 0xf2, 0x42, 0xca, 0x26,
    0xd4, 0xcc, 0x2a, 0xc9, 0xd2, 0x73, 0xb9, 0x70, 0x7e, 0x46, 0x56, 0xfd, 0xea, 0x30, 0xc8, 0x44, 0x5b, 0xe2, 0x61, 0x50, 0x5e, 0x22, 0x7b, 0x46,
    0x9e, 0x73, 0x50, 0x71, 0x82, 0x77, 0x6d, 0xb7, 0x6b, 0x29, 0x53, 0xc5, 0x0f, 0xd6, 0x03, 0x78, 0x9b, 0x40, 0xcc, 0xe5, 0xe6, 0xef, 0xf1, 0x67,
    0x8c, 0x17, 0x38, 0xba, 0xe9, 0x5e, 0xeb, 0x1e, 0x78, 0x0e, 0x8f, 0x6a, 0x1c, 0xa7, 0x12, 0x5f, 0x16, 0xf9, 0x02, 0x88, 0x53, 0xd8, 0x49, 0xf5,
    0xc8, 0x8a, 0xf5, 0x10, 0x72, 0xa4, 0x66, 0x1d, 0x80, 0x40, 0x5d, 0x97, 0x26, 0x0f, 0xcf, 0xc1, 0xee, 0x3e, 0xd5, 0xf8, 0x7d, 0xad, 0x60, 0x98,
    0x3f, 0xc5, 0x89, 0x51, 0xe4, 0x35, 0x0d, 0x9b, 0xac, 0x66, 0x47, 0x03, 0xc0, 0x0f, 0x55, 0x24, 0x2f, 0x9f, 0xd7, 0xad, 0xe0, 0x6b, 0xab, 0xfa,
    0x93, 0x8f, 0xa7, 0x0f, 0x52, 0x1f, 0x67, 0x0c, 0xae, 0x47, 0xbc, 0x89, 0x51, 0x8d, 0xd0, 0x11, 0x69, 0x8c, 0x5e, 0x78, 0xff, 0x08, 0xf6, 0x1c,
    0x6d, 0xd8, 0x16, 0xa3, 0x6d, 0xd7, 0xdc, 0x04, 0x87, 0x45, 0xdc, 0xbc, 0x46, 0xc0, 0xed, 0x72, 0xe8, 0x07, 0xc8, 0x81, 0x87, 0xde, 0x41, 0xb5,
    0x95, 0x08, 0x11, 0xaa, 0x80, 0xd4, 0xb1, 0xa9, 0x71, 0xda, 0x9a, 0x39, 0xdc, 0xf8, 0xbf, 0xa0, 0xcd, 0x17, 0x22, 0xa7, 0xe2, 0x48, 0xf5, 0x58,
    0x4c, 0xc8, 0x9d, 0xe1, 0x16, 0x32, 0x17, 0xff, 0x5c, 0x84, 0x01, 0x03, 0xba, 0x42, 0x24, 0x36, 0x0a, 0xf3, 0x25, 0x76, 0xad, 0xca, 0xc4, 0x00,
    0xca, 0x8f, 0x9b, 0xa8, 0xa2, 0x3a, 0x2a, 0x08, 0xe1, 0x2e, 0xc2, 0xba, 0xf8, 0x5a, 0x57, 0x22, 0x46, 0xcb, 0x52, 0xff, 0x72, 0xb9, 0x3c, 0x9d,
    0x44, 0x59, 0xb1, 0xd0, 0x23, 0xd8, 0xab, 0x61, 0xc3, 0x97, 0x2b, 0x6d, 0x6d, 0x62, 0x27, 0xe3, 0xa0, 0x54, 0xbd, 0x16, 0x2f, 0xf5, 0xa6, 0x7b,
    0x42, 0x54, 0x80, 0xbd, 0x95, 0x0f, 0xe5, 0x3b, 0x03, 0x23, 0x35, 0x91, 0xef, 0xd5, 0x94, 0x9e, 0xf0, 0x40, 0xf5, 0x8b, 0x29, 0xd5, 0x08, 0x64,
    0x2b, 0xe6, 0xce, 0xc1, 0x14, 0x1f, 0x98, 0x5c, 0x67, 0x72, 0xb6, 0xc3, 0x26, 0x70, 0x31, 0x80, 0x34, 0x8c, 0x09, 0x40, 0x30, 0x2d, 0x7d, 0x66,
    0x07, 0x98, 0x74, 0x23, 0x33, 0xea, 0xb6, 0x67, 0x88, 0x91, 0x79, 0xa8, 0x58, 0xf8, 0x91, 0xef, 0xc4, 0x9e, 0x5e, 0x82, 0x25, 0xda, 0x42, 0x7a,
    0x4b, 0x38, 0x24, 0x62, 0x30, 0x9f, 0x2f, 0x82, 0x39, 0xd9, 0x5a, 0x08, 0xe7, 0x18, 0x48, 0xf5, 0xb1, 0xcb, 0xee, 0x22, 0x39, 0x63, 0x4a, 0x0a,
    0x36, 0x72, 0xeb, 0x41, 0xc1, 0x4f, 0x91, 0x92, 0x8b, 0x42, 0x1b, 0x98, 0x16, 0x8d, 0xd4, 0xf3, 0xfa, 0xa7, 0x15, 0x75, 0x61, 0xed, 0xc5, 0xa3,
    0x29, 0xb0, 0xe4, 0xe4, 0x6d, 0xb6, 0x67, 0xda, 0xd9, 0x87, 0xf6, 0xf2, 0xbb, 0x86, 0x95, 0x6f, 0x6a, 0xdf, 0xde, 0xe5, 0x4e, 0x82, 0xc1, 0xa3,
    0x5f, 0x63, 0x56, 0x24, 0x93, 0xa0, 0x1b, 0x4f, 0x0b, 0xea, 0x2d, 0xbf, 0xe7, 0xf0, 0xb9, 0x18, 0xfd, 0xb4, 0x73, 0x0f, 0xdb, 0x4a, 0x80, 0xd2,
    0x96, 0xcd, 0xf6, 0xd6, 0x81, 0x00, 0x51, 0xf6, 0x49, 0x5e, 0x73, 0x8f, 0x5d, 0x51, 0xf3, 0x21, 0x4d, 0x6d, 0x50, 0x87, 0xfd, 0xbd, 0x6f, 0x7e,
    0x20, 0x93, 0x1f, 0xcd, 0x4c, 0x45, 0x39, 0xc4, 0x9a, 0xfa, 0x67, 0x1a, 0x4e, 0xc2, 0x65, 0x33, 0x4e, 0x7e, 0xb6, 0x7b, 0xf3, 0x7a, 0x8a, 0x42,
    0x3d, 0x28, 0x9b, 0xc4, 0xd0, 0x96, 0xa4, 0x44, 0xa0, 0xe7, 0x9c, 0x75, 0x18, 0x3b, 0xa2, 0xc6, 0x58, 0x08, 0x10, 0x17, 0x38, 0x8a, 0x80, 0xa3,
    0x45, 0x55, 0x55, 0x55, 0x55, 0x55, 0xc6, 0x95, 0xf0, 0x8c, 0x6e, 0x4c, 0x3f, 0x7b, 0x9f, 0xd9, 0xaf, 0xeb, 0xc3, 0x2e, 0xaf, 0x13, 0x75, 0xb1,
    0x5d, 0xb6, 0x2f, 0x80, 0x13, 0x0e, 0xa8, 0xca, 0xf6, 0x66, 0x1c, 0xc3, 0x5c, 0x5c, 0x23, 0xfd, 0x47, 0x01, 0x12, 0xfc, 0xf3, 0x10, 0x66, 0x34,
    0x52, 0x95, 0x83, 0xeb, 0xa2, 0x30, 0xf4, 0x5a, 0x1b, 0x08, 0xf1, 0x77, 0x30, 0xf6, 0xf7, 0xbd, 0xef, 0x7b, 0xde, 0xf8, 0xb9, 0x0a, 0xa3, 0x0b,
    0x5f, 0x15, 0x8f, 0xe3, 0x32, 0x3b, 0x5f, 0x68, 0x7f, 0x09, 0xa4, 0xd2, 0x69, 0x34, 0xb9, 0xda, 0x1f, 0xc2, 0x67, 0xeb, 0xc1, 0x91, 0x7f, 0x98,
    0x7b, 0x4e, 0x27, 0x13, 0x89, 0xc4, 0xe2, 0x71, 0x38, 0x9c, 0x47, 0xda, 0xc6, 0xfb, 0x0c, 0xdb, 0xbe, 0x8c, 0x96, 0xa7, 0x23, 0x2f, 0x14, 0xe2,
    0x11, 0xbd, 0x20, 0x32, 0x88, 0x91, 0xd9, 0x0e, 0x49, 0xbc, 0xfd, 0x99, 0xc6, 0x96, 0xd4, 0xf8, 0x6a, 0xeb, 0xea, 0xba, 0x64, 0xf3, 0x42, 0xcd,
    0x10, 0xff, 0x78, 0x70, 0xe1, 0x0b, 0xcb, 0x14, 0x40, 0x8e, 0x1f, 0xd2, 0x7c, 0x0a, 0x8a, 0xcb, 0x4b, 0x34, 0xd6, 0x1e, 0x54, 0x26, 0xf4, 0xd3,
    0xe4, 0x90, 0x62, 0x27, 0xc3, 0xdd, 0x0e, 0x1c, 0x5b, 0xb0, 0xa6, 0x6f, 0xb8, 0x27, 0x76, 0x4b, 0xf2, 0xdb, 0x10, 0x44, 0x98, 0xe9, 0xa4, 0x8a,
    0xb1, 0x4e, 0xda, 0xae, 0x04, 0x97, 0xe5, 0xe3, 0x62, 0xac, 0x7b, 0x01, 0x5f, 0xb7, 0xa2, 0xd7, 0x7a, 0xe4, 0x1a, 0x6e, 0x5d, 0xe8, 0xb1, 0xba,
    0x37, 0xef, 0xfb, 0x0e, 0xed, 0x54, 0xbf, 0xdd, 0x54, 0x77, 0x1a, 0x49, 0x11, 0x5f, 0xc1, 0x92, 0xb6, 0x9d, 0x80, 0xb2, 0x9d, 0xf7, 0x79, 0x62,
    0xf4, 0x31, 0x6e, 0xbc, 0xbf, 0x48, 0x5a, 0x2d, 0xd2, 0x48, 0x0d, 0xc6, 0xd6, 0xcb, 0x9d, 0xe5, 0x34, 0xb9, 0x15, 0xef, 0x15, 0x81, 0x27, 0xaf,
    0x43, 0x87, 0xac, 0x85, 0xa8, 0x84, 0x74, 0x18, 0xf8, 0x5f, 0x17, 0xeb, 0xa9, 0x3a, 0x57, 0xe8, 0x40, 0xfa, 0xa9, 0x7c, 0x80, 0xd8, 0x2a, 0x0a,
    0x4e, 0x0d, 0x4f, 0x51, 0x9b, 0x36, 0xfb, 0xb7, 0x5f, 0xd2, 0x2b, 0x54, 0x15, 0x55, 0x01, 0x97, 0x0d, 0x82, 0xc2, 0x0e, 0xf0, 0xee, 0x05, 0x25,
    0xba, 0x8e, 0x02, 0x78, 0xa1, 0xa7, 0x09, 0xa6, 0x5a, 0x04, 0x40, 0x7f, 0xa3, 0x4b, 0xb9, 0xd1, 0x60, 0x6b, 0xd0, 0xa4, 0xd7, 0x4b, 0xdb, 0x96,
    0xdb, 0xda, 0x4f, 0x83, 0xf9, 0x6f, 0x09, 0xd1, 0x3e, 0x88, 0xcf, 0x09, 0x15, 0x1e, 0xb8, 0x39, 0x19, 0x3f, 0x81, 0x26, 0x47, 0xc1, 0x73, 0x18,
    0xbf, 0x1e, 0xdc, 0x0a, 0xc1, 0x30, 0x00, 0x00, 0x00, 0x00, 0x55, 0xf8, 0x6b, 0x5f, 0x98, 0xc9, 0xbf, 0x11, 0xaf, 0xc4, 0xe8, 0xb5, 0x12, 0x5c,
    0xae, 0xb5, 0x5a, 0x65, 0xab, 0xab, 0xe8, 0x93, 0xcc, 0xe8, 0xe5, 0xd0, 0xc8, 0x04, 0x1a, 0xbd, 0x55, 0xea, 0x57, 0x6c, 0x62, 0x5b, 0x30, 0x82,
    0xbe, 0x67, 0x91, 0xd1, 0xd9, 0xe8, 0xe7, 0xb1, 0x21, 0x84, 0x65, 0x36, 0xeb, 0x95, 0x8c, 0x17, 0x65, 0xbe, 0x11, 0xa6, 0x1c, 0x44, 0xc7, 0x6d,
    0x93, 0x52, 0xdf, 0x94, 0x9a, 0xc1, 0x2c, 0xc4, 0x21, 0x08, 0x42, 0x10, 0x84, 0x27, 0xf1, 0xfd, 0xae, 0xdf, 0xb5, 0xdd, 0xc7, 0xf6, 0xa1, 0xfe,
    0xd4, 0x97, 0x07, 0xf5, 0x17, 0x7e, 0xa2, 0xe0, 0xea, 0x91, 0x0d, 0xa3, 0xb3, 0xad, 0x26, 0x19, 0x6c, 0xaf, 0x60, 0x96, 0xc6, 0x6a, 0xd0, 0xc3,
    0x29, 0x30, 0x81, 0xfb, 0x36, 0xfc, 0x30, 0x9a, 0x39, 0x26, 0x96, 0x00, 0x88, 0xfd, 0x30, 0xb7, 0x4a, 0xff, 0x2c, 0x8a, 0xdc, 0x93, 0xff, 0x63,
    0xde, 0x34, 0xaf, 0xf5, 0x91, 0x5b, 0x91, 0x02, 0x58, 0xa9, 0xc7, 0xbf, 0x29, 0x4c, 0x28, 0x2b, 0xba, 0x3e, 0x45, 0xf1, 0x3f, 0x21, 0xfd, 0xec,
    0x21, 0x9a, 0x93, 0xc2, 0x12, 0xe9, 0xb2, 0x16, 0x54, 0xe3, 0xdf, 0x96, 0xe4, 0x7c, 0xea, 0x67, 0x99, 0xc6, 0xf0, 0xff, 0x71, 0x60, 0xc0, 0xa6,
    0x76, 0x3d, 0x0b, 0x93, 0xed, 0xf4, 0xe5, 0xa0, 0xaa, 0xe1, 0x1b, 0xc0, 0xcd, 0xc5, 0x4a, 0x0a, 0x32, 0xa4, 0x0a, 0xb4, 0x0c, 0xda, 0x7f, 0x4a,
    0x37, 0x08, 0xde, 0x06, 0x6b, 0x33, 0xea, 0x4e, 0x8d, 0xa3, 0xb3, 0xad, 0x26, 0x19, 0x6c, 0xaf, 0x60, 0x96, 0xc6, 0x6a, 0xd0, 0xc3, 0x29, 0x30,
    0x27, 0x71, 0x4a, 0x05, 0x7e, 0xaf, 0x12, 0x7f, 0x92, 0xcb, 0xcf, 0x33, 0x3e, 0x19, 0x8a, 0x57, 0xfa, 0xc8, 0xad, 0xc9, 0x3f, 0xfc, 0xb7, 0x92,
    0x95, 0xfe, 0xb2, 0x2b, 0x72, 0x20, 0x4b, 0x15, 0x38, 0xf7, 0xe5, 0x29, 0x7a, 0x74, 0x3a, 0xcd, 0x86, 0x49, 0x14, 0xf8, 0x49, 0x9a, 0x87, 0xe9,
    0x4a, 0xfa, 0x80, 0x97, 0x4d, 0x90, 0xb2, 0xa7, 0x1e, 0xfc, 0xb7, 0x23, 0xa8, 0xdb, 0x44, 0xce, 0x37, 0x87, 0xff, 0x0b, 0x06, 0x05, 0x33, 0xb1,
    0xe8, 0x5c, 0x9f, 0x6f, 0xa5, 0x3b, 0x85, 0x57, 0x08, 0xde, 0x06, 0x6d, 0xeb, 0x69, 0xa3, 0x2a, 0x40, 0xab, 0x40, 0xcd, 0xa7, 0xf4, 0xa3, 0x70,
    0x8d, 0xe0, 0x66, 0xb3, 0x3f, 0xe6, 0x7c, 0xcc, 0xf9, 0x1a, 0x97, 0x68, 0x3a, 0x10, 0x87, 0xb9, 0x24, 0xb7, 0x56, 0x42, 0x7a, 0xfd, 0xc2, 0x39,
    0x44, 0x8d, 0x03, 0x4d, 0xec, 0xe9, 0xf1, 0x88, 0x01, 0x4f, 0xe3, 0x26, 0x7a, 0x2f, 0xc5, 0x1d, 0x17, 0x94, 0x52, 0x05, 0xa7, 0xbd, 0xd9, 0xe3,
    0x81, 0xb2, 0x31, 0xef, 0x0b, 0x5e, 0x46, 0xff, 0x7d, 0x96, 0x39, 0xae, 0x80, 0xc1, 0x1a, 0x6f, 0x55, 0xe6, 0x4e, 0x73, 0xbc, 0xd7, 0x27, 0x39,
    0xe6, 0x3a, 0x4c, 0xf9, 0x1a, 0x97, 0x68, 0x3a, 0x10, 0x87, 0xb9, 0x27, 0x70, 0x16, 0x4c, 0x72, 0xc7, 0x25, 0x41, 0x3a, 0xf4, 0xa9, 0x67, 0xe6,
    0x02, 0xfe, 0xb1, 0x00, 0x2a, 0x00, 0x49, 0x4a, 0x20, 0x64, 0x32, 0x04, 0xf3, 0xfd, 0x47, 0xc2, 0x8c, 0x3b, 0xf8, 0xe1, 0xb2, 0x30, 0xd5, 0x9b,
    0x27, 0x50, 0x20, 0xde, 0x05, 0x8b, 0x69, 0x4f, 0xcd, 0x4a, 0xf2, 0xfa, 0x5c, 0x4f, 0xde, 0x04, 0x29, 0xa9, 0x53, 0x9c, 0xea, 0x20, 0x8c, 0xaa,
    0xbf, 0xe6, 0x6a, 0xeb, 0x2c, 0x59, 0x46, 0xe6, 0xdc, 0x05, 0xb9, 0x31, 0x3d, 0x28, 0x42, 0xe5, 0x9b, 0xcb, 0x4c, 0xc1, 0x72, 0x07, 0xb7, 0x0f,
    0xf3, 0xde, 0x8c, 0x48, 0x86, 0x39, 0x2f, 0xaf, 0xf9, 0x43, 0x45, 0x68, 0x8c, 0x01, 0x84, 0x7f, 0xdb, 0x9c, 0x82, 0x49, 0xfd, 0x7c, 0xb3, 0xe6,
    0x28, 0x6b, 0x2c, 0x59, 0x46, 0xe6, 0xdc, 0x05, 0xb9, 0x31, 0x3d, 0x28, 0x42, 0xe5, 0x9b, 0xe3, 0xf3, 0xd5, 0xd2, 0x07, 0xb7, 0x0f, 0xf3, 0xde,
    0x8c, 0x48, 0x86, 0x39, 0x2f, 0xb1, 0x3a, 0x33, 0x98, 0x21, 0xf4, 0x03, 0x09, 0x00, 0xec, 0xb9, 0x05, 0x1a, 0xca, 0xf9, 0x67, 0xff, 0xd9,
];

/// The same line as a CMYK JPEG (Adobe's inverted CMYK, made with Pillow): paper 20% black, ink 90%.
const CMYK_LINE: &[u8] = &[
    0xff, 0xd8, 0xff, 0xee, 0x00, 0x0e, 0x41, 0x64, 0x6f, 0x62, 0x65, 0x00, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x06,
    0x04, 0x05, 0x06, 0x05, 0x04, 0x06, 0x06, 0x05, 0x06, 0x07, 0x07, 0x06, 0x08, 0x0a, 0x10, 0x0a, 0x0a, 0x09, 0x09, 0x0a, 0x14, 0x0e, 0x0f, 0x0c,
    0x10, 0x17, 0x14, 0x18, 0x18, 0x17, 0x14, 0x16, 0x16, 0x1a, 0x1d, 0x25, 0x1f, 0x1a, 0x1b, 0x23, 0x1c, 0x16, 0x16, 0x20, 0x2c, 0x20, 0x23, 0x26,
    0x27, 0x29, 0x2a, 0x29, 0x19, 0x1f, 0x2d, 0x30, 0x2d, 0x28, 0x30, 0x25, 0x28, 0x29, 0x28, 0xff, 0xc0, 0x00, 0x14, 0x08, 0x00, 0x64, 0x01, 0x2c,
    0x04, 0x43, 0x11, 0x00, 0x4d, 0x11, 0x00, 0x59, 0x11, 0x00, 0x4b, 0x11, 0x00, 0xff, 0xc4, 0x00, 0x1f, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0xff, 0xc4,
    0x00, 0xb5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05, 0x04, 0x04, 0x00, 0x00, 0x01, 0x7d, 0x01, 0x02, 0x03, 0x00, 0x04,
    0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15,
    0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36,
    0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66,
    0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95,
    0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2,
    0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7,
    0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xff, 0xda, 0x00, 0x0e, 0x04, 0x43, 0x00, 0x4d, 0x00, 0x59, 0x00,
    0x4b, 0x00, 0x00, 0x3f, 0x00, 0xfa, 0xa6, 0xbe, 0xa9, 0xaf, 0xaa, 0x6b, 0xe8, 0xfa, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0xbe, 0x73, 0xfd, 0x90, 0x7f, 0xe6, 0x6d, 0xff,
    0x00, 0xb7, 0x4f, 0xfd, 0xad, 0x45, 0x14, 0x57, 0xd1, 0x94, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45,
    0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45,
    0x14, 0x51, 0x45, 0x7c, 0xe7, 0xfb, 0x20, 0xff, 0x00, 0xcc, 0xdb, 0xff, 0x00, 0x6e, 0x9f, 0xfb, 0x5a, 0x8a, 0x28, 0xaf, 0xa3, 0x28, 0xa2, 0x8a,
    0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a,
    0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a,
    0xf1, 0x6f, 0xda, 0x3f, 0xc6, 0xde, 0x20, 0xf0, 0x77, 0xfc, 0x23, 0xdf, 0xf0, 0x8e, 0x6a, 0x1f, 0x63, 0xfb, 0x5f, 0xda, 0x3c, 0xef, 0xdc, 0xc7,
    0x26, 0xfd, 0x9e, 0x56, 0xdf, 0xbe, 0xa7, 0x18, 0xdc, 0xdd, 0x31, 0xd6, 0x8a, 0x28, 0xaf, 0x69, 0xa2, 0x8a, 0x2b, 0xc5, 0xbf, 0x67, 0x0f, 0x1b,
    0x78, 0x83, 0xc6, 0x3f, 0xf0, 0x90, 0xff, 0x00, 0xc2, 0x47, 0xa8, 0x7d, 0xb3, 0xec, 0x9f, 0x67, 0xf2, 0x7f, 0x73, 0x1c, 0x7b, 0x37, 0xf9, 0xbb,
    0xbe, 0xe2, 0x8c, 0xe7, 0x6a, 0xf5, 0xcf, 0x4a, 0x28, 0xa2, 0x8f, 0xda, 0x3f, 0xc6, 0xde, 0x20, 0xf0, 0x77, 0xfc, 0x23, 0xdf, 0xf0, 0x8e, 0x6a,
    0x1f, 0x63, 0xfb, 0x5f, 0xda, 0x3c, 0xef, 0xdc, 0xc7, 0x26, 0xfd, 0x9e, 0x56, 0xdf, 0xbe, 0xa7, 0x18, 0xdc, 0xdd, 0x31, 0xd6, 0x8a, 0x28, 0xaf,
    0x69, 0xa2, 0x8a, 0x2b, 0xe7, 0x3f, 0xd9, 0x07, 0xfe, 0x66, 0xdf, 0xfb, 0x74, 0xff, 0x00, 0xda, 0xd4, 0x51, 0x45, 0x74, 0x7f, 0xb4, 0x7f, 0x8d,
    0xbc, 0x41, 0xe0, 0xef, 0xf8, 0x47, 0xbf, 0xe1, 0x1c, 0xd4, 0x3e, 0xc7, 0xf6, 0xbf, 0xb4, 0x79, 0xdf, 0xb9, 0x8e, 0x4d, 0xfb, 0x3c, 0xad, 0xbf,
    0x7d, 0x4e, 0x31, 0xb9, 0xba, 0x63, 0xad, 0x14, 0x51, 0x5e, 0xd3, 0x45, 0x14, 0x57, 0x8b, 0x7e, 0xce, 0x1e, 0x36, 0xf1, 0x07, 0x8c, 0x7f, 0xe1,
    0x21, 0xff, 0x00, 0x84, 0x8f, 0x50, 0xfb, 0x67, 0xd9, 0x3e, 0xcf, 0xe4, 0xfe, 0xe6, 0x38, 0xf6, 0x6f, 0xf3, 0x77, 0x7d, 0xc5, 0x19, 0xce, 0xd5,
    0xeb, 0x9e, 0x94, 0x51, 0x45, 0x1f, 0xb4, 0x7f, 0x8d, 0xbc, 0x41, 0xe0, 0xef, 0xf8, 0x47, 0xbf, 0xe1, 0x1c, 0xd4, 0x3e, 0xc7, 0xf6, 0xbf, 0xb4,
    0x79, 0xdf, 0xb9, 0x8e, 0x4d, 0xfb, 0x3c, 0xad, 0xbf, 0x7d, 0x4e, 0x31, 0xb9, 0xba, 0x63, 0xad, 0x14, 0x51, 0x5e, 0xd3, 0x45, 0x14, 0x51, 0x45,
    0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x57, 0x8b, 0x7e, 0xd1, 0xfe, 0x36, 0xf1, 0x07, 0x83, 0xbf, 0xe1, 0x1e, 0xff, 0x00,
    0x84, 0x73, 0x50, 0xfb, 0x1f, 0xda, 0xfe, 0xd1, 0xe7, 0x7e, 0xe6, 0x39, 0x37, 0xec, 0xf2, 0xb6, 0xfd, 0xf5, 0x38, 0xc6, 0xe6, 0xe9, 0x8e, 0xb4,
    0x51, 0x45, 0x7b, 0x4d, 0x14, 0x51, 0x5e, 0x2d, 0xfb, 0x38, 0x78, 0xdb, 0xc4, 0x1e, 0x31, 0xff, 0x00, 0x84, 0x87, 0xfe, 0x12, 0x3d, 0x43, 0xed,
    0x9f, 0x64, 0xfb, 0x3f, 0x93, 0xfb, 0x98, 0xe3, 0xd9, 0xbf, 0xcd, 0xdd, 0xf7, 0x14, 0x67, 0x3b, 0x57, 0xae, 0x7a, 0x51, 0x45, 0x14, 0x7e, 0xd1,
    0xfe, 0x36, 0xf1, 0x07, 0x83, 0xbf, 0xe1, 0x1e, 0xff, 0x00, 0x84, 0x73, 0x50, 0xfb, 0x1f, 0xda, 0xfe, 0xd1, 0xe7, 0x7e, 0xe6, 0x39, 0x37, 0xec,
    0xf2, 0xb6, 0xfd, 0xf5, 0x38, 0xc6, 0xe6, 0xe9, 0x8e, 0xb4, 0x51, 0x45, 0x7b, 0x4d, 0x14, 0x51, 0x5f, 0x39, 0xfe, 0xc8, 0x3f, 0xf3, 0x36, 0xff,
    0x00, 0xdb, 0xa7, 0xfe, 0xd6, 0xa2, 0x8a, 0x2b, 0xa3, 0xfd, 0xa3, 0xfc, 0x6d, 0xe2, 0x0f, 0x07, 0x7f, 0xc2, 0x3d, 0xff, 0x00, 0x08, 0xe6, 0xa1,
    0xf6, 0x3f, 0xb5, 0xfd, 0xa3, 0xce, 0xfd, 0xcc, 0x72, 0x6f, 0xd9, 0xe5, 0x6d, 0xfb, 0xea, 0x71, 0x8d, 0xcd, 0xd3, 0x1d, 0x68, 0xa2, 0x8a, 0xf6,
    0x9a, 0x28, 0xa2, 0xbc, 0x5b, 0xf6, 0x70, 0xf1, 0xb7, 0x88, 0x3c, 0x63, 0xff, 0x00, 0x09, 0x0f, 0xfc, 0x24, 0x7a, 0x87, 0xdb, 0x3e, 0xc9, 0xf6,
    0x7f, 0x27, 0xf7, 0x31, 0xc7, 0xb3, 0x7f, 0x9b, 0xbb, 0xee, 0x28, 0xce, 0x76, 0xaf, 0x5c, 0xf4, 0xa2, 0x8a, 0x28, 0xfd, 0xa3, 0xfc, 0x6d, 0xe2,
    0x0f, 0x07, 0x7f, 0xc2, 0x3d, 0xff, 0x00, 0x08, 0xe6, 0xa1, 0xf6, 0x3f, 0xb5, 0xfd, 0xa3, 0xce, 0xfd, 0xcc, 0x72, 0x6f, 0xd9, 0xe5, 0x6d, 0xfb,
    0xea, 0x71, 0x8d, 0xcd, 0xd3, 0x1d, 0x68, 0xa2, 0x8a, 0xf6, 0x9a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0xbe, 0x73, 0xfd, 0xaf, 0xbf, 0xe6, 0x52, 0xff, 0x00, 0xb7, 0xbf, 0xfd, 0xa3, 0x45, 0x14, 0x57, 0xd1, 0x94, 0x51, 0x45, 0x7c, 0xe7, 0xfb,
    0x20, 0xff, 0x00, 0xcc, 0xdb, 0xff, 0x00, 0x6e, 0x9f, 0xfb, 0x5a, 0x8a, 0x28, 0xa3, 0xf6, 0xbe, 0xff, 0x00, 0x99, 0x4b, 0xfe, 0xde, 0xff, 0x00,
    0xf6, 0x8d, 0x14, 0x51, 0x5f, 0x46, 0x51, 0x45, 0x15, 0xf3, 0x9f, 0xec, 0x83, 0xff, 0x00, 0x33, 0x6f, 0xfd, 0xba, 0x7f, 0xed, 0x6a, 0x28, 0xa2,
    0x8f, 0xda, 0xfb, 0xfe, 0x65, 0x2f, 0xfb, 0x7b, 0xff, 0x00, 0xda, 0x34, 0x51, 0x45, 0x7d, 0x19, 0x45, 0x14, 0x57, 0xce, 0x7f, 0xb2, 0x0f, 0xfc,
    0xcd, 0xbf, 0xf6, 0xe9, 0xff, 0x00, 0xb5, 0xa8, 0xa2, 0x8a, 0x3f, 0x6b, 0xef, 0xf9, 0x94, 0xbf, 0xed, 0xef, 0xff, 0x00, 0x68, 0xd1, 0x45, 0x15,
    0xf4, 0x65, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x45, 0x14, 0x51, 0x5f, 0x39, 0xfe, 0xd7, 0xdf, 0xf3, 0x29, 0x7f,
    0xdb, 0xdf, 0xfe, 0xd1, 0xa2, 0x8a, 0x2b, 0xe8, 0xca, 0x28, 0xa2, 0xbe, 0x73, 0xfd, 0x90, 0x7f, 0xe6, 0x6d, 0xff, 0x00, 0xb7, 0x4f, 0xfd, 0xad,
    0x45, 0x14, 0x51, 0xfb, 0x5f, 0x7f, 0xcc, 0xa5, 0xff, 0x00, 0x6f, 0x7f, 0xfb, 0x46, 0x8a, 0x28, 0xaf, 0xa3, 0x28, 0xa2, 0x8a, 0xf9, 0xcf, 0xf6,
    0x41, 0xff, 0x00, 0x99, 0xb7, 0xfe, 0xdd, 0x3f, 0xf6, 0xb5, 0x14, 0x51, 0x47, 0xed, 0x7d, 0xff, 0x00, 0x32, 0x97, 0xfd, 0xbd, 0xff, 0x00, 0xed,
    0x1a, 0x28, 0xa2, 0xbe, 0x8c, 0xa2, 0x8a, 0x2b, 0xe7, 0x3f, 0xd9, 0x07, 0xfe, 0x66, 0xdf, 0xfb, 0x74, 0xff, 0x00, 0xda, 0xd4, 0x51, 0x45, 0x1f,
    0xb5, 0xf7, 0xfc, 0xca, 0x5f, 0xf6, 0xf7, 0xff, 0x00, 0xb4, 0x68, 0xa2, 0x8a, 0xfa, 0x32, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xaf, 0x16, 0xfd, 0xa3, 0xfc, 0x13, 0xe2, 0x0f, 0x18, 0xff, 0x00, 0xc2, 0x3d, 0xff, 0x00, 0x08, 0xe6, 0x9f, 0xf6,
    0xcf, 0xb2, 0x7d, 0xa3, 0xce, 0xfd, 0xf4, 0x71, 0xec, 0xdf, 0xe5, 0x6d, 0xfb, 0xec, 0x33, 0x9d, 0xad, 0xd3, 0x3d, 0x28, 0xa2, 0x8a, 0xf6, 0x9a,
    0x28, 0xa2, 0xbc, 0x5b, 0xf6, 0x70, 0xf0, 0x4f, 0x88, 0x3c, 0x1d, 0xff, 0x00, 0x09, 0x0f, 0xfc, 0x24, 0x7a, 0x7f, 0xd8, 0xfe, 0xd7, 0xf6, 0x7f,
    0x27, 0xf7, 0xd1, 0xc9, 0xbf, 0x67, 0x9b, 0xbb, 0xee, 0x31, 0xc6, 0x37, 0x2f, 0x5c, 0x75, 0xa2, 0x8a, 0x28, 0xfd, 0xa3, 0xfc, 0x13, 0xe2, 0x0f,
    0x18, 0xff, 0x00, 0xc2, 0x3d, 0xff, 0x00, 0x08, 0xe6, 0x9f, 0xf6, 0xcf, 0xb2, 0x7d, 0xa3, 0xce, 0xfd, 0xf4, 0x71, 0xec, 0xdf, 0xe5, 0x6d, 0xfb,
    0xec, 0x33, 0x9d, 0xad, 0xd3, 0x3d, 0x28, 0xa2, 0x8a, 0xf6, 0x9a, 0x28, 0xa2, 0xbc, 0x5b, 0xf6, 0x70, 0xf0, 0x4f, 0x88, 0x3c, 0x1d, 0xff, 0x00,
    0x09, 0x0f, 0xfc, 0x24, 0x7a, 0x7f, 0xd8, 0xfe, 0xd7, 0xf6, 0x7f, 0x27, 0xf7, 0xd1, 0xc9, 0xbf, 0x67, 0x9b, 0xbb, 0xee, 0x31, 0xc6, 0x37, 0x2f,
    0x5c, 0x75, 0xa2, 0x8a, 0x28, 0xfd, 0xa3, 0xfc, 0x13, 0xe2, 0x0f, 0x18, 0xff, 0x00, 0xc2, 0x3d, 0xff, 0x00, 0x08, 0xe6, 0x9f, 0xf6, 0xcf, 0xb2,
    0x7d, 0xa3, 0xce, 0xfd, 0xf4, 0x71, 0xec, 0xdf, 0xe5, 0x6d, 0xfb, 0xec, 0x33, 0x9d, 0xad, 0xd3, 0x3d, 0x28, 0xa2, 0x8a, 0xf6, 0x9a, 0x28, 0xa2,
    0xbc, 0x5b, 0xf6, 0x70, 0xf0, 0x4f, 0x88, 0x3c, 0x1d, 0xff, 0x00, 0x09, 0x0f, 0xfc, 0x24, 0x7a, 0x7f, 0xd8, 0xfe, 0xd7, 0xf6, 0x7f, 0x27, 0xf7,
    0xd1, 0xc9, 0xbf, 0x67, 0x9b, 0xbb, 0xee, 0x31, 0xc6, 0x37, 0x2f, 0x5c, 0x75, 0xa2, 0x8a, 0x28, 0xfd, 0xa3, 0xfc, 0x13, 0xe2, 0x0f, 0x18, 0xff,
    0x00, 0xc2, 0x3d, 0xff, 0x00, 0x08, 0xe6, 0x9f, 0xf6, 0xcf, 0xb2, 0x7d, 0xa3, 0xce, 0xfd, 0xf4, 0x71, 0xec, 0xdf, 0xe5, 0x6d, 0xfb, 0xec, 0x33,
    0x9d, 0xad, 0xd3, 0x3d, 0x28, 0xa2, 0x8a, 0xf6, 0x9a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0xbc,
    0x5b, 0xf6, 0x8f, 0xf0, 0x4f, 0x88, 0x3c, 0x63, 0xff, 0x00, 0x08, 0xf7, 0xfc, 0x23, 0x9a, 0x7f, 0xdb, 0x3e, 0xc9, 0xf6, 0x8f, 0x3b, 0xf7, 0xd1,
    0xc7, 0xb3, 0x7f, 0x95, 0xb7, 0xef, 0xb0, 0xce, 0x76, 0xb7, 0x4c, 0xf4, 0xa2, 0x8a, 0x2b, 0xda, 0x68, 0xa2, 0x8a, 0xf1, 0x6f, 0xd9, 0xc3, 0xc1,
    0x3e, 0x20, 0xf0, 0x77, 0xfc, 0x24, 0x3f, 0xf0, 0x91, 0xe9, 0xff, 0x00, 0x63, 0xfb, 0x5f, 0xd9, 0xfc, 0x9f, 0xdf, 0x47, 0x26, 0xfd, 0x9e, 0x6e,
    0xef, 0xb8, 0xc7, 0x18, 0xdc, 0xbd, 0x71, 0xd6, 0x8a, 0x28, 0xa3, 0xf6, 0x8f, 0xf0, 0x4f, 0x88, 0x3c, 0x63, 0xff, 0x00, 0x08, 0xf7, 0xfc, 0x23,
    0x9a, 0x7f, 0xdb, 0x3e, 0xc9, 0xf6, 0x8f, 0x3b, 0xf7, 0xd1, 0xc7, 0xb3, 0x7f, 0x95, 0xb7, 0xef, 0xb0, 0xce, 0x76, 0xb7, 0x4c, 0xf4, 0xa2, 0x8a,
    0x2b, 0xda, 0x68, 0xa2, 0x8a, 0xf1, 0x6f, 0xd9, 0xc3, 0xc1, 0x3e, 0x20, 0xf0, 0x77, 0xfc, 0x24, 0x3f, 0xf0, 0x91, 0xe9, 0xff, 0x00, 0x63, 0xfb,
    0x5f, 0xd9, 0xfc, 0x9f, 0xdf, 0x47, 0x26, 0xfd, 0x9e, 0x6e, 0xef, 0xb8, 0xc7, 0x18, 0xdc, 0xbd, 0x71, 0xd6, 0x8a, 0x28, 0xa3, 0xf6, 0x8f, 0xf0,
    0x4f, 0x88, 0x3c, 0x63, 0xff, 0x00, 0x08, 0xf7, 0xfc, 0x23, 0x9a, 0x7f, 0xdb, 0x3e, 0xc9, 0xf6, 0x8f, 0x3b, 0xf7, 0xd1, 0xc7, 0xb3, 0x7f, 0x95,
    0xb7, 0xef, 0xb0, 0xce, 0x76, 0xb7, 0x4c, 0xf4, 0xa2, 0x8a, 0x2b, 0xda, 0x68, 0xa2, 0x8a, 0xf1, 0x6f, 0xd9, 0xc3, 0xc1, 0x3e, 0x20, 0xf0, 0x77,
    0xfc, 0x24, 0x3f, 0xf0, 0x91, 0xe9, 0xff, 0x00, 0x63, 0xfb, 0x5f, 0xd9, 0xfc, 0x9f, 0xdf, 0x47, 0x26, 0xfd, 0x9e, 0x6e, 0xef, 0xb8, 0xc7, 0x18,
    0xdc, 0xbd, 0x71, 0xd6, 0x8a, 0x28, 0xa3, 0xf6, 0x8f, 0xf0, 0x4f, 0x88, 0x3c, 0x63, 0xff, 0x00, 0x08, 0xf7, 0xfc, 0x23, 0x9a, 0x7f, 0xdb, 0x3e,
    0xc9, 0xf6, 0x8f, 0x3b, 0xf7, 0xd1, 0xc7, 0xb3, 0x7f, 0x95, 0xb7, 0xef, 0xb0, 0xce, 0x76, 0xb7, 0x4c, 0xf4, 0xa2, 0x8a, 0x2b, 0xda, 0x68, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2,
    0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x28, 0xa2, 0x8a, 0x2b, 0xff, 0xd9,
];

#[test]
fn a_scan_inside_a_shared_form_is_edited_on_its_page_only() {
    let words = two_lines();
    let px = draw(600, 200, &words, 0);
    let data = pdfcraft_filters::encode_flate(&px);
    let form = b"q 300 0 0 100 0 0 cm /Im0 Do Q".to_vec();
    let page = b"q /Fm0 Do Q".to_vec();
    let stream =
        |dict: &str, d: &[u8]| [format!("<< {dict} /Length {} >>\nstream\n", d.len()).into_bytes(), d.to_vec(), b"\nendstream".to_vec()].concat();
    let page_dict = |contents: usize| {
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 100] /Resources << /XObject << /Fm0 7 0 R >> /Font << /PCHelv 6 0 R >> >> /Contents {contents} 0 R >>").into_bytes()
    };
    let objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 8 0 R] /Count 2 >>".to_vec(),
        page_dict(4),
        stream("", &page),
        stream("/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode", &data),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 300 100] /Resources << /XObject << /Im0 5 0 R >> >>", &form),
        page_dict(9),
        stream("", &page),
    ];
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
    crate::stamp_invisible_text(&mut doc, 0, "OCR", ocr_layer(&words, 0.5, 100.0).into_bytes(), &[]).unwrap();
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let lines = crate::text_lines(&doc, 0).unwrap();
    assert!(lines.iter().all(|l| l.scanned), "text over a scan drawn by a form is scanned text: {lines:?}");
    let look = scan_look(&doc, 0, 0).unwrap();
    assert!((look.size - 20.8).abs() < 1.5, "{look:?}");
    crate::replace_line(&mut doc, 0, 0, "Goodbye").unwrap();
    let doc = reopen(&doc);
    let pixels = |page: usize| {
        let img = placed::shown_images(&doc, page).unwrap().remove(0);
        assert_eq!(img.forms.len(), 1);
        let obj = doc.get(img.object);
        let Object::Stream(s) = &*obj else { panic!("not a stream") };
        (img, Raster::load(&doc, s).unwrap().data)
    };
    let (img0, edited) = pixels(0);
    let (img1, kept) = pixels(1);
    assert_ne!(img0.forms[0].form, img1.forms[0].form, "the edited page draws a copy of the form");
    assert_eq!(img1.forms[0].form.num, 7, "the other page keeps the original form");
    assert_eq!(kept, px, "the other page's picture is unchanged");
    assert!((40..70).all(|y| (44..256).all(|x| edited[y * 600 + x] > 200)), "the letters are erased on the edited page");
    assert_eq!(edited[130 * 600 + 52], INK);
}

/// A look-alike face from the models directory, or `None` (the test skips).
fn model_face(file: &str, family: &str) -> Option<Face> {
    let dir = std::env::var_os("PDFCRAFT_MODELS")?;
    Face::from_file(&std::path::Path::new(&dir).join(file), family, pdfcraft_fonts::faces::Source::LookAlike)
}

/// A one-line scan of `text` set in `face` at 50 pixels to the em (12 pt at 300 dpi), slightly
/// soft, with its recognised words over it.
fn face_scan(face: &Face, text: &str) -> Document {
    let (w, h) = (1400usize, 120usize);
    let (size, base, x0) = (50.0, 85.0, 20.0);
    let mut glyphs = Vec::new();
    let mut words: Vec<(String, f64, f64)> = Vec::new();
    let mut pen = x0;
    for c in text.chars() {
        let g = face.glyph(c).unwrap_or(GlyphPath { ops: Vec::new(), advance: 0.25, bbox: [0.0; 4] });
        let adv = g.advance * size;
        if c.is_whitespace() {
            words.push((String::new(), pen + adv, pen + adv));
        } else {
            match words.last_mut() {
                Some(wd) if !wd.0.is_empty() || wd.1 == wd.2 => {
                    wd.0.push(c);
                    wd.2 = pen + adv;
                }
                _ => words.push((c.to_string(), pen, pen + adv)),
            }
        }
        glyphs.push((g, Matrix([size / 1000.0, 0.0, 0.0, -size / 1000.0, pen, base])));
        pen += adv;
    }
    let placed: Vec<ink::Placed> = glyphs.iter().map(|(g, m)| ink::Placed { glyph: g, to_px: *m }).collect();
    let look = ink::InkLook { blur: 0.4, stroke: None, own: None, origin: [0.0, base], up: [0.0, -1.0], band: (0.0, 0.0) };
    let grid = ink::coverage(&placed, &look, w, h).unwrap();
    let mut px = vec![PAPER; w * h];
    for gy in 0..grid.h {
        for gx in 0..grid.w {
            let (x, y) = (grid.x0 as usize + gx, grid.y0 as usize + gy);
            let c = grid.v[gy * grid.w + gx];
            px[y * w + x] = (f32::from(PAPER) * (1.0 - c) + f32::from(INK) * c).round() as u8;
        }
    }
    let boxes: Vec<Word> = words
        .iter()
        .filter(|wd| !wd.0.is_empty())
        .map(|wd| Word { text: Box::leak(wd.0.clone().into_boxed_str()), px: [wd.1, base - 0.75 * size, wd.2, base + 0.21 * size] })
        .collect();
    scan_pdf(
        (w as f64 * 0.24, h as f64 * 0.24),
        &format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode"),
        &pdfcraft_filters::encode_flate(&px),
        &format!("{} 0 0 {} 0 0 cm", w as f64 * 0.24, h as f64 * 0.24),
        &ocr_layer(&boxes, 0.24, h as f64 * 0.24),
        &[],
    )
}

#[test]
fn serif_sans_and_italic_are_read_from_the_letters() {
    let faces = [
        ("lookalike-arimo.ttf", false, false),
        ("lookalike-arimo-italic.ttf", false, true),
        ("lookalike-tinos-regular.ttf", true, false),
        ("lookalike-tinos-italic.ttf", true, true),
    ];
    let text = "The committee reviewed the quarterly figures and found them sound";
    for (file, serif, italic) in faces {
        let Some(face) = model_face(file, file) else {
            eprintln!("skipped: no {file} in PDFCRAFT_MODELS");
            return;
        };
        let doc = face_scan(&face, text);
        let look = scan_look(&doc, 0, 0).unwrap();
        assert_eq!((look.serif, look.italic), (serif, italic), "{file}: {look:?}");
        if italic {
            assert!((8.0..20.0).contains(&look.slant), "{file}: {look:?}");
        } else {
            assert!(look.slant.abs() < 4.0, "{file}: {look:?}");
        }
    }
}

/// A Hebrew line on the synthetic scan: "שלום עולם" read right to left, so "שלום" is the right
/// box (x 160–260) and "עולם" the left one (40–140); each word drawn in visual order in an
/// invisible font, the right word first, as Scan & OCR writes right-to-left text.
fn hebrew_scan() -> Document {
    let boxes = [("שלום", [160.0, 34.0, 260.0, 76.0]), ("עולם", [40.0, 34.0, 140.0, 76.0])];
    let words: Vec<Word> = boxes.iter().map(|(t, px)| Word { text: t, px: *px }).collect();
    let px = draw(600, 200, &words, 0);
    let mut glyphs: Vec<String> = Vec::new();
    let mut layer = String::from("/OCR BMC\nBT\n3 Tr\n/PCHebT 1 Tf\n");
    for (text, [l, t, r, b]) in boxes {
        let visual: String = text.chars().rev().collect();
        let mut codes = String::new();
        for c in visual.chars() {
            let i = glyphs.iter().position(|g| g == &c.to_string()).unwrap_or_else(|| {
                glyphs.push(c.to_string());
                glyphs.len() - 1
            });
            codes.push_str(&format!("{:02X}", i + 1));
        }
        let em = (b - t) * 0.5 / 0.93;
        let n = visual.chars().count() as f64;
        layer.push_str(&format!(
            "{} 0 0 {} {} {} Tm <{codes}> Tj\n",
            num((r - l) * 0.5 / n),
            num(em),
            num(l * 0.5),
            num(100.0 - b * 0.5 + em * 0.21)
        ));
    }
    layer.push_str("ET\nEMC\n");
    let mut doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &pdfcraft_filters::encode_flate(&px),
        "300 0 0 100 0 0 cm",
        "",
        &[],
    );
    crate::stamp_invisible_text(&mut doc, 0, "OCR", layer.into_bytes(), &[("PCHebT".to_string(), glyphs)]).unwrap();
    doc
}

#[test]
fn a_right_to_left_scanned_word_is_replaced_from_the_right() {
    let Some(face) = model_face("lookalike-sanshebrew.ttf", "Noto Sans Hebrew") else {
        eprintln!("skipped: no Hebrew look-alike in PDFCRAFT_MODELS");
        return;
    };
    pdfcraft_fonts::faces::override_on_this_thread(Some(face));
    for ink in [ScanInk::Vector, ScanInk::Raster] {
        let mut doc = hebrew_scan();
        let lines = crate::text_lines(&doc, 0).unwrap();
        assert_eq!((lines[0].text.as_str(), lines[0].rtl, lines[0].scanned), ("שלום עולם", true, true), "{lines:?}");
        // The first word as read is the right one.
        assert_eq!(word_range(&lines[0], 0), Some(1..2));
        edit_scanned(&mut doc, 0, 0, Some(0), "בית", &BlockStyle { scan_ink: Some(ink), ..Default::default() }).unwrap();
        let doc = reopen(&doc);
        let lines = crate::text_lines(&doc, 0).unwrap();
        assert_eq!((lines[0].text.as_str(), lines[0].rtl, lines[0].scanned), ("בית עולם", true, true), "{ink:?}: {lines:?}");
        // The new word ends where the old one's ink did (x 248 px = 124 pt); the left word stays.
        let right = lines[0].words.iter().map(|w| w.quad[1][0]).fold(f64::MIN, f64::max);
        assert!((right - 124.0).abs() < 3.0, "{ink:?}: {right}");
        let (after, _) = image_pixels(&doc);
        assert_eq!(after.data[60 * 600 + 52], INK, "{ink:?}: the left word keeps its letters");
        // The new word's own letters can be edited again, first word first.
        assert_eq!(word_range(&lines[0], 0).map(|r| r.start), Some(lines[0].words.len() - 1));
    }
}

#[test]
fn the_family_of_a_scanned_line_is_matched_among_the_look_alikes() {
    let cases = [
        ("lookalike-carlito-regular.ttf", &["Calibri"][..], false),
        // Fixed pitch, either of the fixed-pitch families.
        ("lookalike-cousine-regular.ttf", &["Courier New", "Consolas"][..], true),
        ("lookalike-tinos-regular.ttf", &["Times New Roman"][..], false),
        ("lookalike-dejavusans-regular.ttf", &["Verdana"][..], false),
    ];
    let text = "The committee reviewed the quarterly figures and found them sound";
    for (file, family, mono) in cases {
        let Some(face) = model_face(file, file) else {
            eprintln!("skipped: no {file} in PDFCRAFT_MODELS");
            return;
        };
        let doc = face_scan(&face, text);
        let look = scan_look(&doc, 0, 0).unwrap();
        assert!(look.family.as_deref().is_some_and(|f| family.contains(&f)), "{file}: {:?}", look.families);
        assert_eq!(look.monospace, mono, "{file}");
        // At most six faces are drawn and compared.
        assert!(look.families.iter().filter(|f| f.shape.is_some()).count() <= 6, "{:?}", look.families);
    }
}

#[test]
fn bold_is_read_against_the_matched_face_s_own_strokes() {
    let text = "The committee reviewed the quarterly figures and found them sound";
    for (file, bold) in [
        ("lookalike-carlito-regular.ttf", false),
        ("lookalike-carlito-bold.ttf", true),
        ("lookalike-tinos-regular.ttf", false),
        ("lookalike-tinos-bold.ttf", true),
    ] {
        let Some(face) = model_face(file, file) else {
            eprintln!("skipped: no {file} in PDFCRAFT_MODELS");
            return;
        };
        let look = scan_look(&face_scan(&face, text), 0, 0).unwrap();
        let [reg, heavy] = look.face_stroke.unwrap();
        assert!(heavy > reg * 1.1, "{file}: {reg} {heavy}");
        assert_eq!(look.weight == Weight::Bold, bold, "{file}: stroke {} vs {reg}/{heavy}", look.stroke_xh);
    }
}

#[test]
fn a_heavy_page_reads_regular_relative_to_its_own_weight() {
    // Every line of a page thickened alike (a dark scan) is the page's regular weight; only a
    // line heavier than the page's own is bold.
    let fs = [0.20, 0.30];
    assert_eq!(bold_by_face(0.27, fs, None), Some(true));
    assert_eq!(bold_by_face(0.27, fs, Some(1.3)), Some(false));
    assert_eq!(bold_by_face(0.36, fs, Some(1.3)), Some(true));
    assert_eq!(bold_by_face(0.19, fs, Some(0.8)), Some(false));
    assert_eq!(bold_by_face(f64::NAN, fs, None), None);
    assert_eq!(bold_by_face(0.2, [0.0, 0.3], None), None);
}

#[test]
fn arabic_presentation_forms_a_face_lacks_are_drawn_joined() {
    let Some(face) = model_face("lookalike-naskharabic.ttf", "Noto Naskh Arabic") else {
        eprintln!("skipped: no Arabic look-alike in PDFCRAFT_MODELS");
        return;
    };
    let metrics = Metrics::new(Some(face.clone()), Family::Helvetica, false);
    let isolated = face.glyph('\u{0628}').unwrap();
    // Medial beh (U+FE92) and final beh (U+FE90): joined forms, whether the face maps them or
    // shapes them; never the isolated letter standing in.
    for form in ['\u{FE92}', '\u{FE90}', '\u{FE91}'] {
        let g = metrics.outline(form).unwrap();
        assert!(g.bbox != isolated.bbox || g.advance != isolated.advance, "U+{:04X} is drawn isolated", form as u32);
    }
    let medial = metrics.outline('\u{FE92}').unwrap();
    assert!(medial.advance < isolated.advance * 0.8, "{} vs {}", medial.advance, isolated.advance);
    // The isolated form is the letter itself; lam-alef is one glyph.
    let iso = metrics.outline('\u{FE8F}').unwrap();
    assert!((iso.advance - isolated.advance).abs() < 1e-9);
    assert!(metrics.outline('\u{FEFB}').is_some_and(|g| !g.ops.is_empty()));
}

#[test]
fn a_line_redrawn_as_outlines_is_edited_again_with_its_stored_look() {
    let Some(face) = model_face("lookalike-tinos-bold.ttf", "Tinos") else {
        eprintln!("skipped: no Tinos in PDFCRAFT_MODELS");
        return;
    };
    let mut doc = face_scan(&face, "The committee reviewed the quarterly figures");
    let before = scan_look(&doc, 0, 0).unwrap();
    let vector = BlockStyle { scan_ink: Some(ScanInk::Vector), ..Default::default() };
    edit_scanned(&mut doc, 0, 0, None, "Every figure was checked twice", &vector).unwrap();
    let mut doc = reopen(&doc);
    // The scan has no ink left under the line; its look comes from what the edit stored.
    assert!(page_content(&doc).contains("/PCLook"), "{}", page_content(&doc));
    let lines = crate::text_lines(&doc, 0).unwrap();
    assert_eq!(lines[0].text, "Every figure was checked twice");
    let again = scan_look(&doc, 0, 0).unwrap();
    assert!((again.size - before.size).abs() < 0.05 * before.size, "{} vs {}", again.size, before.size);
    assert_eq!(
        (again.family.as_deref(), again.weight, again.serif, again.italic),
        (before.family.as_deref(), before.weight, before.serif, before.italic)
    );
    assert!(again.ink.iter().zip(before.ink).all(|(a, b)| (a - b).abs() < 0.02), "{:?} vs {:?}", again.ink, before.ink);
    // A word of it edited again (outlines): its old letters go, the new ones carry the look on.
    edit_scanned(&mut doc, 0, 0, Some(1), "number", &vector).unwrap();
    let doc2 = reopen(&doc);
    assert_eq!(crate::text_lines(&doc2, 0).unwrap()[0].text, "Every number was checked twice");
    let content = page_content(&doc2);
    assert_eq!(content.matches("/PCScanInk").count(), 5, "one group per word drawn: {content}");
    let third = scan_look(&doc2, 0, 0).unwrap();
    assert!((third.size - before.size).abs() < 0.05 * before.size);
    // Or drawn into the scan, in the stored ink.
    let mut doc3 = reopen(&doc);
    edit_scanned(&mut doc3, 0, 0, None, "Into the scan it goes", &BlockStyle { scan_ink: Some(ScanInk::Raster), ..Default::default() }).unwrap();
    let doc3 = reopen(&doc3);
    assert!(!page_content(&doc3).contains("/PCScanInk"), "the outlines are gone");
    let (r, _) = image_pixels(&doc3);
    assert!(r.data.iter().filter(|v| **v < 100).count() > 500, "the new letters are in the scan");
    let look = scan_look(&doc3, 0, 0).unwrap();
    assert!((look.size - before.size).abs() < 0.1 * before.size, "{} vs {}", look.size, before.size);
}

/// The page image object a document shows, and its stream.
fn image_stream(doc: &Document) -> (pdfcraft_cos::ObjRef, pdfcraft_cos::Stream) {
    let img = crate::images::page_images(doc, 0).unwrap().into_iter().find(|i| !i.is_form).unwrap();
    let r = img.object.unwrap();
    let Object::Stream(s) = &*doc.get(r) else { panic!("not a stream") };
    (r, s.clone())
}

#[test]
fn a_page_image_is_decoded_once_and_the_edited_one_is_kept_decoded() {
    let (doc0, _) = flate_scan(3);
    pdfcraft_fonts::faces::override_on_this_thread(None);
    // The same edit twice from the same page (an undo between): the second starts from the
    // decoded picture kept by the first and gives the same result.
    let mut a = doc0.clone();
    crate::replace_word(&mut a, 0, 0, 1, "earth").unwrap();
    let mut b = doc0.clone();
    crate::replace_word(&mut b, 0, 0, 1, "earth").unwrap();
    assert_eq!(image_pixels(&a).0.data, image_pixels(&b).0.data);
    // The edited picture is kept as its samples, and they are what it decodes to, saved and
    // reopened too (`/Length` aside, the stream is the same).
    let (r, s) = image_stream(&a);
    let kept = cache::image(&cache::Key::of(r, &s)).expect("kept");
    assert_eq!(kept.data, image_pixels(&a).0.data);
    let reopened = reopen(&a);
    let (r2, s2) = image_stream(&reopened);
    assert_eq!(cache::Key::of(r2, &s2), cache::Key::of(r, &s));
    // A picture whose dictionary differs is another picture.
    let mut other = s.clone();
    other.dict.set(b"Decode".to_vec(), Object::Array(vec![Object::Int(1), Object::Int(0)]));
    assert_ne!(cache::Key::of(r, &other), cache::Key::of(r, &s));
    // A second edit of the edited page starts from the kept samples and leaves "Hello" alone.
    let before = image_pixels(&a).0.data;
    crate::replace_word(&mut a, 0, 1, 0, "Third").unwrap();
    let (_, outside) = diff(&before, &image_pixels(&a).0.data, 600, [30, 90, 165, 152]);
    assert_eq!(outside, 0);
}

/// [`flate_scan`]'s picture under another text layer (`layer` words, in image pixels).
fn flate_scan_with(layer: &[Word]) -> (Document, Vec<u8>) {
    let px = draw(600, 200, &two_lines(), 0);
    let doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &pdfcraft_filters::encode_flate(&px),
        "300 0 0 100 0 0 cm",
        &ocr_layer(layer, 0.5, 100.0),
        &[],
    );
    (doc, px)
}

/// Whether the picture has ink (darker than half way to the paper) in the pixel box `b`.
fn has_ink(px: &[u8], w: usize, b: [usize; 4]) -> bool {
    (b[1]..=b[3]).any(|y| (b[0]..=b[2]).any(|x| px.get(y * w + x).is_some_and(|v| *v < 128)))
}

#[test]
fn a_line_drawn_by_one_operator_is_edited_word_by_word() {
    // An OCR layer that writes each line with one `Tj`: its words are found in the picture, and
    // a word of it is repainted alone.
    let (mut doc, before) = flate_scan_with(&[
        Word { text: "Hello world", px: [40.0, 34.0, 260.0, 76.0] },
        Word { text: "Second line", px: [40.0, 104.0, 230.0, 146.0] },
    ]);
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let line = &crate::text_lines(&doc, 0).unwrap()[0];
    assert_eq!(line.words.len(), 1);
    assert_eq!(word_range(line, 1), Some(1..2));
    crate::replace_word(&mut doc, 0, 0, 1, "earth").unwrap();
    let (after, _) = image_pixels(&doc);
    let (inside, outside) = diff(&before, &after.data, 600, [148, 20, 275, 82]);
    assert!(inside > 100);
    assert_eq!(outside, 0, "\"Hello\" keeps its pixels");
    assert!(!has_ink(&after.data, 600, [150, 30, 270, 76]), "all of \"world\" is erased");
    let lines = crate::text_lines(&doc, 0).unwrap();
    let texts: Vec<(&str, bool)> = lines.iter().map(|l| (l.text.as_str(), l.scanned)).collect();
    assert!(texts.contains(&("Hello", true)) && texts.contains(&("earth", false)) && texts.contains(&("Second line", true)), "{texts:?}");
    // The same through the paragraph: one word changed is that word repainted.
    let (mut doc, before) = flate_scan_with(&[
        Word { text: "Hello world", px: [40.0, 34.0, 260.0, 76.0] },
        Word { text: "Second line", px: [40.0, 104.0, 230.0, 146.0] },
    ]);
    crate::replace_block(&mut doc, 0, 0, "Hello earth Second line").unwrap();
    let (_, outside) = diff(&before, &image_pixels(&doc).0.data, 600, [148, 20, 275, 82]);
    assert_eq!(outside, 0);
}

#[test]
fn a_text_layer_off_its_letters_is_lined_up_with_them() {
    // Every recognised box 24 pixels (12 pt) right of its letters: the word repainted is the
    // letters' word, wholly, and its neighbour is left alone.
    let shifted = |w: &Word| Word { text: w.text, px: [w.px[0] + 24.0, w.px[1], w.px[2] + 24.0, w.px[3]] };
    let (mut doc, before) = flate_scan_with(&two_lines().iter().map(shifted).collect::<Vec<_>>());
    pdfcraft_fonts::faces::override_on_this_thread(None);
    crate::replace_word(&mut doc, 0, 0, 1, "earth").unwrap();
    let (after, _) = image_pixels(&doc);
    let (_, outside) = diff(&before, &after.data, 600, [148, 20, 275, 82]);
    assert_eq!(outside, 0, "\"Hello\" keeps its pixels");
    assert!(!has_ink(&after.data, 600, [150, 30, 270, 76]), "all of \"world\" is erased");
    // The line's layer is written again over the letters: "Hello" now starts where its ink does
    // (its first stem at 52 px = 26 pt), not where the old box did (32 pt).
    let lines = crate::text_lines(&doc, 0).unwrap();
    let hello = lines.iter().find(|l| l.text == "Hello").unwrap();
    assert!((hello.rect[0] - 26.0).abs() < 1.5, "{:?}", hello.rect);
    // Boxes that sit on their letters stay where they are.
    let boxes = [(10.0, 30.0), (40.0, 60.0)];
    let inked: Vec<bool> = (0..80).map(|c| (12..28).contains(&c) || (41..59).contains(&c)).collect();
    assert_eq!(look::align_boxes(&boxes, &inked, &|c| c as f64 + 0.5, 1.0, 20.0), boxes.to_vec());
    // Shifted ones are moved back.
    let off = [(18.0, 38.0), (48.0, 68.0)];
    let fixed = look::align_boxes(&off, &inked, &|c| c as f64 + 0.5, 1.0, 20.0);
    assert!(fixed.iter().zip(&boxes).all(|(a, b)| (a.0 - b.0).abs() < 2.5 && (a.1 - b.1).abs() < 2.5), "{fixed:?}");
}

#[test]
fn a_redrawn_line_never_runs_into_the_ink_after_it() {
    // A rule on the row (ink with no recognised word) 40 px after the line: the line retyped
    // longer is condensed, then made smaller, to stop a word space before it.
    let words = two_lines();
    let mut px = draw(600, 200, &words, 0);
    for y in 34..76 {
        for x in 300..306 {
            px[y * 600 + x] = INK;
        }
    }
    let mut doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &pdfcraft_filters::encode_flate(&px),
        "300 0 0 100 0 0 cm",
        &ocr_layer(&words, 0.5, 100.0),
        &[],
    );
    pdfcraft_fonts::faces::override_on_this_thread(None);
    crate::replace_line(&mut doc, 0, 0, "Hello wonderfully").unwrap();
    let (after, _) = image_pixels(&doc);
    assert!(has_ink(&after.data, 600, [300, 40, 305, 70]), "the rule stays");
    let lines = crate::text_lines(&doc, 0).unwrap();
    let new = lines.iter().find(|l| l.text == "wonderfully").expect("the new word");
    // The rule starts at 150 pt; the new letters end before it, after "Hello" (kept).
    assert!(new.rect[2] < 150.0, "{:?}", new.rect);
    assert!(new.rect[0] > 72.0, "{:?}", new.rect);
    assert!(lines.iter().any(|l| l.text == "Hello" && l.scanned));
    // A word inserted before a word the rest can't make room for: the two are drawn smaller where
    // the first one stood, "world" keeps its pixels.
    let mut doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &pdfcraft_filters::encode_flate(&px),
        "300 0 0 100 0 0 cm",
        &ocr_layer(&words, 0.5, 100.0),
        &[],
    );
    crate::replace_line(&mut doc, 0, 0, "Hello wonderful world").unwrap();
    let (after, _) = image_pixels(&doc);
    let (_, outside) = diff(&px, &after.data, 600, [30, 20, 155, 82]);
    assert_eq!(outside, 0, "\"world\" and the rule keep their pixels");
    let lines = crate::text_lines(&doc, 0).unwrap();
    let new = lines.iter().find(|l| l.text == "Hello wonderful").expect("the new words");
    assert!(new.rect[2] < 82.0, "{:?}", new.rect);
}

/// [`flate_scan`]'s picture under a layer whose first row is two runs (text objects): "Hello"
/// and "world".
fn two_run_scan() -> (Document, Vec<u8>) {
    let words = two_lines();
    let px = draw(600, 200, &words, 0);
    let layer = ocr_layer(&words, 0.5, 100.0);
    // Each word its own text object.
    let layer = layer.replace(") Tj\n", ") Tj\nET\nBT\n3 Tr\n/PCHelv 1 Tf\n");
    let doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &pdfcraft_filters::encode_flate(&px),
        "300 0 0 100 0 0 cm",
        &layer,
        &[],
    );
    (doc, px)
}

#[test]
fn words_swapped_across_runs_are_repainted_in_place_not_rewrapped() {
    let (mut doc, before) = two_run_scan();
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let lines = crate::text_lines(&doc, 0).unwrap();
    let blocks = crate::text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks[0].text, "Hello world Second line");
    assert!(blocks[0].rows[0].len() == 2, "the first row is two runs: {:?} {:?}", blocks[0].rows, lines.iter().map(|l| &l.text).collect::<Vec<_>>());
    crate::replace_block(&mut doc, 0, 0, "world Hello Second line").unwrap();
    // Only the first row is repainted; the second row stays in the scan and the layer.
    let (after, _) = image_pixels(&doc);
    let (inside, outside) = diff(&before, &after.data, 600, [30, 20, 275, 82]);
    assert!(inside > 100);
    assert_eq!(outside, 0);
    let lines = crate::text_lines(&doc, 0).unwrap();
    let texts: Vec<(&str, bool)> = lines.iter().map(|l| (l.text.as_str(), l.scanned)).collect();
    assert_eq!(texts, [("Second", true), ("line", true), ("world Hello", false)]);
    // A word retyped in the second run alone leaves the first run's pixels as they are.
    let (mut doc, before) = two_run_scan();
    crate::replace_block(&mut doc, 0, 0, "Hello dlrow Second line").unwrap();
    let (_, outside) = diff(&before, &image_pixels(&doc).0.data, 600, [148, 20, 275, 82]);
    assert_eq!(outside, 0);
    // Drawn in a face, the new words are recognised text again: the paragraph reads the swap,
    // still one paragraph of two rows.
    let Some(face) = arimo() else { return };
    pdfcraft_fonts::faces::override_on_this_thread(Some(face));
    let (mut doc, _) = two_run_scan();
    crate::replace_block(&mut doc, 0, 0, "world Hello Second line").unwrap();
    let blocks = crate::text_blocks(&reopen(&doc), 0).unwrap();
    assert_eq!(blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["world Hello Second line"]);
}

#[test]
fn a_misread_with_tall_letters_the_ink_lacks_is_sized_by_its_x_height() {
    // Three lines of the same small letters (no ascenders in the picture), recognised as "Hen"
    // (a capital, small letters), "oven" and "HIM": the first two are measured the same size;
    // a line of capitals only is its capitals' height (its band is theirs, not an x-height).
    let Some(face) = arimo() else { return };
    pdfcraft_fonts::faces::override_on_this_thread(Some(face));
    let words = [
        Word { text: "Hen", px: [40.0, 34.0, 88.0, 76.0] },
        Word { text: "oven", px: [40.0, 104.0, 88.0, 146.0] },
        Word { text: "HIM", px: [300.0, 34.0, 348.0, 76.0] },
    ];
    let px = draw(600, 200, &words, 0);
    let doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &pdfcraft_filters::encode_flate(&px),
        "300 0 0 100 0 0 cm",
        &ocr_layer(&words, 0.5, 100.0),
        &[],
    );
    let lines = crate::text_lines(&doc, 0).unwrap();
    let size = |t: &str| scan_look(&doc, 0, lines.iter().position(|l| l.text == t).unwrap()).unwrap().size;
    let (hen, oven, him) = (size("Hen"), size("oven"), size("HIM"));
    assert!((hen / oven - 1.0).abs() < 0.1, "{hen} vs {oven}");
    assert!(him < 0.85 * oven, "{him} vs {oven}");
}

#[test]
fn new_words_on_a_scan_with_oblong_pixels_are_measured_along_the_line() {
    // A fax-like picture: 2 pixels a point across, 1 down. "Hello" retyped longer must make room
    // in the line's own pixels (twice as many as its size in pixels down says).
    let Some(face) = arimo() else { return };
    pdfcraft_fonts::faces::override_on_this_thread(Some(face));
    let words = [Word { text: "Hello", px: [40.0, 10.0, 140.0, 52.0] }, Word { text: "world", px: [160.0, 10.0, 260.0, 52.0] }];
    let px = draw(600, 100, &words, 0);
    let mut layer = String::from("/OCR BMC\nBT\n3 Tr\n/PCHelv 1 Tf\n");
    for w in &words {
        let [l, t, r, b] = w.px;
        let (across, up) = ((r - l) * 0.5, b - t);
        let em = up / 0.93;
        let width = pdfcraft_fonts::helvetica_width(w.text, 1.0);
        layer.push_str(&format!("{} 0 0 {} {} {} Tm ({}) Tj\n", num(across / width), num(em), num(l * 0.5), num(100.0 - b + em * 0.21), w.text));
    }
    layer.push_str("ET\nEMC\n");
    let mut doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 100 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &pdfcraft_filters::encode_flate(&px),
        "300 0 0 100 0 0 cm",
        &layer,
        &[],
    );
    crate::replace_word(&mut doc, 0, 0, 0, "Helloooo").unwrap();
    let lines = crate::text_lines(&reopen(&doc), 0).unwrap();
    assert!(lines.iter().any(|l| l.text == "Helloooo world"), "{:?}", lines.iter().map(|l| &l.text).collect::<Vec<_>>());
}

/// One line of six words on an 800 × 100 scan (400 × 50 pt, 144 dpi), its recognised text
/// `texts` (what the recognition read, misreads included).
fn six_word_scan(texts: [&'static str; 6]) -> (Document, Vec<u8>) {
    let words: Vec<Word> =
        texts.iter().enumerate().map(|(i, t)| Word { text: t, px: [20.0 + 125.0 * i as f64, 30.0, 125.0 + 125.0 * i as f64, 72.0] }).collect();
    let px = draw(800, 100, &words, 0);
    let doc = scan_pdf(
        (400.0, 50.0),
        "/Type /XObject /Subtype /Image /Width 800 /Height 100 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &pdfcraft_filters::encode_flate(&px),
        "400 0 0 50 0 0 cm",
        &ocr_layer(&words, 0.5, 50.0),
        &[],
    );
    (doc, px)
}

#[test]
fn a_line_retyped_with_one_word_changed_keeps_every_other_word_and_its_misreads() {
    // "θ̂ₙ" recognised as "ên": retyping the line with only "study" changed repaints "study"
    // alone; "ên" keeps its pixels (what the scan shows) and is never redrawn as "ên".
    let texts = ["We", "study", "the", "estimator", "ên", "obtained"];
    pdfcraft_fonts::faces::override_on_this_thread(None);
    let study = [140, 20, 255, 80];
    for retype in [
        |d: &mut Document| crate::replace_line(d, 0, 0, "We Yduts the estimator ên obtained").map(|_| ()),
        |d: &mut Document| crate::replace_block(d, 0, 0, "We Yduts the estimator ên obtained").map(|_| ()),
    ] {
        let (mut doc, before) = six_word_scan(texts);
        retype(&mut doc).unwrap();
        let (after, _) = image_pixels(&doc);
        let (inside, outside) = diff(&before, &after.data, 800, study);
        assert!(inside > 100, "\"study\" is erased");
        assert_eq!(outside, 0, "every other word keeps its pixels");
        let lines = crate::text_lines(&doc, 0).unwrap();
        let texts: Vec<(&str, bool)> = lines.iter().map(|l| (l.text.as_str(), l.scanned)).collect();
        assert!(texts.contains(&("Yduts", false)), "{texts:?}");
        // The untouched words, the misread included, are still the recognised text over the scan.
        let kept: Vec<&str> = lines.iter().filter(|l| l.scanned).flat_map(|l| l.text.split_whitespace()).collect();
        assert_eq!(kept, ["We", "the", "estimator", "ên", "obtained"], "{texts:?}");
    }
    // A word inserted: only the word it joins is redrawn (with it), the rest keep their pixels.
    let (mut doc, before) = six_word_scan(texts);
    crate::replace_line(&mut doc, 0, 0, "We study the estimator ên newly obtained").unwrap();
    let (after, _) = image_pixels(&doc);
    let (_, outside) = diff(&before, &after.data, 800, [510, 20, 630, 80]);
    let lines = crate::text_lines(&doc, 0).unwrap();
    let got: Vec<(&str, bool)> = lines.iter().map(|l| (l.text.as_str(), l.scanned)).collect();
    assert!(got.contains(&("ên newly", false)), "{got:?}");
    // "obtained" moved along (its own pixels) or stayed; nothing else changed.
    let moved = moved_right(&before, &after.data, 800, [636, 20, 760, 80], 150);
    assert!(outside == 0 || moved.is_some(), "{got:?}");
    assert!(has_ink(&after.data, 800, [20, 30, 120, 72]) && !lines.iter().any(|l| l.text.contains("study") && !l.scanned));
    // Words deleted: the rest of the line closes up, in its own pixels.
    let (mut doc, before) = six_word_scan(texts);
    crate::replace_line(&mut doc, 0, 0, "We the estimator ên obtained").unwrap();
    let (after, _) = image_pixels(&doc);
    let lines = crate::text_lines(&doc, 0).unwrap();
    let kept: Vec<&str> = lines.iter().filter(|l| l.scanned).flat_map(|l| l.text.split_whitespace()).collect();
    assert_eq!(kept, ["We", "the", "estimator", "ên", "obtained"]);
    // "the" (ink from x 274) now starts where "study" did (x 149).
    let shifted = (30..=72).all(|y| (270..=780).all(|x| before.get(y * 800 + x) == after.data.get(y * 800 + x - 125)));
    assert!(shifted, "the words after the deleted one moved back 125 px, pixel for pixel");
}

#[test]
fn a_word_whose_recognised_box_stops_short_is_erased_whole_on_oblong_pixels() {
    // "Courtrt": on a 200 × 100 dpi fax, the recognised box of "Court" ends three letters short
    // of its ink. Read along the line, the letters' spacing is twice what the x-height in pixels
    // across says; the word's ink is followed to its end and erased whole, its neighbour kept.
    let words = [Word { text: "Mill", px: [40.0, 10.0, 140.0, 52.0] }, Word { text: "Court", px: [160.0, 10.0, 268.0, 52.0] }];
    let px = draw(600, 100, &words, 0);
    let mut layer = String::from("/OCR BMC\nBT\n3 Tr\n/PCHelv 1 Tf\n");
    for w in &words {
        let [l, t, mut r, b] = w.px;
        if w.text == "Court" {
            r -= 44.0;
        }
        let (across, up) = ((r - l) * 0.5, b - t);
        let em = up / 0.93;
        let width = pdfcraft_fonts::helvetica_width(w.text, 1.0);
        layer.push_str(&format!("{} 0 0 {} {} {} Tm ({}) Tj\n", num(across / width), num(em), num(l * 0.5), num(100.0 - b + em * 0.21), w.text));
    }
    layer.push_str("ET\nEMC\n");
    let mut doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 100 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &pdfcraft_filters::encode_flate(&px),
        "300 0 0 100 0 0 cm",
        &layer,
        &[],
    );
    pdfcraft_fonts::faces::override_on_this_thread(None);
    crate::replace_word(&mut doc, 0, 0, 1, "Hall").unwrap();
    let (after, _) = image_pixels(&doc);
    assert!(!has_ink(&after.data, 600, [150, 10, 290, 52]), "no letter of \"Court\" is left behind");
    let (_, outside) = diff(&px, &after.data, 600, [148, 0, 299, 99]);
    assert_eq!(outside, 0, "\"Mill\" keeps its pixels");
}

#[test]
fn the_recognised_layer_draws_in_a_font_inside_the_file() {
    // Scan & OCR's layer names standard Helvetica (`/PCHelv`) for words WinAnsiEncoding can
    // encode; stamped, it draws them in an invisible Type 3 stand-in with Helvetica's widths, so
    // no font of the page is left unembedded (PDF/A), and the words read and stand as before.
    let (doc, _) = flate_scan(0);
    let doc = reopen(&doc);
    let p = crate::text::page_dict(&doc, 0).unwrap();
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap();
    let fonts = res.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).unwrap();
    let ocr = fonts.get(layer::OCR_WIN_ANSI.as_bytes()).map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()).expect("the layer's font");
    assert_eq!(ocr.name(b"Subtype"), Some(&b"Type3"[..]));
    let content = page_content(&doc);
    assert!(content.contains("/PCOcrHelv 1 Tf") && !content.contains("/PCHelv"), "{content}");
    let lines = crate::text_lines(&doc, 0).unwrap();
    let hello = lines.iter().find(|l| l.text == "Hello world").expect("the words read back");
    assert!(hello.scanned && hello.invisible);
    // Placed as Scan & OCR fitted them: "Hello world" spans its boxes (20–130 pt).
    assert!((hello.rect[0] - 20.0).abs() < 0.5 && (hello.rect[2] - 130.0).abs() < 0.5, "{:?}", hello.rect);
    // Only names are renamed, never strings or comments.
    let renamed = layer::rename_font(b"/PCHelv 1 Tf (/PCHelv) Tj % /PCHelv\n/PCHelvX 2 Tf [/PCHelv]", "PCHelv", "PCOcrHelv");
    assert_eq!(renamed, b"/PCOcrHelv 1 Tf (/PCHelv) Tj % /PCHelv\n/PCHelvX 2 Tf [/PCOcrHelv]".to_vec());
}

#[test]
fn a_piece_of_the_last_letter_past_the_word_s_ink_is_erased_too() {
    // A noisy scan breaks a letter: a piece of it stands apart, past the ink found for the word
    // (its recognised box ends before it). It is erased with the word; nothing is left beside
    // the new letters.
    let words = two_lines();
    let mut px = draw(600, 200, &words, 0);
    for y in 52..70 {
        for x in 266..270 {
            px[y * 600 + x] = INK;
        }
    }
    let mut doc = scan_pdf(
        (300.0, 100.0),
        "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
        &pdfcraft_filters::encode_flate(&px),
        "300 0 0 100 0 0 cm",
        &ocr_layer(&words, 0.5, 100.0),
        &[],
    );
    pdfcraft_fonts::faces::override_on_this_thread(None);
    crate::replace_word(&mut doc, 0, 0, 1, "earth").unwrap();
    let (after, _) = image_pixels(&doc);
    assert!(!has_ink(&after.data, 600, [150, 30, 290, 76]), "the broken-off piece goes with the word");
    let (_, outside) = diff(&px, &after.data, 600, [148, 20, 299, 82]);
    assert_eq!(outside, 0, "\"Hello\" and the second line keep their pixels");
}

/// How a synthetic one-line scan is drawn ([`synth_scan`]).
struct Synth<'a> {
    face: &'a Face,
    text: &'a str,
    /// Pixels to the em across the line, and pixels along it per pixel across (2 on a
    /// 200 × 100 dpi fax).
    em: f64,
    aspect: f64,
    /// The edge softness (Gaussian σ, pixels).
    blur: f64,
    /// Marks drawn over letters but not recognised: (index of the letter in `text`, the mark,
    /// how far it is raised, em).
    marks: &'a [(usize, char, f64)],
    /// The paper and the ink, and a band of another colour behind the text (white-on-black
    /// headings): its colour.
    paper: u8,
    ink: u8,
    band: Option<u8>,
}

impl Synth<'_> {
    fn new<'a>(face: &'a Face, text: &'a str, em: f64) -> Synth<'a> {
        Synth { face, text, em, aspect: 1.0, blur: 0.4, marks: &[], paper: PAPER, ink: INK, band: None }
    }
}

/// Points per pixel across the line of [`synth_scan`]'s pictures: 50 pixels to the em is 12 pt.
const SYNTH_PT: f64 = 0.24;

/// A one-line scan drawn as `s` says, with its recognised words over it (their boxes from the
/// face's advances, as an OCR engine would find them).
fn synth_scan(s: &Synth) -> Document {
    let (em, k) = (s.em, s.aspect);
    let base = 2.0 * em;
    let x0 = 0.4 * em * k;
    let mut glyphs = Vec::new();
    let mut words: Vec<(String, f64, f64)> = Vec::new();
    let mut pen = x0;
    for (i, c) in s.text.chars().enumerate() {
        let g = s.face.glyph(c).unwrap_or(GlyphPath { ops: Vec::new(), advance: 0.25, bbox: [0.0; 4] });
        let adv = g.advance * em * k;
        if c.is_whitespace() {
            words.push((String::new(), pen + adv, pen + adv));
        } else {
            match words.last_mut() {
                Some(wd) if !wd.0.is_empty() || wd.1 == wd.2 => {
                    wd.0.push(c);
                    wd.2 = pen + adv;
                }
                _ => words.push((c.to_string(), pen, pen + adv)),
            }
        }
        for (_, mark, raise) in s.marks.iter().filter(|m| m.0 == i) {
            if let Some(mg) = s.face.glyph(*mark) {
                // Centred over the letter.
                let dx = (adv - mg.advance * em * k) / 2.0;
                glyphs.push((mg, Matrix([em * k / 1000.0, 0.0, 0.0, -em / 1000.0, pen + dx, base - raise * em])));
            }
        }
        glyphs.push((g, Matrix([em * k / 1000.0, 0.0, 0.0, -em / 1000.0, pen, base])));
        pen += adv;
    }
    let (w, h) = ((pen + x0).ceil() as usize, (3.0 * em).ceil() as usize);
    let placed: Vec<ink::Placed> = glyphs.iter().map(|(g, m)| ink::Placed { glyph: g, to_px: *m }).collect();
    let look = ink::InkLook { blur: s.blur, stroke: None, own: None, origin: [0.0, base], up: [0.0, -1.0], band: (0.0, 0.0) };
    let grid = ink::coverage(&placed, &look, w, h).unwrap();
    let mut px = vec![s.paper; w * h];
    let (band_top, band_bottom) = ((base - 1.15 * em).max(0.0) as usize, ((base + 0.45 * em) as usize).min(h));
    if let Some(b) = s.band {
        for y in band_top..band_bottom {
            px[y * w..(y + 1) * w].fill(b);
        }
    }
    for gy in 0..grid.h {
        for gx in 0..grid.w {
            let (x, y) = (grid.x0 as usize + gx, grid.y0 as usize + gy);
            let c = grid.v[gy * grid.w + gx];
            let under = f32::from(px[y * w + x]);
            px[y * w + x] = (under * (1.0 - c) + f32::from(s.ink) * c).round() as u8;
        }
    }
    let (sx, sy) = (SYNTH_PT / k, SYNTH_PT);
    let page_h = h as f64 * sy;
    let mut layer = String::from("/OCR BMC\nBT\n3 Tr\n/PCHelv 1 Tf\n");
    for (text, a, b) in words.iter().filter(|wd| !wd.0.is_empty()) {
        let (top, bottom) = (base - 0.75 * em, base + 0.21 * em);
        let (ox, oy) = (a * sx, page_h - bottom * sy);
        let (across, up) = ((b - a) * sx, (bottom - top) * sy);
        let em_pt = up / 0.93;
        let width = pdfcraft_fonts::helvetica_width(text, 1.0);
        layer.push_str(&format!(
            "{} 0 0 {} {} {} Tm ({}) Tj\n",
            num(across / width),
            num(em_pt),
            num(ox),
            num(oy + em_pt * 0.21),
            win_ansi_literal(text)
        ));
    }
    layer.push_str("ET\nEMC\n");
    let (pw, ph) = (w as f64 * sx, page_h);
    scan_pdf(
        (pw, ph),
        &format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode"),
        &pdfcraft_filters::encode_flate(&px),
        &format!("{pw} 0 0 {ph} 0 0 cm"),
        &layer,
        &[],
    )
}

#[test]
fn marks_over_letters_and_coarse_pixels_leave_the_size_true() {
    // A hat over θ (raised well above the letters, as in θ̂), on a fine scan and on a coarse one
    // (25 pixels to the em, 12 pt at 150 dpi): the size is read from the letters themselves,
    // within 5% of the size drawn, where the top of the ink read it 20% large.
    let Some(face) = model_face("lookalike-tinos-regular.ttf", "Tinos") else {
        eprintln!("skipped: no Tinos in PDFCRAFT_MODELS");
        return;
    };
    let text = "We study the distribution of the estimator θn obtained by minimising risk";
    let hat = text.chars().position(|c| c == 'θ').unwrap();
    for (em, marks) in [(50.0, &[(hat, '^', 0.45)][..]), (25.0, &[(hat, '^', 0.45)][..]), (25.0, &[][..])] {
        let doc = synth_scan(&Synth { marks, ..Synth::new(&face, text, em) });
        let look = scan_look(&doc, 0, 0).unwrap();
        let want = em * SYNTH_PT;
        assert!((look.size / want - 1.0).abs() < 0.05, "{em} px/em, marks {marks:?}: {} vs {want} ({:?})", look.size, look.size_from);
    }
}

#[test]
fn a_line_of_capitals_and_digits_is_sized_by_their_height() {
    // Digits with feet and capitals with bars: their bars are the densest rows, never their
    // height; nor is a line of mostly capitals read as small letters.
    let Some(face) = model_face("lookalike-carlito-regular.ttf", "Carlito") else {
        eprintln!("skipped: no Carlito in PDFCRAFT_MODELS");
        return;
    };
    for text in ["12 2021 114", "Cambridge CB2 1TN", "INVOICE TOTAL"] {
        let look = scan_look(&synth_scan(&Synth::new(&face, text, 50.0)), 0, 0).unwrap();
        assert!((look.size / 12.0 - 1.0).abs() < 0.08, "{text}: {} ({:?})", look.size, look.size_from);
    }
}

/// The ink (paper 0, ink 1, summed) of grey pixels `px` (`w` wide) in columns `x0..x1`.
fn ink_in(px: &[u8], w: usize, (x0, x1): (usize, usize)) -> f64 {
    px.chunks(w)
        .flat_map(|row| row.get(x0..x1.min(w)).unwrap_or_default())
        .map(|v| f64::from(PAPER.saturating_sub(*v)) / f64::from(PAPER - INK))
        .sum()
}

#[test]
fn thin_strokes_of_a_coarse_scan_read_regular_and_new_letters_are_as_thin() {
    // Carlito at 14 pixels to the em (10 pt at 100 dpi), slightly soft: stems of 1.2 pixels,
    // which a count of dark pixels reads as 2 (bold). The line reads regular, and its last word
    // drawn into the scan, reversed, holds as much ink as it did (within 15%), not half as much
    // again.
    let Some(face) = model_face("lookalike-carlito-regular.ttf", "Carlito") else {
        eprintln!("skipped: no Carlito in PDFCRAFT_MODELS");
        return;
    };
    let text = "Meridian Documents";
    let em = 14.0;
    let mut doc = synth_scan(&Synth { blur: 0.3, ..Synth::new(&face, text, em) });
    let look = scan_look(&doc, 0, 0).unwrap();
    assert_ne!(look.weight, Weight::Bold, "stroke {} vs {:?}", look.stroke_xh, look.face_stroke);
    let (before, _) = image_pixels(&doc);
    let split = (0.4 * em + text.split(' ').next().unwrap().chars().map(|c| face.advance(c).unwrap_or(0.5)).sum::<f64>() * em) as usize;
    pdfcraft_fonts::faces::override_on_this_thread(Some(face.clone()));
    edit_scanned(&mut doc, 0, 0, Some(1), "Stnemucod", &BlockStyle { scan_ink: Some(ScanInk::Raster), ..Default::default() }).unwrap();
    let (after, _) = image_pixels(&doc);
    let (a, b) = (ink_in(&before.data, before.w, (split, before.w)), ink_in(&after.data, after.w, (split, after.w)));
    assert!((b / a - 1.0).abs() < 0.15, "ink {a:.1} before, {b:.1} after");
}

#[test]
fn strokes_on_oblong_pixels_are_weighed_across_the_line() {
    // A 200 × 100 dpi fax: a stroke is twice as many pixels along the line as across it. Regular
    // reads regular, bold bold.
    for (file, bold) in [("lookalike-carlito-regular.ttf", false), ("lookalike-carlito-bold.ttf", true)] {
        let Some(face) = model_face(file, file) else {
            eprintln!("skipped: no {file} in PDFCRAFT_MODELS");
            return;
        };
        let text = "The committee reviewed the quarterly figures and found them sound";
        let look = scan_look(&synth_scan(&Synth { aspect: 2.0, ..Synth::new(&face, text, 20.0) }), 0, 0).unwrap();
        assert_eq!(look.weight == Weight::Bold, bold, "{file}: stroke {} vs {:?}", look.stroke_xh, look.face_stroke);
    }
}

#[test]
fn white_letters_on_a_dark_band_are_erased_to_the_band_and_drawn_light() {
    // A heading printed white on a black band (the band runs past the line's ends, the page is
    // white above and below it): the band is the paper, the letters' light colour the ink. A word
    // erased leaves the band, never a white hole, and the new letters are light, drawn into the
    // band or as outlines over it.
    let Some(face) = arimo() else { return };
    let text = "How did you hear about us";
    for ink in [ScanInk::Raster, ScanInk::Vector] {
        let mut doc = synth_scan(&Synth { band: Some(30), ink: 240, ..Synth::new(&face, text, 40.0) });
        let look = scan_look(&doc, 0, 0).unwrap();
        assert!(look.background[0] < 0.25 && look.ink[0] > 0.75, "{look:?}");
        let (before, _) = image_pixels(&doc);
        pdfcraft_fonts::faces::override_on_this_thread(Some(face.clone()));
        edit_scanned(&mut doc, 0, 0, Some(3), "Raeh", &BlockStyle { scan_ink: Some(ink), ..Default::default() }).unwrap();
        let (after, _) = image_pixels(&doc);
        let w = before.w;
        // The band is rows 34..98 (baseline 80, 40 pixels to the em); the white page around it
        // keeps every pixel.
        for (i, (a, b)) in before.data.iter().zip(&after.data).enumerate() {
            let y = i / w;
            if !(30..102).contains(&y) {
                assert_eq!(a, b, "{ink:?}: the page outside the band changed at row {y}");
            }
        }
        let light = |px: &[u8]| px.iter().enumerate().filter(|(i, v)| (36..96).contains(&(i / w)) && **v > 128).count();
        let (l0, l1) = (light(&before.data), light(&after.data));
        match ink {
            // A word of light letters for one: about as much light as before.
            ScanInk::Raster => assert!((l1 as f64 / l0 as f64 - 1.0).abs() < 0.2, "{ink:?}: {l0} light pixels before, {l1} after"),
            // The word erased to the band, the new letters drawn over it in the light ink.
            _ => {
                assert!(l1 < l0, "{ink:?}: {l0} light pixels before, {l1} after");
                assert!(page_content(&doc).contains(&format!("{} g", fmt(look.ink[0]))), "{}", page_content(&doc));
            }
        }
    }
}

/// A one-page PDF of `content`, with the grey image `image` (`w × h`, Flate) as `/Im0`, `/GS0`
/// at half opacity and Courier as `/F1`.
fn page_with_image(page: (f64, f64), content: &str, (w, h): (usize, usize), image: &[u8], image_extra: &str) -> Document {
    let data = pdfcraft_filters::encode_flate(image);
    let objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /XObject << /Im0 5 0 R >> /Font << /F1 6 0 R >> /ExtGState << /GS0 << /ca 0.5 >> >> >> /Contents 4 0 R >>",
            page.0, page.1
        )
        .into_bytes(),
        [format!("<< /Length {} >>\nstream\n", content.len()).into_bytes(), content.as_bytes().to_vec(), b"\nendstream".to_vec()].concat(),
        [
            format!(
                "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode {image_extra} /Length {} >>\nstream\n",
                data.len()
            )
            .into_bytes(),
            data,
            b"\nendstream".to_vec(),
        ]
        .concat(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>".to_vec(),
    ];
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
    Document::open(Arc::new(out)).unwrap()
}

/// The recognised words as Microsoft Lens writes them: ordinary (visible) Courier text, one text
/// object per word placed with `Tm` at the word's baseline, each its own size (Courier's width
/// fitted to the word's), for an image drawn at `scale` points per pixel with its top-left at
/// (0, `page_h`).
fn lens_layer(words: &[Word], scale: f64, page_h: f64, render_mode: Option<u8>) -> String {
    let mut out = String::new();
    for w in words {
        let [l, _, r, b] = w.px;
        let size = (r - l) * scale / (0.6 * w.text.chars().count() as f64);
        let mode = render_mode.map(|m| format!("{m} Tr ")).unwrap_or_default();
        out.push_str(&format!(
            "BT {mode}1 0 0 1 {} {} Tm /F1 {} Tf ({}) Tj ET\n",
            num(l * scale),
            num(page_h - (b - 6.0) * scale),
            num(size),
            w.text
        ));
    }
    out
}

/// The words of a Lens page: the sizes Courier fits them to are within a few percent.
fn lens_words() -> Vec<Word> {
    let mut words = two_lines();
    if let Some(w) = words.last_mut() {
        w.px = [170.0, 104.0, 247.0, 146.0];
    }
    words
}

/// A Microsoft Lens page: the words first, then the photo over the whole page (`photo_extra`
/// goes in its image dictionary, `before_photo` before it is drawn).
fn lens_scan(photo_extra: &str, before_photo: &str) -> (Document, Vec<u8>) {
    let words = lens_words();
    let px = draw(600, 200, &words, 0);
    let content = format!("{}{before_photo}q 300 0 0 100 0 0 cm /Im0 Do Q\n", lens_layer(&words, 0.5, 100.0, None));
    (page_with_image((300.0, 100.0), &content, (600, 200), &px, photo_extra), px)
}

/// The page's content after the photo is drawn.
fn after_photo(doc: &Document) -> String {
    let c = page_content(doc);
    c.split_once("/Im0 Do").map(|(_, after)| after.to_string()).unwrap_or_default()
}

#[test]
fn visible_words_a_later_photo_covers_are_the_scan_s_recognised_text() {
    let (doc, _) = lens_scan("", "");
    let lines = crate::text_lines(&doc, 0).unwrap();
    let texts: Vec<(&str, bool, bool)> = lines.iter().map(|l| (l.text.as_str(), l.scanned, l.hidden())).collect();
    assert_eq!(texts, [("Hello world", true, true), ("Second line", true, true)]);
    assert_eq!(painted_over(&doc, 0).unwrap(), [Some(Cover::Image), Some(Cover::Image)]);
    assert!(crate::text_blocks(&doc, 0).unwrap().iter().all(|b| b.scanned));
    // A photo that is half transparent, or has a soft mask, shows the words: ordinary text.
    for (extra, before) in [("", "/GS0 gs "), ("/SMask 5 0 R", "")] {
        let (doc, _) = lens_scan(extra, before);
        let lines = crate::text_lines(&doc, 0).unwrap();
        assert!(lines.iter().all(|l| !l.scanned && !l.hidden()), "{extra} {before}: {lines:?}");
    }
    // The same words drawn after the photo are visible text over it.
    let words = lens_words();
    let px = draw(600, 200, &words, 0);
    let content = format!("q 300 0 0 100 0 0 cm /Im0 Do Q\n{}", lens_layer(&words, 0.5, 100.0, None));
    let doc = page_with_image((300.0, 100.0), &content, (600, 200), &px, "");
    assert!(crate::text_lines(&doc, 0).unwrap().iter().all(|l| !l.scanned && !l.hidden()));
    // Adobe Scan and iOS write the words invisibly (rendering mode 3, or 7) over the photo.
    for mode in [3, 7] {
        let content = format!("q 300 0 0 100 0 0 cm /Im0 Do Q\n{}", lens_layer(&words, 0.5, 100.0, Some(mode)));
        let doc = page_with_image((300.0, 100.0), &content, (600, 200), &px, "");
        let lines = crate::text_lines(&doc, 0).unwrap();
        assert!(lines.len() == 2 && lines.iter().all(|l| l.scanned && l.hidden()), "mode {mode}: {lines:?}");
    }
}

#[test]
fn editing_a_word_under_a_lens_photo_repaints_the_photo() {
    for face in [None, arimo()] {
        let with_face = face.is_some();
        pdfcraft_fonts::faces::override_on_this_thread(face);
        let (mut doc, before) = lens_scan("", "");
        crate::replace_word(&mut doc, 0, 0, 1, "earth").unwrap();
        let doc = reopen(&doc);
        // "world" (pixels 160–260 of the first line) is erased from the photo; nothing else moved.
        let (after, _) = image_pixels(&doc);
        let (inside, outside) = diff(&before, &after.data, 600, [148, 20, 275, 82]);
        assert!(inside > 100, "the photo changed at the word ({with_face})");
        assert_eq!(outside, 0, "the photo changed elsewhere ({with_face})");
        let lines = crate::text_lines(&doc, 0).unwrap();
        let all: String = lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join(" / ");
        assert!(all.contains("earth") && !all.contains("world"), "{all}");
        // No Courier is drawn over the photo: the recognised words stay under it, in a font
        // that draws nothing.
        let over = after_photo(&doc);
        assert!(!over.contains("/F1 "), "{over}");
        if with_face {
            // Drawn into the photo (144 dpi): nothing at all is drawn over it, and the line is
            // still the scan's recognised text.
            assert!(!over.contains("Tj") && !over.contains(" f\n"), "{over}");
            let first = lines.iter().find(|l| l.text.contains("earth")).unwrap();
            assert!(first.scanned && first.hidden(), "{first:?}");
            assert_eq!(first.text, "Hello earth");
        }
    }
}

#[test]
fn text_a_filled_shape_covers_is_hidden_and_isn_t_edited_as_visible_text() {
    let page = |content: &str| page_with_image((300.0, 100.0), content, (1, 1), &[255], "");
    let text = "BT /F1 12 Tf 20 40 Td (Secret) Tj ET\n";
    for (cover, hidden) in [
        // White-out over the word: hidden.
        ("1 g 15 30 70 25 re f\n", true),
        ("1 g 15 30 m 85 30 l 85 55 l 15 55 l h f\n", true),
        ("q 2 0 0 2 0 0 cm 1 g 7 15 35 13 re f Q\n", true),
        // Covering half the word, half transparent, a pattern, only stroked or clipped away: shown.
        ("1 g 15 30 30 25 re f\n", false),
        ("/GS0 gs 1 g 15 30 70 25 re f\n", false),
        ("/Pattern cs /P0 scn 15 30 70 25 re f\n", false),
        ("1 G 15 30 70 25 re S\n", false),
        ("q 200 0 50 50 re W n 1 g 15 30 70 25 re f Q\n", false),
        // Two pieces turning opposite ways (a frame with a hole) cut a hole; even-odd too.
        ("1 g 0 0 300 100 re 15 55 m 85 55 l 85 30 l 15 30 l h f\n", false),
        ("1 g 0 0 300 100 re 15 30 70 25 re f*\n", false),
    ] {
        let doc = page(&format!("{text}{cover}"));
        let lines = crate::text_lines(&doc, 0).unwrap();
        assert_eq!(lines.len(), 1, "{cover}");
        assert_eq!((lines[0].hidden(), lines[0].scanned), (hidden, false), "{cover}");
        assert_eq!(painted_over(&doc, 0).unwrap()[0], hidden.then_some(Cover::Shape), "{cover}");
    }
    // The shape drawn first is a background.
    let doc = page(&format!("1 g 15 30 70 25 re f\n{text}"));
    assert!(!crate::text_lines(&doc, 0).unwrap()[0].hidden());
    // Editing the hidden word would show nowhere: refused, whatever way it is asked.
    let mut doc = page(&format!("{text}1 g 15 30 70 25 re f\n"));
    for e in [
        crate::replace_line(&mut doc, 0, 0, "Public").map(|_| ()),
        crate::replace_word(&mut doc, 0, 0, 0, "Public").map(|_| ()),
        crate::replace_block(&mut doc, 0, 0, "Public").map(|_| ()),
    ] {
        let Err(EditError::Invalid(m)) = e else { panic!("refused: {e:?}") };
        assert!(m.contains("hidden by a filled shape"), "{m}");
    }
    // A one-pixel image stretched over it, and an inline image, are white-out too.
    let doc = page(&format!("{text}q 70 0 0 25 15 30 cm /Im0 Do Q\n"));
    assert_eq!(painted_over(&doc, 0).unwrap()[0], Some(Cover::Shape));
    let doc = page(&format!("{text}q 70 0 0 25 15 30 cm BI /W 1 /H 1 /CS /G /BPC 8 ID x EI Q\n"));
    assert_eq!(painted_over(&doc, 0).unwrap()[0], Some(Cover::Shape));
    // A white-out over a Lens photo hides the line under it: it isn't the scan's text to repaint.
    let (lens, _) = lens_scan("", "");
    let c = format!("{}1 g 15 55 120 30 re f\n", page_content(&lens));
    let px = draw(600, 200, &lens_words(), 0);
    let mut doc = page_with_image((300.0, 100.0), &c, (600, 200), &px, "");
    let lines = crate::text_lines(&doc, 0).unwrap();
    assert_eq!(lines.iter().map(|l| (l.scanned, l.hidden())).collect::<Vec<_>>(), [(false, true), (true, true)]);
    assert!(crate::replace_word(&mut doc, 0, 0, 0, "Howdy").is_err());
}

#[test]
fn hostile_cover_content_never_panics() {
    for content in [
        "BT /F1 12 Tf 20 40 Td (A) Tj ET re f W n Q Q Q cm 1 0 0 cm",
        "BT /F1 12 Tf 20 40 Td (A) Tj ET 1e308 1e308 1e308 1e308 re f 0 0 0 0 0 0 cm /Im0 Do",
        "BT /F1 12 Tf 20 40 Td (A) Tj ET l l c h m 0 0 l 1 1 l 2 2 l 3 3 l 4 4 l 5 5 l 6 6 l 7 7 l 8 8 l 9 9 l f",
        "BT /F1 12 Tf 20 40 Td (A) Tj ET /OC /x BDC 0 0 300 100 re f EMC EMC EMC BI ID EI",
        "BT /F1 12 Tf 20 40 Td (A) Tj ET 0 0 300 100 re W n BT 7 Tr /F1 12 Tf (B) Tj ET 0 0 300 100 re f",
    ] {
        let doc = page_with_image((300.0, 100.0), content, (2, 2), &[0; 4], "");
        crate::text_lines(&doc, 0).unwrap();
        let covers = painted_over(&doc, 0).unwrap();
        // Optional content and text clipping never cover.
        if content.contains("/OC") || content.contains("7 Tr") {
            assert!(covers.iter().all(Option::is_none), "{content}: {covers:?}");
        }
    }
}

/// A one-page PDF of `content` (`page_w × page_h`) with the given resources dictionary body and
/// page-dictionary entries; `objects` are numbered from 5 (object 4 is the content stream). Each
/// object is given whole (`<< … >>`, or a stream as `(dictionary body, data)` via [`stream_obj`]).
fn page_pdf(page: (f64, f64), resources: &str, page_extra: &str, content: &str, objects: &[Vec<u8>]) -> Document {
    let mut objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << {resources} >> {page_extra} /Contents 4 0 R >>", page.0, page.1)
            .into_bytes(),
        stream_obj("", content.as_bytes()),
    ];
    objs.extend(objects.iter().cloned());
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
    Document::open(Arc::new(out)).unwrap()
}

fn stream_obj(dict: &str, data: &[u8]) -> Vec<u8> {
    [format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes(), data.to_vec(), b"\nendstream".to_vec()].concat()
}

const HELVETICA: &[u8] = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";

/// Every line of page 0: its text, whether it is hidden and whether it is scanned.
fn line_flags(doc: &Document) -> Vec<(String, bool, bool)> {
    crate::text_lines(doc, 0).unwrap().iter().map(|l| (l.text.trim().to_string(), l.hidden(), l.scanned)).collect()
}

/// The message of an edit refused as text nothing would show.
fn refusal(e: Result<crate::LineEdit, EditError>) -> String {
    match e {
        Err(EditError::Invalid(m)) => m,
        other => panic!("refused: {other:?}"),
    }
}

/// PDFium / Foxit OCR (pdf.js corpus issue12963.pdf, page 1): every recognised word visible, in
/// its own marked `/Suspect` sequence and text object, scaled by its own text matrix (at font
/// size one) and ending in a space, its box a little off the letters; then the page photo over
/// them all. `raise` lifts every box off its letters' baseline (points); `widen` stretches the
/// first box right and moves the second right as far, so they meet past the first word's letters.
fn pdfium_ocr_page(raise: f64, widen: f64) -> Document {
    let words = lens_words();
    let px = draw(600, 200, &words, 0);
    let mut content = String::new();
    for (i, w) in words.iter().enumerate() {
        let [l, _, r, b] = w.px;
        let size = 16.0;
        let (left, width) = match i {
            0 => (l * 0.5, (r - l) * 0.5 + widen),
            1 => (l * 0.5 + widen, (r - l) * 0.5),
            _ => (l * 0.5, (r - l) * 0.5),
        };
        // Helvetica's width fitted to the box's: a text matrix of its own for each word.
        let fit = width / pdfcraft_fonts::helvetica_width(w.text, 1.0) * (1.0 + i as f64 * 0.01);
        content.push_str(&format!(
            "/Suspect << /Conf 0 >> BDC q 0 0 0 rg BT {} 0 0 {size} {} {} Tm /F1 1 Tf ({} ) Tj ET Q EMC\n",
            num(fit),
            num(left),
            num(100.0 - (b - 6.0) * 0.5 + raise),
            w.text
        ));
    }
    content.push_str("q 300 0 0 100 0 0 cm /Im0 Do Q\n");
    let data = pdfcraft_filters::encode_flate(&px);
    page_pdf(
        (300.0, 100.0),
        "/XObject << /Im0 5 0 R >> /Font << /F1 6 0 R >>",
        "",
        &content,
        &[
            stream_obj(
                "/Type /XObject /Subtype /Image /Width 600 /Height 200 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode",
                &data,
            ),
            HELVETICA.to_vec(),
        ],
    )
}

#[test]
fn visible_words_a_pdfium_ocr_photo_covers_are_scanned_and_stay_one_row_when_retyped() {
    // Each word is a line of its own (its own text matrix); the words of a row are one paragraph.
    let doc = pdfium_ocr_page(4.8, 0.0);
    let lines = line_flags(&doc);
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert!(lines.iter().all(|(_, hidden, scanned)| *hidden && *scanned), "{lines:?}");
    assert!(painted_over(&doc, 0).unwrap().iter().all(|c| *c == Some(Cover::Image)));
    let blocks = crate::text_blocks(&doc, 0).unwrap();
    assert_eq!(
        blocks.iter().map(|b| (b.text.as_str(), b.rows.clone())).collect::<Vec<_>>(),
        [("Hello world Second line", vec![vec![0, 1], vec![2, 3]])]
    );
    // Retyping the paragraph's first word writes that word's recognised text again on its letters'
    // baseline (0.3 em under where the engine put it): it stays on its row, beside "world".
    let Some(face) = arimo() else { return };
    pdfcraft_fonts::faces::override_on_this_thread(Some(face));
    let mut doc = doc;
    crate::replace_block(&mut doc, 0, 0, "Howdy world Second line").unwrap();
    let doc = reopen(&doc);
    let blocks = crate::text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["Howdy world Second line"]);
    // Retyping the second word never backs up over the unedited word to its left.
    let mut doc = pdfium_ocr_page(0.0, 0.0);
    crate::replace_block(&mut doc, 0, 0, "Hello dlrow Second line").unwrap();
    let doc = reopen(&doc);
    let blocks = crate::text_blocks(&doc, 0).unwrap();
    assert_eq!(blocks.iter().map(|b| b.text.as_str()).collect::<Vec<_>>(), ["Hello dlrow Second line"]);
}

#[test]
fn clamp_layer_words_keeps_invisible_text_inside_neighbour_bounds() {
    let run = Run {
        text: "Alpha Beta".into(),
        origin: [100.0, 200.0],
        u: [1.0, 0.0],
        v: [0.0, 1.0],
        scale: 1.0,
        shrink: 1.0,
        em: Some(10.0),
        layer_bounds: Some((5.0, 45.0)),
    };
    let mut words = vec![
        LayerWord { text: "Alpha".into(), origin: [96.0, 200.0], across: [24.0, 0.0], up: [0.0, 10.0] },
        LayerWord { text: "Beta".into(), origin: [124.0, 200.0], across: [32.0, 0.0], up: [0.0, 10.0] },
    ];
    clamp_layer_words(&run, &mut words);
    // Clamped to [origin + 5, origin + 45] = [105, 145] while keeping word order and spacing.
    assert!((words[0].origin[0] - 105.0).abs() < 1e-6, "{words:?}");
    let end1 = words[0].origin[0] + words[0].across[0];
    let start2 = words[1].origin[0];
    let end2 = words[1].origin[0] + words[1].across[0];
    assert!(end1 < start2, "gap between words preserved: {words:?}");
    assert!((end2 - 145.0).abs() < 1e-6, "{words:?}");
}

#[test]
fn a_header_printed_over_scrolled_text_hides_only_the_lines_under_it() {
    // A browser's print (pdf.js corpus bug1868759.pdf): the page is drawn upside down, the text
    // first, then the white header band over the text scrolled under it.
    let content = "1 0 0 -1 0 200 cm\n\
        BT 12 0 0 -12 20 30 Tm /F1 1 Tf (Under the header) Tj ET\n\
        BT 12 0 0 -12 20 120 Tm /F1 1 Tf (Below the header) Tj ET\n\
        1 1 1 rg 0 0 300 50 re f\n";
    let mut doc = page_pdf((300.0, 200.0), "/Font << /F1 5 0 R >>", "", content, &[HELVETICA.to_vec()]);
    assert_eq!(line_flags(&doc), [("Under the header".into(), true, false), ("Below the header".into(), false, false)]);
    assert_eq!(painted_over(&doc, 0).unwrap(), [Some(Cover::Shape), None]);
    assert!(refusal(crate::replace_block(&mut doc, 0, 0, "Changed")).contains("hidden by a filled shape"));
    crate::replace_block(&mut doc, 0, 1, "Below the band").unwrap();
}

#[test]
fn words_a_figure_partly_covers_are_hidden_and_the_rest_of_the_line_is_not() {
    // pdf.js corpus issue19971.pdf: a figure (a form drawing a form, with a white background of
    // its own and its own text on it) placed over the end of a line.
    let content = "BT /F1 12 Tf 20 100 Td (Emphasizing ) Tj (important ) Tj (information) Tj ET\n\
        q 1 0 0 1 140 80 cm /Fx Do Q\n";
    let doc = page_pdf(
        (400.0, 200.0),
        "/Font << /F1 5 0 R >> /XObject << /Fx 6 0 R >>",
        "",
        content,
        &[
            HELVETICA.to_vec(),
            stream_obj("/Type /XObject /Subtype /Form /BBox [0 0 200 60] /Resources << /XObject << /Fy 7 0 R >> >>", b"q 10 0 0 10 0 0 cm /Fy Do Q"),
            stream_obj(
                "/Type /XObject /Subtype /Form /BBox [0 0 20 6] /Resources << /Font << /F1 5 0 R >> >>",
                b"1 g 0 0 20 6 re f 0 g BT /F1 1 Tf 2 2 Td (A3) Tj ET",
            ),
        ],
    );
    let page_lines: Vec<(String, bool, bool)> =
        crate::text::text_lines(&doc, 0).unwrap().iter().map(|l| (l.text.trim().to_string(), l.hidden(), l.scanned)).collect();
    assert_eq!(page_lines, [("Emphasizing important".into(), false, false), ("information".into(), true, false)]);
    assert_eq!(painted_over(&doc, 0).unwrap(), [None, Some(Cover::Shape)]);
    // The figure's own text, drawn over its background, shows.
    assert!(line_flags(&doc).iter().any(|(t, hidden, _)| t == "A3" && !hidden));
}

#[test]
fn a_picture_over_a_few_words_of_a_readable_page_hides_them_and_is_no_scan() {
    let text = "BT /F1 12 Tf 20 150 Td (First line of text) Tj 0 -40 Td (Second line of text) Tj 0 -40 Td (Third line of text) Tj ET\n";
    let page = |cover: &str| {
        page_pdf(
            (300.0, 200.0),
            "/Font << /F1 5 0 R >> /XObject << /Im0 6 0 R >>",
            "",
            &format!("{text}{cover}"),
            &[
                HELVETICA.to_vec(),
                stream_obj("/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8", &[200; 4]),
            ],
        )
    };
    // A logo over the second line: hidden, not a scan to repaint, and not edited.
    let mut doc = page("q 160 0 0 25 15 105 cm /Im0 Do Q\n");
    assert_eq!(
        line_flags(&doc),
        [("First line of text".into(), false, false), ("Second line of text".into(), true, false), ("Third line of text".into(), false, false)]
    );
    assert_eq!(painted_over(&doc, 0).unwrap(), [None, Some(Cover::Picture), None]);
    assert!(refusal(crate::replace_line(&mut doc, 0, 1, "Changed")).contains("hidden by a picture"));
    // A picture over all of the text is the page's photo: its recognised text.
    let doc = page("q 300 0 0 200 0 0 cm /Im0 Do Q\n");
    assert!(line_flags(&doc).iter().all(|(_, hidden, scanned)| *hidden && *scanned));
    assert!(painted_over(&doc, 0).unwrap().iter().all(|c| *c == Some(Cover::Image)));
}

#[test]
fn invisible_text_under_a_later_paint_stays_editable_invisible_text() {
    // Text drawn invisibly shows nothing whatever covers it: it isn't refused as painted over
    // (an OCR layer written before a white-out, or before a scan drawn as an inline image).
    let text = "BT 3 Tr /F1 12 Tf 20 40 Td (Secret) Tj ET\n";
    for cover in ["1 g 15 30 70 25 re f\n", "q 300 0 0 100 0 0 cm BI /W 2 /H 2 /CS /G /BPC 8 ID \u{7f}\u{7f}\u{7f}\u{7f} EI Q\n"] {
        let mut doc = page_pdf((300.0, 100.0), "/Font << /F1 5 0 R >>", "", &format!("{text}{cover}"), &[HELVETICA.to_vec()]);
        assert_eq!(line_flags(&doc), [("Secret".into(), true, false)], "{cover}");
        assert_eq!(painted_over(&doc, 0).unwrap(), [None], "{cover}");
        crate::replace_line(&mut doc, 0, 0, "Public").unwrap();
        assert_eq!(line_flags(&doc), [("Public".into(), true, false)], "{cover}");
    }
}

#[test]
fn transparency_set_earlier_or_on_a_group_keeps_a_later_fill_from_covering() {
    let text = "BT /F1 12 Tf 20 40 Td (Secret) Tj ET\n";
    let resources = "/Font << /F1 5 0 R >> /XObject << /Fg 6 0 R /Fn 7 0 R >> \
        /ExtGState << /Half << /ca 0.5 >> /Full << /ca 1 >> /Masked << /SMask << /Type /Mask /S /Luminosity /G 6 0 R >> >> \
        /Unmasked << /SMask /None >> /Multiply << /BM /Multiply >> /Normal << /BM [/Normal] >> >> \
        /ColorSpace << /NoInk [/Separation /None /DeviceGray << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>] >>";
    let fill = b"/Full gs 1 g 15 30 70 25 re f";
    let objects = [
        HELVETICA.to_vec(),
        stream_obj("/Type /XObject /Subtype /Form /BBox [0 0 300 100] /Group << /S /Transparency >>", fill),
        stream_obj("/Type /XObject /Subtype /Form /BBox [0 0 300 100]", fill),
    ];
    for (cover, hidden) in [
        // A soft mask or a blend mode stays when a later state sets full alpha.
        ("/Masked gs /Full gs 1 g 15 30 70 25 re f\n", false),
        ("/Multiply gs /Full gs 1 g 15 30 70 25 re f\n", false),
        // Lifted by a state that sets it back.
        ("/Masked gs /Unmasked gs 1 g 15 30 70 25 re f\n", true),
        ("/Multiply gs /Normal gs 1 g 15 30 70 25 re f\n", true),
        // A transparency group drawn at half opacity is half opacity whatever it sets inside; a
        // form that isn't a group sets the page's alpha itself.
        ("/Half gs /Fg Do\n", false),
        ("/Masked gs /Fg Do\n", false),
        ("/Fg Do\n", true),
        ("/Half gs /Fn Do\n", true),
        // A colour space of colorant None paints nothing; a device colour after it does.
        ("/NoInk cs 1 sc 15 30 70 25 re f\n", false),
        ("/NoInk cs 1 sc 0 g 15 30 70 25 re f\n", true),
    ] {
        let doc = page_pdf((300.0, 100.0), resources, "", &format!("{text}{cover}"), &objects);
        assert_eq!(line_flags(&doc), [("Secret".into(), hidden, false)], "{cover}");
        assert_eq!(painted_over(&doc, 0).unwrap(), [hidden.then_some(Cover::Shape)], "{cover}");
    }
}

#[test]
fn an_annotation_appearance_never_hides_the_page_text() {
    // A white square annotation over the word: annotations aren't page content (they can be
    // hidden, or not printed), so the word stays visible, editable text.
    let mut doc = page_pdf(
        (300.0, 100.0),
        "/Font << /F1 5 0 R >>",
        "/Annots [6 0 R]",
        "BT /F1 12 Tf 20 40 Td (Secret) Tj ET\n",
        &[
            HELVETICA.to_vec(),
            b"<< /Type /Annot /Subtype /Square /Rect [15 30 85 55] /IC [1 1 1] /AP << /N 7 0 R >> >>".to_vec(),
            stream_obj("/Type /XObject /Subtype /Form /BBox [0 0 70 25]", b"1 g 0 0 70 25 re f"),
        ],
    );
    assert_eq!(line_flags(&doc), [("Secret".into(), false, false)]);
    crate::replace_line(&mut doc, 0, 0, "Public").unwrap();
}
