//! Scan & OCR ▸ Correct recognized text in the real shell (egui_kittest): the review window
//! lists the words recognition was unsure of, worst first; selecting one takes the page to it;
//! Accept and Correct (Enter, Tab) are one undo step each; Edit mode underlines the same words
//! when "Show suspects" is on.

use egui::{Key, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_ui_egui::PdfCraftApp;
use pdfcraft_ui_egui::canvas::PageXform;

/// A one-page PDF with a recognised text layer as Scan & OCR writes it: each word in marked
/// content holding the confidence recognition had in it. "bottom" sits low on the page.
fn recognised_pdf() -> Vec<u8> {
    let layer = "/OCR BMC\nBT\n3 Tr\n/F1 1 Tf\n\
/Span <</PCConf 0.62>> BDC\n60 0 0 14 100 700 Tm (Helo) Tj\nEMC\n\
/Span <</PCConf 0.31>> BDC\n70 0 0 14 200 700 Tm (wrold) Tj\nEMC\n\
/Span <</PCConf 0.97>> BDC\n50 0 0 14 100 660 Tm (fine) Tj\nEMC\n\
/Span <</PCConf 0.12>> BDC\n80 0 0 14 200 90 Tm (bottom) Tj\nEMC\nET\nEMC\n";
    let objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".into(),
        "<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!("<< /Length {} >>\nstream\n{layer}\nendstream", layer.len() + 1),
    ];
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = bytes.len();
    bytes.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offsets {
        bytes.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    bytes
}

fn open(bytes: Vec<u8>) -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 1000.0)).with_step_dt(0.05).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("doc.pdf", None, bytes).expect("fixture opens");
        app
    });
    h.run_steps(4);
    h
}

fn settle(h: &mut Harness<'static, PdfCraftApp>) {
    for _ in 0..40 {
        h.run_steps(2);
        if !h.state().render_pending() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    h.run_steps(2);
}

fn review<'a>(h: &'a Harness<'static, PdfCraftApp>) -> &'a pdfcraft_ui_egui::OcrReview {
    h.state().ocr_review.as_ref().expect("the review window is open")
}

fn suspects(h: &Harness<'static, PdfCraftApp>, below: f32) -> Vec<(String, f32)> {
    let app = h.state();
    app.session.get(app.views[0].id).unwrap().ocr_suspects(0, below).unwrap().into_iter().map(|w| (w.text, w.confidence)).collect()
}

fn undo_label(h: &Harness<'static, PdfCraftApp>) -> Option<String> {
    let app = h.state();
    app.session.get(app.views[0].id).unwrap().can_undo().map(str::to_owned)
}

/// Where the user-space point `p` of page 1 is on screen.
fn screen(h: &Harness<'static, PdfCraftApp>, p: [f32; 2]) -> Pos2 {
    let app = h.state();
    let view = &app.views[0];
    let doc = app.session.get(view.id).unwrap();
    let xf = PageXform { rect: view.page_screen_rect(0).unwrap(), rot: view.rotation, pw: doc.info.pages[0].width, ph: doc.info.pages[0].height };
    xf.user_point(&doc.info, 0, p)
}

/// How many pixels of the page screenshot are the suspect mark's orange.
fn orange(h: &mut Harness<'static, PdfCraftApp>) -> usize {
    let img = h.render().unwrap();
    img.pixels().filter(|p| p[0] > 215 && (90..150).contains(&p[1]) && p[2] < 40).count()
}

#[test]
fn the_window_lists_suspects_and_accepting_and_correcting_move_on() {
    let mut h = open(recognised_pdf());
    assert!(h.state().ocr_review.is_none());
    assert!(h.state_mut().execute("ocr.correct"));
    settle(&mut h);
    // Worst first, under the 80% Scan & OCR counts by; the selected one fills the field.
    assert_eq!(review(&h).listed(), ["bottom", "wrold", "Helo"]);
    assert_eq!(review(&h).text, "bottom");
    h.get_by_label("Accept");
    h.get_by_label("Accept all");
    h.get_by_label("Previous suspect");
    h.get_by_label("Next suspect");

    // Selecting the word takes the page to it: it is on screen though it sits at the page's foot.
    let at = screen(&h, [240.0, 97.0]);
    assert!(at.y > 60.0 && at.y < 990.0 && at.x > 0.0 && at.x < 1000.0, "the word is shown at {at:?}");

    // Next / previous.
    h.get_by_label("Next suspect").click();
    settle(&mut h);
    assert_eq!(review(&h).text, "wrold");
    h.get_by_label("Previous suspect").click();
    settle(&mut h);
    assert_eq!(review(&h).text, "bottom");
    h.get_by_label("Next suspect").click();
    settle(&mut h);

    // Correct: type the right word, then press Correct. One undo step; on to the next word.
    h.state_mut().ocr_review.as_mut().unwrap().text = "world".into();
    settle(&mut h);
    h.get_by_label("Correct").click();
    settle(&mut h);
    assert_eq!(undo_label(&h).as_deref(), Some("Correct recognized text"));
    assert!(suspects(&h, 1.01).iter().any(|(t, c)| t == "world" && *c == 1.0) && !suspects(&h, 1.01).iter().any(|(t, _)| t == "wrold"));
    assert_eq!(review(&h).listed(), ["bottom", "Helo"]);
    assert_eq!(review(&h).text, "Helo", "on to the next suspect");

    // Enter accepts the word as it is, and goes on.
    assert!(h.ctx.memory(|m| m.has_focus(egui::Id::new("ocr-review-field"))), "the field has the keyboard");
    h.key_press(Key::Enter);
    settle(&mut h);
    assert_eq!(undo_label(&h).as_deref(), Some("Accept recognized text"));
    assert_eq!(review(&h).listed(), ["bottom"]);
    assert!(suspects(&h, 0.8).iter().all(|(t, _)| t == "bottom"));

    // Enter on a changed field corrects it.
    h.state_mut().ocr_review.as_mut().unwrap().text = "bottom line".into();
    settle(&mut h);
    h.key_press(Key::Enter);
    settle(&mut h);
    assert_eq!(undo_label(&h).as_deref(), Some("Correct recognized text"));
    assert!(review(&h).listed().is_empty());
    assert!(suspects(&h, 1.01).iter().any(|(t, _)| t == "bottom line"));

    // Each action undoes on its own, and the list follows.
    for expected in ["Correct recognized text", "Accept recognized text", "Correct recognized text"] {
        assert_eq!(undo_label(&h).as_deref(), Some(expected));
        h.state_mut().undo();
        settle(&mut h);
    }
    assert_eq!(review(&h).listed(), ["bottom", "wrold", "Helo"]);
}

#[test]
fn tab_goes_to_the_next_suspect_and_the_slider_sets_the_threshold() {
    let mut h = open(recognised_pdf());
    assert!(h.state_mut().execute("ocr.correct"));
    settle(&mut h);
    assert_eq!(review(&h).text, "bottom");
    // The field has the keyboard: Tab moves on, Shift+Tab back.
    h.key_press(Key::Tab);
    settle(&mut h);
    assert_eq!(review(&h).text, "wrold");
    h.key_press_modifiers(egui::Modifiers::SHIFT, Key::Tab);
    settle(&mut h);
    assert_eq!(review(&h).text, "bottom");
    // A stricter threshold lists fewer words; a looser one the doubtful-but-likely ones too.
    h.state_mut().ocr_review.as_mut().unwrap().threshold = 0.5;
    settle(&mut h);
    assert_eq!(review(&h).listed(), ["bottom", "wrold"]);
    h.state_mut().ocr_review.as_mut().unwrap().threshold = 1.0;
    settle(&mut h);
    assert_eq!(review(&h).listed(), ["bottom", "wrold", "Helo", "fine"]);
    // Nothing was changed by looking.
    assert_eq!(undo_label(&h), None);
}

#[test]
fn accept_all_is_one_step_and_the_repaint_choice_is_remembered() {
    let mut h = open(recognised_pdf());
    assert!(h.state_mut().execute("ocr.correct"));
    settle(&mut h);
    h.get_by_label("Accept all").click();
    settle(&mut h);
    assert_eq!(undo_label(&h).as_deref(), Some("Accept recognized text"));
    assert!(suspects(&h, 0.8).is_empty());
    assert!(review(&h).listed().is_empty());
    h.get_by_label("No suspects below this confidence");
    h.state_mut().undo();
    settle(&mut h);
    assert_eq!(suspects(&h, 0.8).len(), 3);
    assert_eq!(review(&h).listed().len(), 3);
    // Closing and reopening keeps the choices.
    h.state_mut().ocr_review.as_mut().unwrap().repaint = true;
    h.state_mut().ocr_review.as_mut().unwrap().threshold = 0.4;
    h.get_by_label("Close").click();
    settle(&mut h);
    assert!(!review(&h).is_open());
    assert!(h.state_mut().execute("ocr.correct"));
    settle(&mut h);
    assert!(review(&h).repaint && (review(&h).threshold - 0.4).abs() < 1e-6);
}

#[test]
fn show_suspects_underlines_the_doubtful_words_in_edit_mode() {
    let mut h = open(recognised_pdf());
    assert!(h.state_mut().execute("edit.edit_text"));
    settle(&mut h);
    let plain = orange(&mut h);
    h.get_by_label("Show suspects").click();
    settle(&mut h);
    assert!(h.state().show_suspects);
    let marked = orange(&mut h);
    assert!(marked > plain + 40, "the doubtful words are underlined: {plain} -> {marked}");
    h.get_by_label("Show suspects").click();
    settle(&mut h);
    assert!(orange(&mut h) <= plain + 5, "and the marks go away");
}

fn shot(h: &mut Harness<'static, PdfCraftApp>, dir: &std::path::Path, name: &str) {
    settle(h);
    std::fs::create_dir_all(dir).unwrap();
    h.render().unwrap().save(dir.join(name)).unwrap();
}

/// Screenshots on the shared corpus (not a check; run by hand, needs the OCR models):
/// `PDFCRAFT_REVIEW_CORPUS=<corpus>/scans PDFCRAFT_REVIEW_SHOTS=<dir> cargo test --test ocr_review corpus -- --ignored`.
#[test]
#[ignore]
fn corpus_screenshots() {
    let (Ok(corpus), Ok(shots)) = (std::env::var("PDFCRAFT_REVIEW_CORPUS"), std::env::var("PDFCRAFT_REVIEW_SHOTS")) else { return };
    if !pdfcraft_engine::ocr::available() {
        eprintln!("skipped: OCR models not installed");
        return;
    }
    let (corpus, shots) = (std::path::Path::new(&corpus), std::path::Path::new(&shots));
    for name in ["jpeg-q30", "bad-combo"] {
        let mut h = open(std::fs::read(corpus.join(format!("{name}.pdf"))).unwrap());
        {
            let app = h.state_mut();
            let (_, id) = app.active_ids().unwrap();
            let found = app.session.recognize_text(id, &[], pdfcraft_engine::ocr::OcrSettings::default()).unwrap();
            eprintln!("{name}: {} words, {} low", found[0].words.len(), found[0].low_confidence_words);
            let doc = app.session.get(id).unwrap();
            app.views[0].document_changed(&doc.info);
        }
        h.run_steps(4);
        // Show the most doubtful words: a looser threshold when the scan is read well.
        assert!(h.state_mut().execute("ocr.correct"));
        settle(&mut h);
        for threshold in [0.8, 0.9, 0.97, 1.0] {
            if review(&h).count() >= 4 {
                break;
            }
            h.state_mut().ocr_review.as_mut().unwrap().threshold = threshold;
            settle(&mut h);
        }
        eprintln!("{name}: listed {:?}", review(&h).listed());
        shot(&mut h, shots, &format!("review-{name}-window.png"));
        // Edit mode marks the same words on the page.
        h.state_mut().show_suspects = true;
        h.state_mut().close_ocr_review();
        assert!(h.state_mut().execute("edit.edit_text"));
        shot(&mut h, shots, &format!("review-{name}-edit-marks.png"));
        h.state_mut().show_suspects = false;
        // Correct the first suspect to what a reader sees, then show the next one.
        assert!(h.state_mut().execute("ocr.correct"));
        settle(&mut h);
        if review(&h).count() > 1 {
            let was = review(&h).text.clone();
            h.state_mut().ocr_review.as_mut().unwrap().text = format!("{was}*");
            settle(&mut h);
            shot(&mut h, shots, &format!("review-{name}-typing.png"));
            h.key_press(Key::Enter);
            shot(&mut h, shots, &format!("review-{name}-next.png"));
        }
    }
}
