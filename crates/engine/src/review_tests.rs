//! Scan & OCR ▸ Correct recognized text, end to end: accept and correct recognised words as
//! undoable steps, the text layer after saving and reopening, and (with the OCR models, which
//! these skip without) a real scan corrected without and with repainting.

use std::sync::Arc;

use super::*;
use pdfcraft_ocr::PlacedWord;

fn word(text: &str, x: f64, y: f64, w: f64, confidence: f32) -> PlacedWord {
    PlacedWord { text: text.into(), origin: [x, y], across: [w, 0.0], up: [0.0, 12.0], confidence }
}

/// A text page with these recognised words (as `ocr_recognize` writes them) over it.
fn recognised(s: &mut Session, words: Vec<PlacedWord>) -> DocId {
    let pdf = s.create_from_text("t", "Page text").unwrap();
    let id = s.open("doc.pdf", None, pdf, None).unwrap();
    s.apply(id, Edit::AddOcrText { page: 0, words }).unwrap();
    id
}

fn found(s: &Session, id: DocId) -> Vec<(usize, String, f32)> {
    s.get(id).unwrap().ocr_suspects(0, 1.01).unwrap().into_iter().map(|w| (w.index, w.text, w.confidence)).collect()
}

fn page_text(s: &Session, id: DocId) -> String {
    let doc = s.get(id).unwrap();
    let mut r = pdfcraft_render::PageRenderer::new(doc.bytes.clone(), doc.config.clone());
    let out = r.render(pdfcraft_render::RenderRequest { page: 0, kind: pdfcraft_render::RequestKind::Text, scale: 1.0, ..Default::default() });
    out.text.map(|t| t.plain_text()).unwrap_or_default()
}

#[test]
fn accepting_and_correcting_words_are_single_undoable_steps() {
    let mut s = Session::new().with_clock(|| 1_700_000_000);
    let id =
        recognised(&mut s, vec![word("Helo", 72.0, 600.0, 40.0, 0.5), word("wrold", 130.0, 600.0, 45.0, 0.3), word("fine", 72.0, 570.0, 30.0, 0.95)]);
    // Worst first, each with the index that names it.
    let all = found(&s, id);
    assert_eq!(all.iter().map(|w| w.1.as_str()).collect::<Vec<_>>(), ["wrold", "Helo", "fine"]);
    let wrold = all[0].0;
    let helo = all[1].0;

    // Correct: only the invisible text changes. The page's picture is what it was.
    let before = s.get(id).unwrap().bytes.clone();
    s.apply(id, Edit::CorrectOcrWord { page: 0, index: wrold, was: Some("wrold".into()), text: "world".into(), repaint: false }).unwrap();
    assert_eq!(s.get(id).unwrap().can_undo(), Some("Correct recognized text"));
    let now = found(&s, id);
    assert!(now.iter().any(|w| w.1 == "world" && w.2 == 1.0) && !now.iter().any(|w| w.1 == "wrold"), "{now:?}");
    let text = page_text(&s, id);
    assert!(text.contains("world") && !text.contains("wrold") && text.contains("Helo"), "{text}");

    // Accept: the confidence goes to 1 and the text stays.
    s.apply(id, Edit::AcceptOcrWords { page: 0, words: vec![helo] }).unwrap();
    assert_eq!(s.get(id).unwrap().can_undo(), Some("Accept recognized text"));
    let doc = s.get(id).unwrap();
    assert!(doc.ocr_suspects(0, 0.8).unwrap().is_empty());
    assert!(page_text(&s, id).contains("Helo"));

    // Saved and reopened, the page still knows the words are checked.
    let saved = s.save_bytes(id).unwrap();
    let reopened = s.open("saved.pdf", None, saved, None).unwrap();
    let again = found(&s, reopened);
    assert!(again.iter().all(|w| w.2 >= 0.95) && again.iter().any(|w| w.1 == "world"), "{again:?}");

    // One undo step each.
    s.undo(id).unwrap();
    assert_eq!(s.get(id).unwrap().can_undo(), Some("Correct recognized text"));
    s.undo(id).unwrap();
    assert_eq!(*s.get(id).unwrap().bytes, *before);
    assert_eq!(found(&s, id).iter().map(|w| w.1.as_str()).collect::<Vec<_>>(), ["wrold", "Helo", "fine"]);

    // Accepting several words at once is one step too.
    s.apply(id, Edit::AcceptOcrWords { page: 0, words: vec![wrold, helo] }).unwrap();
    assert!(s.get(id).unwrap().ocr_suspects(0, 0.9).unwrap().is_empty());
    s.undo(id).unwrap();
    assert_eq!(s.get(id).unwrap().ocr_suspects(0, 0.9).unwrap().len(), 2);

    // A refused edit leaves the document and its history alone.
    let n = s.get(id).unwrap().bytes.clone();
    for bad in [
        Edit::CorrectOcrWord { page: 0, index: wrold, was: Some("something else".into()), text: "x".into(), repaint: false },
        Edit::CorrectOcrWord { page: 0, index: 99, was: None, text: "x".into(), repaint: false },
        Edit::CorrectOcrWord { page: 0, index: wrold, was: None, text: "  ".into(), repaint: false },
        Edit::CorrectOcrWord { page: 4, index: 0, was: None, text: "x".into(), repaint: false },
        Edit::AcceptOcrWords { page: 0, words: vec![99] },
    ] {
        assert!(s.apply(id, bad).is_err());
    }
    assert!(Arc::ptr_eq(&n, &s.get(id).unwrap().bytes) || *n == *s.get(id).unwrap().bytes);
    assert_eq!(s.get(id).unwrap().can_undo(), Some("Recognize text"));
}

/// The scan: a text page as a picture, recognised, then a word corrected. Text only leaves the
/// picture byte for byte; repainting changes it where the word is and nowhere else.
#[test]
fn correcting_a_scanned_word_can_leave_the_picture_alone_or_repaint_it() {
    if !ocr::available() {
        eprintln!("skipped: OCR models not installed");
        return;
    }
    let mut s = Session::new().with_clock(|| 1_700_000_000);
    let text = s.create_from_text("t", "The quick brown fox jumps over the lazy dog today").unwrap();
    let id = s.open("text.pdf", None, text, None).unwrap();
    let png = export::Exporter::new(s.get(id).unwrap()).png(0, 200.0).unwrap();
    let pdf = s.create_from_images(&[("scan.png".into(), png)]).unwrap();
    let id = s.open("scan.pdf", None, pdf, None).unwrap();
    s.recognize_text(id, &[], ocr::OcrSettings { dpi: 200.0, ..Default::default() }).unwrap();
    let words = s.get(id).unwrap().ocr_suspects(0, 1.01).unwrap();
    let brown = words.iter().find(|w| w.text.to_lowercase().contains("brown")).expect("brown was recognised").clone();
    let image = |s: &Session| s.get(id).unwrap().page_image_file(0, 0).unwrap().1;
    let original = image(&s);

    // Text only: the picture is the same file, the layer says the new word.
    s.apply(id, Edit::CorrectOcrWord { page: 0, index: brown.index, was: None, text: "browne".into(), repaint: false }).unwrap();
    assert_eq!(image(&s), original, "the scan is untouched");
    let t = page_text(&s, id).to_lowercase();
    assert!(t.contains("browne") && !t.contains("brown "), "{t}");
    let after = s.get(id).unwrap().ocr_suspects(0, 1.01).unwrap();
    let w = after.iter().find(|w| w.text == "browne").expect("the corrected word is in the layer");
    assert_eq!(w.confidence, 1.0);
    assert!((w.rect[0] - brown.rect[0]).abs() < 1.0 && (w.rect[2] - brown.rect[2]).abs() < 1.0, "{w:?} vs {brown:?}");
    s.undo(id).unwrap();

    // Repainting: the picture changes (the old letters are replaced by the new) and the layer agrees.
    let brown = s.get(id).unwrap().ocr_suspects(0, 1.01).unwrap().into_iter().find(|w| w.text.to_lowercase().contains("brown")).unwrap();
    s.apply(id, Edit::CorrectOcrWord { page: 0, index: brown.index, was: None, text: "green".into(), repaint: true }).unwrap();
    assert_ne!(image(&s), original, "the new word is painted into the scan");
    let t = page_text(&s, id).to_lowercase();
    assert!(t.contains("green") && !t.contains("brown"), "{t}");
    s.undo(id).unwrap();
    assert_eq!(image(&s), original, "undo restores the scan");
}
