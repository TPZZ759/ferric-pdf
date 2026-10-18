//! Edit text & images in the real shell (egui_kittest), checked against the engine: the page in
//! edit mode is the document's own render, the open paragraph shows the engine's rewrite in the
//! document's fonts (not an interface font), a click on text edits the text even where page-sized
//! artwork lies under it, a double click selects a word, and typing over it saves exactly what
//! the `text_edit` tool writes for the same change. Synthetic fixtures only.

use egui::{Key, Modifiers, Pos2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_ui_egui::PdfCraftApp;
use pdfcraft_ui_egui::canvas::PageXform;

/// Tests that render pixels take this first, so only one wgpu device compiles shaders at a time
/// (see `tests/fill_sign.rs`).
static GPU: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn gpu() -> std::sync::MutexGuard<'static, ()> {
    GPU.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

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

/// Two paragraphs; each word is its own show operator, as most producers write them.
const TEXT: &str = "BT /F1 18 Tf 40 220 Td (Hello ) Tj (brave ) Tj (world) Tj ET BT /F1 14 Tf 40 120 Td (Second ) Tj (label ) Tj (stays) Tj ET";

/// A 400 × 300 page of non-embedded Helvetica text. With `artwork`, a Form XObject covering the
/// whole page (a tinted panel with boxes, as a scanned form's background is) is drawn first.
fn helvetica_page(artwork: bool) -> Vec<u8> {
    let content = if artwork { format!("q /Fm1 Do Q {TEXT}") } else { TEXT.to_string() };
    let form = "0.93 0.95 1 rg 0 0 400 300 re f 0 G 1 w 30 100 340 40 re S 30 200 340 50 re S";
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [4 0 R] /Count 1 /MediaBox [0 0 400 300] >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F1 3 0 R >> /XObject << /Fm1 6 0 R >> >> >>".to_vec(),
        stream("", content.as_bytes()),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 400 300]", form.as_bytes()),
    ])
}

/// The same text in an embedded TrueType font (Inter, from the repository's interface fonts).
fn embedded_page() -> Vec<u8> {
    use pdfcraft_cos::{Dict, Document, Object, Stream, write_incremental};
    use skrifa::MetadataProvider as _;
    let mut cos = Document::open(std::sync::Arc::new(helvetica_page(false))).unwrap();
    let bytes = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
    let face = skrifa::FontRef::new(bytes).unwrap();
    let metrics = face.metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
    let glyphs = face.glyph_metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
    let units = 1000.0 / f64::from(metrics.units_per_em);
    let program = cos.add(Object::Stream(Stream::flate(Dict::new(), bytes)));
    let mut descriptor = Dict::new();
    descriptor.set(b"Type".to_vec(), Object::name("FontDescriptor"));
    descriptor.set(b"FontName".to_vec(), Object::name("Inter-Regular"));
    descriptor.set(b"Flags".to_vec(), Object::Int(32));
    descriptor.set(b"FontFile2".to_vec(), Object::Ref(program));
    descriptor.set(b"Ascent".to_vec(), Object::Real(f64::from(metrics.ascent) * units));
    descriptor.set(b"Descent".to_vec(), Object::Real(f64::from(metrics.descent) * units));
    let mut font = Dict::new();
    font.set(b"Type".to_vec(), Object::name("Font"));
    font.set(b"Subtype".to_vec(), Object::name("TrueType"));
    font.set(b"BaseFont".to_vec(), Object::name("Inter-Regular"));
    font.set(b"Encoding".to_vec(), Object::name("WinAnsiEncoding"));
    font.set(b"FirstChar".to_vec(), Object::Int(32));
    font.set(b"LastChar".to_vec(), Object::Int(126));
    let widths = (32..=126u8).map(|c| Object::Real(f64::from(glyphs.advance_width(face.charmap().map(char::from(c)).unwrap()).unwrap()) * units));
    font.set(b"Widths".to_vec(), Object::Array(widths.collect()));
    font.set(b"FontDescriptor".to_vec(), Object::Dict(descriptor));
    cos.update_dict(pdfcraft_cos::ObjRef::new(3, 0), |d| *d = font).unwrap();
    write_incremental(&cos, &Default::default()).unwrap()
}

fn open(bytes: Vec<u8>) -> Harness<'static, PdfCraftApp> {
    // Short steps, so a double click (two clicks within 0.3 s) is possible.
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 1000.0)).with_step_dt(0.05).build_eframe(move |_cc| {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        app.open_bytes("doc.pdf", None, bytes).expect("fixture opens");
        app.set_option("zoom", "200").unwrap();
        app
    });
    h.run_steps(4);
    h
}

fn edit_mode(h: &mut Harness<'static, PdfCraftApp>) {
    assert!(h.state_mut().execute("edit.edit_text"));
    settle(h);
}

/// Run until every page raster and editor draft has arrived.
fn settle(h: &mut Harness<'static, PdfCraftApp>) {
    for _ in 0..400 {
        h.run_steps(2);
        if !h.state().render_pending() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    h.run_steps(2);
}

/// The user-space point `p` on screen.
fn screen(h: &Harness<'static, PdfCraftApp>, p: [f64; 2]) -> Pos2 {
    let app = h.state();
    let view = &app.views[0];
    let doc = app.session.get(view.id).unwrap();
    let xf = PageXform { rect: view.page_screen_rect(0).unwrap(), rot: view.rotation, pw: doc.info.pages[0].width, ph: doc.info.pages[0].height };
    xf.user_point(&doc.info, 0, [p[0] as f32, p[1] as f32])
}

/// The middle of word `word` of the line reading `line` (user space).
fn word_point(h: &Harness<'static, PdfCraftApp>, line: &str, word: usize) -> [f64; 2] {
    let app = h.state();
    let lines = app.session.get(app.views[0].id).unwrap().text_lines(0);
    let l = lines.iter().find(|l| l.text.trim() == line).unwrap_or_else(|| panic!("{line:?} in {lines:?}"));
    let w = pdfcraft_engine::word_boxes(l).into_iter().nth(word).unwrap();
    let (xs, ys): (Vec<f64>, Vec<f64>) = w.quad.iter().map(|p| (p[0], p[1])).unzip();
    [xs.iter().sum::<f64>() / xs.len() as f64, ys.iter().sum::<f64>() / ys.len() as f64]
}

fn click(h: &mut Harness<'static, PdfCraftApp>, at: Pos2, modifiers: Modifiers) {
    h.hover_at(at);
    h.run_steps(1);
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers });
        h.run_steps(1);
    }
    h.run_steps(2);
}

fn double_click(h: &mut Harness<'static, PdfCraftApp>, at: Pos2) {
    h.hover_at(at);
    h.run_steps(1);
    for pressed in [true, false, true, false] {
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.run_steps(1);
    }
    h.run_steps(3);
}

/// Whether any widget's label or value contains `s`.
fn shows(h: &Harness<'static, PdfCraftApp>, s: &str) -> bool {
    let has = |t: Option<String>| t.is_some_and(|t| t.contains(s));
    h.query_all(egui_kittest::kittest::by().predicate(move |n| has(n.label()) || has(n.value()))).next().is_some()
}

fn selected_text(h: &Harness<'static, PdfCraftApp>) -> Option<String> {
    let ed = h.state().views[0].line_editor.as_ref()?;
    ed.selection.clone().and_then(|r| ed.text.get(r).map(str::to_owned))
}

fn doc_lines(h: &Harness<'static, PdfCraftApp>) -> Vec<(String, String, u64, [i64; 4])> {
    let app = h.state();
    let lines = app.session.get(app.views[0].id).unwrap().text_lines(0);
    lines.iter().map(|l| (l.text.clone(), l.base_font.clone(), (l.size * 100.0).round() as u64, l.rect.map(|v| (v * 10.0).round() as i64))).collect()
}

/// The fraction of pixels in `r` (screen points) that differ by more than `tolerance` in a channel.
fn differing(a: &image::RgbaImage, b: &image::RgbaImage, r: egui::Rect, ppp: f32, tolerance: u8) -> f64 {
    let (x0, y0, x1, y1) = ((r.left() * ppp) as u32, (r.top() * ppp) as u32, (r.right() * ppp) as u32, (r.bottom() * ppp) as u32);
    let (mut n, mut bad) = (0u64, 0u64);
    for y in y0..y1.min(a.height()).min(b.height()) {
        for x in x0..x1.min(a.width()).min(b.width()) {
            n += 1;
            let (p, q) = (a.get_pixel(x, y).0, b.get_pixel(x, y).0);
            if p.iter().zip(q).take(3).any(|(u, v)| u.abs_diff(v) > tolerance) {
                bad += 1;
            }
        }
    }
    assert!(n > 100, "the compared region is on screen");
    bad as f64 / n as f64
}

/// A user-space box on screen, shrunk by `inset` points on each side.
fn screen_box(h: &Harness<'static, PdfCraftApp>, r: [f64; 4], inset: f32) -> egui::Rect {
    egui::Rect::from_two_pos(screen(h, [r[0], r[1]]), screen(h, [r[2], r[3]])).shrink(inset)
}

#[test]
fn typing_over_a_word_shows_and_saves_the_engines_rewrite_in_the_documents_own_font() {
    let _gpu = gpu();
    for (name, bytes) in [("helvetica", helvetica_page(false)), ("embedded", embedded_page())] {
        let mut h = open(bytes.clone());
        edit_mode(&mut h);
        let before_fonts: Vec<String> = doc_lines(&h).into_iter().map(|l| l.1).collect();
        // A double click on "brave" opens the paragraph with the word selected.
        let at = screen(&h, word_point(&h, "Hello brave world", 1));
        double_click(&mut h, at);
        settle(&mut h);
        assert_eq!(selected_text(&h).as_deref(), Some("brave"), "{name}: a double click selects the word");
        let status = h.state().views[0].editor_draft().unwrap();
        assert!(status.drafting && status.mapped, "{name}: the editor places characters where the renderer drew them: {status:?}");
        // The editor paints no glyphs of its own: the page shows the document's lettering.
        let painted_text = h.output().shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains("brave") && t.galley.rows.iter().any(|r| !r.row.visuals.glyph_vertex_range.is_empty()))
        });
        assert!(!painted_text, "{name}: no interface-font glyphs over the page");
        // Typing replaces the selection; the engine's rewrite is drawn in place.
        h.event(egui::Event::Text("great".into()));
        settle(&mut h);
        let status = h.state().views[0].editor_draft().unwrap();
        assert_eq!(h.state().views[0].line_editor.as_ref().unwrap().text, "Hello great world");
        assert!(status.current && status.substitutes.is_empty() && status.failed.is_none(), "{name}: {status:?}");
        // Pixels of the paragraph while typing, then after applying: the same picture.
        h.hover_at(screen(&h, [380.0, 20.0]));
        settle(&mut h);
        let typing = h.render().unwrap();
        h.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
        settle(&mut h);
        assert!(h.state().views[0].line_editor.is_none(), "{name}: applied");
        let applied = h.render().unwrap();
        if let Ok(dir) = std::env::var("PDFCRAFT_FIDELITY_SHOTS") {
            typing.save(format!("{dir}/{name}-typing.png")).unwrap();
            applied.save(format!("{dir}/{name}-applied.png")).unwrap();
        }
        let ppp = h.ctx.pixels_per_point();
        // Inside the paragraph as written (the editor's frame lies just outside it).
        let written = h.state().session.get(h.state().views[0].id).unwrap().text_blocks(0)[0].rect;
        let region = screen_box(&h, written, 1.0);
        let frac = differing(&typing, &applied, region, ppp, 48);
        assert!(frac < 0.02, "{name}: the preview is the committed result ({:.2}% of pixels differ)", frac * 100.0);
        // Saved: the same file the `text_edit` tool writes for the same change.
        let id = h.state().views[0].id;
        let saved = h.state_mut().session.save_bytes(id).unwrap();
        let mut reference = pdfcraft_engine::Session::new();
        let rid = reference.open("doc.pdf", None, std::sync::Arc::new(bytes), None).unwrap();
        let text = reference.get(rid).unwrap().text_blocks(0)[0].text.replace("brave", "great");
        reference.apply(rid, pdfcraft_engine::Edit::EditTextBlock { page: 0, block: 0, text, style: Default::default() }).unwrap();
        let mut check = pdfcraft_engine::Session::new();
        let sid = check.open("saved.pdf", None, saved, None).unwrap();
        assert_eq!(
            check.get(sid).unwrap().text_lines(0),
            reference.get(rid).unwrap().text_lines(0),
            "{name}: same text, fonts and places as text_edit"
        );
        let after_fonts: Vec<String> = doc_lines(&h).into_iter().map(|l| l.1).collect();
        assert_eq!(before_fonts, after_fonts, "{name}: no generic font was substituted");
    }
}

#[test]
fn edit_mode_shows_the_normal_render_outside_the_open_editor() {
    let _gpu = gpu();
    let mut h = open(embedded_page());
    settle(&mut h);
    let other = h.state().session.get(h.state().views[0].id).unwrap().text_blocks(0)[1].rect;
    let region = screen_box(&h, other, 3.0);
    let normal = h.render().unwrap();
    edit_mode(&mut h);
    let at = screen(&h, word_point(&h, "Hello brave world", 2));
    click(&mut h, at, Modifiers::NONE);
    h.event(egui::Event::Text("!".into()));
    settle(&mut h);
    assert!(h.state().views[0].editor_draft().is_some_and(|s| s.current));
    let editing = h.render().unwrap();
    let ppp = h.ctx.pixels_per_point();
    // Inside another paragraph's box (its faint outline excluded) nothing changes.
    let frac = differing(&normal, &editing, region, ppp, 8);
    assert!(frac < 0.005, "the page keeps its own render in edit mode ({:.2}% differ)", frac * 100.0);
}

#[test]
fn a_click_on_text_over_page_artwork_edits_the_text_and_never_moves_the_artwork() {
    let mut h = open(helvetica_page(true));
    edit_mode(&mut h);
    let bytes = h.state().session.get(h.state().views[0].id).unwrap().bytes.clone();
    // A click on a word opens its paragraph, with the caret there.
    let at = screen(&h, word_point(&h, "Second label stays", 1));
    click(&mut h, at, Modifiers::NONE);
    settle(&mut h);
    let ed = h.state().views[0].line_editor.clone().expect("the click opens the text");
    assert_eq!(ed.text, "Second label stays");
    assert!(h.state().views[0].image_selection.is_none());
    h.key_press(Key::Escape);
    h.run_steps(2);
    // A click, and then a drag, between the paragraphs (on the page-sized artwork only) neither
    // selects the artwork nor moves it.
    let gap = screen(&h, [200.0, 170.0]);
    click(&mut h, gap, Modifiers::NONE);
    assert!(h.state().views[0].image_selection.is_none(), "page artwork isn't picked by a plain click");
    h.hover_at(gap);
    h.run_steps(1);
    h.drag_at(gap);
    for k in 1..=5 {
        h.hover_at(gap + egui::vec2(6.0 * k as f32, 6.0 * k as f32));
        h.run_steps(1);
    }
    h.drop_at(gap + egui::vec2(30.0, 30.0));
    settle(&mut h);
    let doc = h.state().session.get(h.state().views[0].id).unwrap();
    assert_eq!(doc.bytes, bytes, "the document is unchanged");
    assert!(!doc.dirty);
    h.get_by_label("Alt-click selects artwork that covers the whole page.");
    // Alt-click selects it on purpose.
    click(&mut h, gap, Modifiers::ALT);
    assert!(h.state().views[0].image_selection.is_some(), "Alt-click selects the page artwork");
}

#[test]
fn the_format_panel_names_the_paragraphs_own_font_and_changes_nothing_unasked() {
    let mut h = open(embedded_page());
    edit_mode(&mut h);
    let at = screen(&h, word_point(&h, "Hello brave world", 0));
    click(&mut h, at, Modifiers::NONE);
    settle(&mut h);
    assert!(shows(&h, "Inter-Regular"), "the family list names the paragraph's own font");
    assert!(shows(&h, "18 pt"), "and its size");
    let ed = h.state().views[0].line_editor.clone().unwrap();
    assert_eq!(ed.style(), pdfcraft_engine::BlockStyle::default(), "no formatting is sent unless the user changes it");
}
