//! Edit text ▸ Find and replace: the panel (Ctrl+H while editing, the Edit menu command), its
//! count and highlights, Find next, Replace and Replace all as one undo step.

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_ui_egui::{Mode, PdfCraftApp};

/// `n` pages of 200×300; page i says "Page i+1 pages PAGE".
fn fixture(n: usize) -> Vec<u8> {
    let mut objs: Vec<String> = vec!["<< /Type /Catalog /Pages 2 0 R >>".into()];
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {n} /MediaBox [0 0 200 300] >>", kids.join(" ")));
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
    for i in 0..n {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> >> >>", 5 + 2 * i));
        let body = format!("BT /F1 12 Tf 20 150 Td (Page {} pages PAGE) Tj ET", i + 1);
        objs.push(format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()));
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
    out
}

fn harness(pages: usize) -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("doc.pdf", None, fixture(pages)).unwrap();
        app
    });
    for _ in 0..3000 {
        h.run_steps(2);
        if !h.state().render_pending() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    h
}

fn lines(h: &Harness<'static, PdfCraftApp>, page: usize) -> Vec<String> {
    let s = h.state();
    s.session.get(s.views[s.active.unwrap()].id).unwrap().text_lines(page).into_iter().map(|l| l.text).collect()
}

fn type_into(h: &mut Harness<'static, PdfCraftApp>, label: &str, text: &str) {
    h.get_by_role_and_label(Role::TextInput, label).click();
    h.run_steps(2);
    h.get_by_role_and_label(Role::TextInput, label).type_text(text);
    h.run_steps(3);
}

#[test]
fn find_and_replace_panel_counts_highlights_and_replaces_all_as_one_step() {
    let mut h = harness(2);
    let i = h.state().active.unwrap();
    assert!(h.state_mut().execute("edit.find_replace"));
    h.run_steps(3);
    h.get_by_label("Find and replace");
    type_into(&mut h, "Find text", "page");
    // Three matches on each of two pages, in reading order, the first one current.
    {
        let r = h.state().views[i].replace.as_ref().expect("the panel is open");
        assert_eq!(r.matches.len(), 6);
        assert_eq!((r.matches[0].page, r.matches[0].text.as_str()), (0, "Page"));
        assert!(r.matches[0].rect[2] > r.matches[0].rect[0] && r.matches[0].rect[3] > r.matches[0].rect[1]);
        assert_eq!(r.current, Some(0));
    }
    h.get_by_label("Match 1 of 6");
    // Find next steps (the first press lands on the match the search found).
    h.get_by_label("Find next").click();
    h.run_steps(3);
    h.get_by_label("Find next").click();
    h.run_steps(3);
    h.get_by_label("Match 2 of 6");
    // The options narrow the search.
    h.get_by_label("Case-sensitive").click();
    h.run_steps(3);
    h.get_by_label("Match 1 of 2");
    // Replace all, with the case option on: "Page" (page 1, page 2).
    type_into(&mut h, "Replace with", "Sheet");
    h.get_by_label("Replace all").click();
    h.run_steps(4);
    assert_eq!(lines(&h, 0), vec!["Sheet 1 pages PAGE"]);
    assert_eq!(lines(&h, 1), vec!["Sheet 2 pages PAGE"]);
    h.get_by_label_contains("Replaced 2");
    // One undo step puts both back.
    let s = h.state_mut();
    let id = s.views[i].id;
    assert_eq!(s.session.undo_label().map(|l| l.as_str().to_owned()), Some("Find and replace".to_owned()));
    s.undo();
    h.run_steps(3);
    assert_eq!((lines(&h, 0), lines(&h, 1)), (vec!["Page 1 pages PAGE".to_owned()], vec!["Page 2 pages PAGE".to_owned()]));
    let _ = id;
}

#[test]
fn replace_changes_only_the_current_match_and_moves_on() {
    let mut h = harness(2);
    let i = h.state().active.unwrap();
    h.state_mut().execute("edit.find_replace");
    h.run_steps(3);
    type_into(&mut h, "Find text", "pages");
    type_into(&mut h, "Replace with", "leaves");
    h.get_by_label("Replace").click();
    h.run_steps(4);
    assert_eq!(lines(&h, 0), vec!["Page 1 leaves PAGE"]);
    assert_eq!(lines(&h, 1), vec!["Page 2 pages PAGE"]);
    // The next match (page 2) is current now.
    let r = h.state().views[i].replace.as_ref().unwrap();
    assert_eq!(r.matches.len(), 1);
    assert_eq!(r.current, Some(0));
    assert_eq!(r.matches[0].page, 1);
}

#[test]
fn an_invalid_expression_is_said_not_searched() {
    let mut h = harness(1);
    h.state_mut().execute("edit.find_replace");
    h.run_steps(3);
    h.get_by_label("Regular expression").click();
    h.run_steps(2);
    type_into(&mut h, "Find text", "(");
    let i = h.state().active.unwrap();
    let r = h.state().views[i].replace.as_ref().unwrap();
    assert!(r.matches.is_empty() && r.error.as_deref().is_some_and(|e| e.contains("regular expression")), "{:?}", r.error);
}

#[test]
fn ctrl_h_opens_find_and_replace_while_editing_and_is_read_mode_elsewhere() {
    let mut h = harness(1);
    let i = h.state().active.unwrap();
    let ctrl_h = |h: &mut Harness<'static, PdfCraftApp>| {
        h.key_press_modifiers(Modifiers::COMMAND | Modifiers::CTRL, Key::H);
        h.run_steps(3);
    };
    // Not editing: Read mode, as before.
    ctrl_h(&mut h);
    assert!(h.state().views[i].replace.is_none());
    assert_eq!(h.state().mode, Mode::Read);
    h.state_mut().mode = Mode::Edit;
    h.run_steps(2);
    ctrl_h(&mut h);
    assert!(h.state().views[i].replace.is_some(), "Ctrl+H opens the panel in Edit mode");
    // Ctrl+F swaps it for the find bar.
    h.state_mut().execute("edit.find");
    h.run_steps(2);
    assert!(h.state().views[i].replace.is_none() && h.state().views[i].find.is_some());
}
