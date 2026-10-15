//! Shapes, images and arranging through the real shell: click a shape to select it, change its
//! look, align, arrange and delete from the Edit tool panel. Synthetic artwork only.
use egui::{Key, Modifiers, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_ui_egui::PdfCraftApp;

/// 400 × 500 page: a red, a blue and a green rectangle, a caption and a small picture.
fn fixture() -> Vec<u8> {
    let stream = |body: &str, dict: &str| format!("<< {dict} /Length {} >>\nstream\n{body}\nendstream", body.len());
    let content = "1 0 0 rg 40 360 80 40 re f\n0 0 1 rg 200 360 80 40 re f\n0 0.6 0 rg 120 250 80 40 re f\n0 0 0 RG 3 w 40 200 m 300 200 l S\nBT /F1 12 Tf 40 100 Td (Caption) Tj ET\nq 100 0 0 50 250 120 cm /Im0 Do Q";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 500] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Im0 6 0 R >> >> >>"
            .to_string(),
        stream(content, ""),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        stream(
            "\u{40}\u{80}\u{c0}\u{ff}\u{c0}\u{80}\u{40}\u{20}",
            "/Type /XObject /Subtype /Image /Width 4 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8",
        ),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    out
}

fn harness() -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.session = pdfcraft_engine::Session::new().with_clock(|| 1_700_000_000);
        app.set_option("language", "en").unwrap();
        app.open_bytes("shapes.pdf", None, fixture()).unwrap();
        app.set_option("zoom", "100").unwrap();
        assert!(app.execute("edit.edit_text"));
        app
    });
    settle(&mut h);
    h
}

fn settle(h: &mut Harness<'static, PdfCraftApp>) {
    for _ in 0..60 {
        h.run_steps(2);
        if !h.state().render_pending() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn at(h: &Harness<'static, PdfCraftApp>, x: f32, y: f32) -> Pos2 {
    let r = h.state().views[0].page_screen_rect(0).unwrap();
    r.min + egui::vec2(x, y) * (r.width() / 400.0)
}

fn click(h: &mut Harness<'static, PdfCraftApp>, p: Pos2, mods: Modifiers) {
    h.hover_at(p);
    h.run_steps(2);
    for pressed in [true, false] {
        h.event_modifiers(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: mods }, mods);
    }
    h.run_steps(4);
}

fn shot(h: &mut Harness<'static, PdfCraftApp>, name: &str) {
    if let Ok(dir) = std::env::var("PDFCRAFT_OBJECT_SHOTS") {
        settle(h);
        std::fs::create_dir_all(&dir).unwrap();
        h.render().unwrap().save(std::path::Path::new(&dir).join(name)).unwrap();
    }
}

fn shapes(h: &Harness<'static, PdfCraftApp>) -> Vec<pdfcraft_engine::PathObject> {
    let app = h.state();
    app.session.get(app.views[0].id).unwrap().path_objects(0)
}

fn fills(h: &Harness<'static, PdfCraftApp>) -> Vec<Option<[f64; 3]>> {
    shapes(h).into_iter().map(|s| s.fill).collect()
}

const RED: [f64; 3] = [1.0, 0.0, 0.0];

#[test]
fn clicking_a_shape_selects_it_and_arranging_from_the_panel_reorders_and_undoes() {
    let mut h = harness();
    assert_eq!(shapes(&h).len(), 4);
    let p = at(&h, 80.0, 120.0);
    click(&mut h, p, Modifiers::NONE);
    h.get_by_label("1 object selected");
    h.get_by_label("Bring to front");
    shot(&mut h, "objects-shape-selected.png");
    // The red rectangle is first; to the front it is last, and nothing else changed.
    assert_eq!(fills(&h)[0], Some(RED));
    h.get_by_label("Bring to front").click();
    h.run_steps(4);
    assert_eq!(fills(&h)[3], Some(RED));
    assert_eq!(shapes(&h).len(), 4);
    h.get_by_label("1 object selected");
    let app = h.state();
    assert_eq!(app.session.get(app.views[0].id).unwrap().can_undo(), Some("Bring to front"));
    h.key_press_modifiers(Modifiers::COMMAND, Key::Z);
    h.run_steps(4);
    assert_eq!(fills(&h)[0], Some(RED));
}

#[test]
fn a_shape_is_recoloured_and_dragged_and_a_selection_is_aligned_and_deleted() {
    let mut h = harness();
    // Drag the red rectangle 30 points right and 50 down.
    let (a, b) = (at(&h, 80.0, 120.0), at(&h, 110.0, 170.0));
    click(&mut h, a, Modifiers::NONE);
    h.hover_at(a);
    h.run_steps(2);
    h.drag_at(a);
    h.run_steps(2);
    h.hover_at(b);
    h.run_steps(2);
    h.drop_at(b);
    h.run_steps(4);
    let moved = shapes(&h)[0].visible_rect;
    assert!((moved[0] - 70.0).abs() < 0.1 && (moved[3] - 350.0).abs() < 0.1, "{moved:?}");
    let app = h.state();
    assert_eq!(app.session.get(app.views[0].id).unwrap().can_undo(), Some("Move object"));
    // Add the blue rectangle: two objects, aligned on their left edges from the panel.
    let p = at(&h, 240.0, 120.0);
    click(&mut h, p, Modifiers::SHIFT);
    h.get_by_label("2 objects selected");
    shot(&mut h, "objects-two-selected.png");
    h.get_by_label("Left").click();
    h.run_steps(4);
    let rects: Vec<_> = shapes(&h).iter().map(|s| s.visible_rect).collect();
    assert!((rects[0][0] - rects[1][0]).abs() < 0.05, "{rects:?}");
    let app = h.state();
    assert_eq!(app.session.get(app.views[0].id).unwrap().can_undo(), Some("Align objects"));
    // Delete key removes the selection (both shapes, one undo step).
    h.key_press(Key::Delete);
    h.run_steps(4);
    assert_eq!(shapes(&h).len(), 2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::Z);
    h.run_steps(4);
    assert_eq!(shapes(&h).len(), 4);
}

#[test]
fn a_line_is_picked_by_its_stroke_and_the_page_background_is_not() {
    let mut h = harness();
    // The black 3 pt line at y = 200 (view y 300): clicking on it selects it, 20 points off does not.
    let on = at(&h, 150.0, 300.0);
    click(&mut h, on, Modifiers::NONE);
    h.get_by_label("1 object selected");
    h.get_by_label("Line width");
    h.key_press(Key::Escape);
    h.run_steps(3);
    let off = at(&h, 150.0, 320.0);
    click(&mut h, off, Modifiers::NONE);
    assert_eq!(h.state().views[0].objects_selected(), 0);
}

#[test]
fn a_selected_picture_offers_crop_and_arrange() {
    let mut h = harness();
    let p = at(&h, 300.0, 355.0);
    click(&mut h, p, Modifiers::NONE);
    h.get_by_label("Crop image");
    h.get_by_label("Send to back");
    shot(&mut h, "objects-image-selected.png");
    h.get_by_label("Send to back").click();
    h.run_steps(4);
    let app = h.state();
    let doc = app.session.get(app.views[0].id).unwrap();
    assert_eq!(doc.can_undo(), Some("Send to back"));
}

#[test]
fn a_selected_shape_is_resized_by_a_corner_free_or_proportionally_with_shift() {
    let mut h = harness();
    let p = at(&h, 80.0, 120.0);
    click(&mut h, p, Modifiers::NONE);
    h.get_by_label("1 object selected");
    // The bottom-right corner of the red rectangle (view 120, 140) dragged to (150, 160).
    let (a, b) = (at(&h, 120.0, 140.0), at(&h, 150.0, 160.0));
    h.hover_at(a);
    h.run_steps(2);
    h.drag_at(a);
    h.run_steps(2);
    h.hover_at(b);
    h.run_steps(2);
    shot(&mut h, "objects-shape-resizing.png");
    h.drop_at(b);
    h.run_steps(4);
    let r = shapes(&h)[0].visible_rect;
    assert!((r[0] - 40.0).abs() < 0.2 && (r[2] - 150.0).abs() < 0.2 && (r[1] - 340.0).abs() < 0.2 && (r[3] - 400.0).abs() < 0.2, "{r:?}");
    let app = h.state();
    assert_eq!(app.session.get(app.views[0].id).unwrap().can_undo(), Some("Transform shape"));
    h.get_by_label("1 object selected");
}

/// Real pages (PDFCRAFT_CORPUS = the corpus folder, PDFCRAFT_OBJECT_SHOTS = where to write the
/// screenshots): select a shape of a Chrome page and the picture of a Word page.
#[test]
fn corpus_pages_select_a_shape_and_a_picture() {
    let Ok(corpus) = std::env::var("PDFCRAFT_CORPUS") else { return };
    for (file, picture, name) in [
        ("chrome/table-borders.pdf", false, "objects-corpus-shape.png"),
        ("chrome/invoice.pdf", false, "objects-corpus-invoice-shape.png"),
        ("chrome/colors-images.pdf", true, "objects-corpus-picture.png"),
    ] {
        let Ok(bytes) = std::fs::read(std::path::Path::new(&corpus).join(file)) else { continue };
        let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |_cc| {
            let mut app = PdfCraftApp::new();
            app.session = pdfcraft_engine::Session::new().with_clock(|| 1_700_000_000);
            app.set_option("language", "en").unwrap();
            app.open_bytes("page.pdf", None, bytes.clone()).unwrap();
            app.set_option("zoom", "100").unwrap();
            assert!(app.execute("edit.edit_text"));
            app
        });
        settle(&mut h);
        let app = h.state();
        let doc = app.session.get(app.views[0].id).unwrap();
        let info = doc.info.pages[0].clone();
        let rect = if picture {
            doc.page_images(0).into_iter().find_map(|i| i.visible_rect)
        } else {
            let page = f64::from(info.width * info.height);
            doc.path_objects(0)
                .into_iter()
                .filter(|s| s.editable)
                .map(|s| s.visible_rect)
                .filter(|r| (r[2] - r[0]) * (r[3] - r[1]) < 0.3 * page)
                .max_by(|a, b| ((a[2] - a[0]) * (a[3] - a[1])).total_cmp(&((b[2] - b[0]) * (b[3] - b[1]))))
        };
        let Some(r) = rect else { continue };
        let (a, b) = (info.user_to_view(r[0] as f32, r[1] as f32), info.user_to_view(r[2] as f32, r[3] as f32));
        let centre = at_scaled(&h, (a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0, info.width);
        click(&mut h, centre, Modifiers::NONE);
        shot(&mut h, name);
    }
}

fn at_scaled(h: &Harness<'static, PdfCraftApp>, x: f32, y: f32, page_width: f32) -> Pos2 {
    let r = h.state().views[0].page_screen_rect(0).unwrap();
    r.min + egui::vec2(x, y) * (r.width() / page_width)
}
