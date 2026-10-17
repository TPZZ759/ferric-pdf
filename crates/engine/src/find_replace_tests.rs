//! Find and replace on recognised text over a scan, end to end: a text page rendered to pixels,
//! wrapped as a scan and recognised (Scan & OCR), then found and replaced. The words go through
//! the scan edit path (`replace_word`: only that word is repainted); the image elsewhere is
//! unchanged and the new words read back. Needs the OCR models (`PDFCRAFT_MODELS`) and skips
//! without them.

use std::sync::Arc;

use image::ImageEncoder;

use super::*;

const PARAGRAPH: &str = "The quick brown fox jumps over the lazy dog. Pack my box with five dozen liquor jugs. How vexingly quick daft zebras jump.";

fn render(bytes: &Arc<Vec<u8>>, dpi: f64) -> (u32, u32, Vec<u8>) {
    let mut r = pdfcraft_render::PageRenderer::new(bytes.clone(), pdfcraft_render::RenderConfig::default());
    let out = r.render(pdfcraft_render::RenderRequest { page: 0, scale: (dpi / 72.0) as f32, ..Default::default() });
    assert!(out.error.is_none(), "{:?}", out.error);
    (out.width, out.height, out.rgba.to_vec())
}

fn image_grey(s: &Session, id: DocId) -> Vec<u8> {
    let (_, bytes) = s.get(id).unwrap().page_image_file(0, 0).unwrap();
    image::load_from_memory(&bytes).unwrap().into_luma8().into_raw()
}

#[test]
fn find_and_replace_repaints_only_the_replaced_words_of_a_scan() {
    if !ocr::available() {
        eprintln!("skipped: OCR models not installed");
        return;
    }
    let Ok(ocr) = ocr::engine() else { return };
    let dpi = 300.0;
    let mut s = Session::new().with_clock(|| 1_700_000_000);
    let text = s.write_new(&pdfcraft_create::from_text("t", PARAGRAPH, (432.0, 230.0), 12.0).unwrap()).unwrap();
    let (w, h, rgba) = render(&text, dpi);
    let grey: Vec<u8> = rgba.chunks(4).map(|p| ((u32::from(p[0]) * 299 + u32::from(p[1]) * 587 + u32::from(p[2]) * 114) / 1000) as u8).collect();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(&grey, w, h, image::ExtendedColorType::L8).unwrap();
    let pdf = s.create_from_images_with_resolution(&[("scan.png".into(), png)], ImageResolution::Dpi(dpi)).unwrap();
    let id = s.open("scan.pdf", None, pdf, None).unwrap();
    s.recognize_text(id, &[], ocr::OcrSettings { dpi: dpi as f32, ..Default::default() }).unwrap();
    let before = image_grey(&s, id);

    // Two "quick" on the page, on different lines; both are recognised text over the scan.
    let opts = FindOptions::default();
    let found = s.get(id).unwrap().find_text(None, "quick", &opts).unwrap();
    assert_eq!(found.occurrences.len(), 2, "{:?}", found.occurrences.iter().map(|o| &o.text).collect::<Vec<_>>());
    assert!(found.occurrences.iter().all(|o| o.scanned));
    let boxes: Vec<[f64; 4]> = found.occurrences.iter().map(|o| o.rect).collect();
    s.apply(id, Edit::FindReplace { pages: None, query: "quick".into(), replacement: "swift".into(), options: opts, only: None }).unwrap();
    let report = s.get(id).unwrap().find_replace_report.clone().unwrap();
    assert_eq!((report.replaced, report.failed.len()), (2, 0), "{:?}", report.failed);

    // The text layer and the picture both say "swift" now.
    let lines: Vec<String> = s.get(id).unwrap().text_lines(0).into_iter().map(|l| l.text.to_lowercase()).collect();
    assert!(lines.iter().filter(|l| l.contains("swift")).count() == 2 && lines.iter().all(|l| !l.contains("quick")), "{lines:?}");
    let (w2, h2, rgba) = render(&s.get(id).unwrap().bytes, dpi);
    let read = ocr.recognize_language(&rgba, w2, h2, "en").unwrap().iter().map(|l| l.text()).collect::<Vec<_>>().join(" ").to_lowercase();
    assert!(read.contains("swift") && !read.contains("quick"), "{read}");

    // Away from the two words the scan is untouched: the middle of the line between them
    // ("my box with five dozen liquor jugs…") is byte for byte what it was.
    let after = image_grey(&s, id);
    let [a, b, c, d, e, f] = s.get(id).unwrap().page_images(0)[0].matrix;
    let det = a * d - b * c;
    let px = |x: f64, y: f64| {
        let (x, y) = (x - e, y - f);
        (((d * x - c * y) / det) * f64::from(w), (1.0 - (a * y - b * x) / det) * f64::from(h))
    };
    let lines_now = s.get(id).unwrap().text_lines(0);
    let middle = lines_now.iter().find(|l| l.text.contains("liquor")).expect("the liquor line");
    assert!(boxes.iter().all(|r| !(r[0] < middle.rect[2] && r[2] > middle.rect[0] && r[1] < middle.rect[3] - 4.0 && r[3] > middle.rect[1] + 4.0)));
    let (p0, p1) = (px(middle.rect[0], middle.rect[3] - 4.0), px(middle.rect[2], middle.rect[1] + 4.0));
    let mut compared = 0;
    for y in (p0.1 as u32)..(p1.1 as u32) {
        for x in (p0.0 as u32)..(p1.0 as u32) {
            let i = (y * w + x) as usize;
            assert_eq!(before.get(i), after.get(i), "pixel ({x},{y}) of the untouched line changed");
            compared += 1;
        }
    }
    assert!(compared > 10_000, "{compared} pixels compared");
    // One undo puts both words back.
    s.undo(id).unwrap();
    assert_eq!(image_grey(&s, id), before);
}
