use std::path::{Path, PathBuf};

use pdfcraft_cos::{Dict, Document, Object};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::TableProvider;
use skrifa::{FontRef, GlyphId, MetadataProvider};

use super::*;
use crate::faces::{Face, Source};
use crate::pdf::Metrics;

fn asset(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts").join(name)
}

fn inter() -> Face {
    Face::from_file(&asset("Inter-Regular.ttf"), "Inter", Source::Installed).unwrap()
}

/// Records an outline as (op, points) in font units.
#[derive(Default)]
struct Rec(Vec<(char, Vec<(f32, f32)>)>);

impl OutlinePen for Rec {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.push(('m', vec![(x, y)]));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.push(('l', vec![(x, y)]));
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.0.push(('q', vec![(cx, cy), (x, y)]));
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.0.push(('c', vec![(a, b), (c, d), (x, y)]));
    }
    fn close(&mut self) {
        self.0.push(('h', vec![]));
    }
}

fn outline(font: &FontRef, gid: GlyphId, loc: LocationRef) -> Rec {
    let mut rec = Rec::default();
    if let Some(g) = font.outline_glyphs().get(gid) {
        g.draw(DrawSettings::unhinted(Size::unscaled(), loc), &mut rec).unwrap();
    }
    rec
}

/// The glyph code `code` selects through the program's one (3,0) cmap subtable, as a PDF viewer
/// reads a symbolic TrueType font.
fn glyph_of(font: &FontRef, code: u32) -> GlyphId {
    let cmap = font.cmap().unwrap();
    let records = cmap.encoding_records();
    assert_eq!(records.len(), 1, "exactly one cmap subtable (PDF/A-1)");
    let record = &records[0];
    assert_eq!((record.platform_id() as u16, record.encoding_id()), (3, 0));
    record.subtable(cmap.offset_data()).unwrap().map_codepoint(0xF000 + code).unwrap()
}

fn plans<'a>(face: &'a Face, text: &str) -> Vec<SubsetGlyph<'a>> {
    text.chars()
        .map(|c| match face.plan(c) {
            Some(p) => SubsetGlyph::planned(p),
            None => SubsetGlyph::empty(0.25),
        })
        .collect()
}

#[test]
fn a_copied_subset_keeps_the_used_outlines_advances_and_hinting_exactly() {
    let face = inter();
    let source_bytes = std::fs::read(asset("Inter-Regular.ttf")).unwrap();
    let source = FontRef::new(&source_bytes).unwrap();
    // é and Å are composite glyphs in Inter: their components come along, renumbered.
    let text = "Aé€Åfi1";
    let glyphs = plans(&face, text);
    let s = subset(&glyphs).unwrap();
    assert!(s.hinted, "fpgm/prep/cvt are copied");
    assert_eq!(s.upem, 2048);
    let font = FontRef::new(&s.program).unwrap();
    for tag in [b"fpgm", b"prep", b"cvt "] {
        assert_eq!(font.table_data(Tag::new(tag)).unwrap().as_bytes(), source.table_data(Tag::new(tag)).unwrap().as_bytes());
    }
    assert!(font.table_data(Tag::new(b"name")).is_none() && font.table_data(Tag::new(b"GSUB")).is_none(), "only what a PDF needs");
    let count = font.maxp().unwrap().num_glyphs();
    assert!(usize::from(count) > text.chars().count() + 1, "components follow the codes: {count}");
    let (sm, m) = (source.glyph_metrics(Size::unscaled(), LocationRef::default()), font.glyph_metrics(Size::unscaled(), LocationRef::default()));
    for (i, c) in text.chars().enumerate() {
        let code = i as u32 + 1;
        let gid = glyph_of(&font, code);
        assert_eq!(gid.to_u32(), code, "code k is glyph k");
        let src = source.charmap().map(c).unwrap();
        assert_eq!(outline(&font, gid, LocationRef::default()).0, outline(&source, src, LocationRef::default()).0, "{c}");
        assert_eq!(m.advance_width(gid), sm.advance_width(src), "{c}");
        assert_eq!(f64::from(s.advances[i]), f64::from(sm.advance_width(src).unwrap()));
        // Hinted outlines come out the same too (the instructions run on the copied glyphs).
        let hinting = skrifa::outline::HintingInstance::new(
            &font.outline_glyphs(),
            Size::new(11.0),
            LocationRef::default(),
            skrifa::outline::HintingOptions::default(),
        )
        .unwrap();
        let source_hinting = skrifa::outline::HintingInstance::new(
            &source.outline_glyphs(),
            Size::new(11.0),
            LocationRef::default(),
            skrifa::outline::HintingOptions::default(),
        )
        .unwrap();
        let (mut a, mut b) = (Rec::default(), Rec::default());
        font.outline_glyphs().get(gid).unwrap().draw(&hinting, &mut a).unwrap();
        source.outline_glyphs().get(src).unwrap().draw(&source_hinting, &mut b).unwrap();
        assert_eq!(a.0, b.0, "hinted {c}");
    }
    // It is far smaller than the font it came from.
    assert!(s.program.len() < source_bytes.len() / 10, "{} bytes", s.program.len());
    // The checksum adjustment makes the whole file sum to the magic number.
    assert_eq!(checksum(&s.program), 0xB1B0_AFBA);
}

#[test]
fn fitted_and_sheared_glyphs_are_drawn_with_their_transform_and_target_advance() {
    let face = inter().as_look_alike();
    let source_bytes = std::fs::read(asset("Inter-Regular.ttf")).unwrap();
    let source = FontRef::new(&source_bytes).unwrap();
    let upem = 2048.0;
    let own = face.advance('o').unwrap();
    let target = own * 1.1;
    let plan = face.plan_fitted('o', target).unwrap();
    assert!((plan.sx - 1.1).abs() < 1e-9);
    let s = subset(&[SubsetGlyph::planned(plan), SubsetGlyph::empty(0.25)]).unwrap();
    assert!(!s.hinted);
    assert_eq!(s.upem, DRAWN_UPEM);
    assert_eq!(s.advances, vec![(target * 2000.0).round() as u16, 500]);
    let font = FontRef::new(&s.program).unwrap();
    assert_eq!(checksum(&s.program), 0xB1B0_AFBA);
    // Every point is the source's, scaled by 1.1 in x and to 2000 units, within rounding.
    let ours = outline(&font, glyph_of(&font, 1), LocationRef::default());
    let src = outline(&source, source.charmap().map('o').unwrap(), LocationRef::default());
    let points = |r: &Rec| r.0.iter().flat_map(|(_, p)| p.clone()).collect::<Vec<_>>();
    let k = 2000.0 / upem;
    let expected: Vec<(f64, f64)> = points(&src).iter().map(|(x, y)| (f64::from(*x) * k * 1.1, f64::from(*y) * k)).collect();
    let got = points(&ours);
    // The closing point may be implicit in ours.
    assert!(got.len() + 2 >= expected.len() && got.len() <= expected.len(), "{} vs {}", got.len(), expected.len());
    for (g, e) in got.iter().zip(&expected) {
        assert!((f64::from(g.0) - e.0).abs() <= 0.51 && (f64::from(g.1) - e.1).abs() <= 0.51, "{g:?} vs {e:?}");
    }
    // The empty space glyph has no outline.
    assert!(outline(&font, glyph_of(&font, 2), LocationRef::default()).0.is_empty());
    // A sheared face slants every point by its height, and its descriptor gets the angle.
    let sheared = inter().with_skew(0.2);
    let plan = sheared.plan('l').unwrap();
    let s = subset(&[SubsetGlyph::planned(plan)]).unwrap();
    assert!((s.italic_angle - -(0.2f64.atan().to_degrees())).abs() < 1e-9, "{}", s.italic_angle);
    let font = FontRef::new(&s.program).unwrap();
    let ours = points(&outline(&font, glyph_of(&font, 1), LocationRef::default()));
    let src = points(&outline(&source, source.charmap().map('l').unwrap(), LocationRef::default()));
    for (g, e) in ours.iter().zip(&src) {
        let (x, y) = (f64::from(e.0) * k, f64::from(e.1) * k);
        assert!((f64::from(g.0) - (x + 0.2 * y)).abs() <= 0.51 && (f64::from(g.1) - y).abs() <= 0.51, "{g:?} vs {e:?}");
    }
}

#[test]
fn a_variable_face_is_embedded_at_its_instance() {
    let dancing = Face::from_file(&asset("DancingScript.ttf"), "Dancing Script", Source::LookAlike).unwrap();
    let bytes = std::fs::read(asset("DancingScript.ttf")).unwrap();
    let source = FontRef::new(&bytes).unwrap();
    let bold = dancing.clone().with_axes(vec![("wght", 700.0)]);
    let regular = subset(&plans(&dancing, "ab")).unwrap();
    let heavy = subset(&plans(&bold, "ab")).unwrap();
    // The default instance is copied; another weight is drawn at that weight.
    assert_eq!(regular.upem, source.head().unwrap().units_per_em());
    assert_eq!(heavy.upem, DRAWN_UPEM);
    let loc = source.axes().location([("wght", 700.0)]);
    let font = FontRef::new(&heavy.program).unwrap();
    assert!(font.table_data(Tag::new(b"fvar")).is_none() && font.table_data(Tag::new(b"gvar")).is_none(), "a static instance");
    let k = 2000.0 / f64::from(source.head().unwrap().units_per_em());
    for (i, c) in "ab".chars().enumerate() {
        let src = outline(&source, source.charmap().map(c).unwrap(), LocationRef::from(&loc));
        let def = outline(&source, source.charmap().map(c).unwrap(), LocationRef::default());
        let ours = outline(&font, glyph_of(&font, i as u32 + 1), LocationRef::default());
        assert_ne!(src.0, def.0, "the instance differs from the default");
        let first = |r: &Rec| r.0.first().map(|(_, p)| p[0]).unwrap();
        let (a, b) = (first(&ours), first(&src));
        assert!((f64::from(a.0) - f64::from(b.0) * k).abs() <= 0.51 && (f64::from(a.1) - f64::from(b.1) * k).abs() <= 0.51, "{c}: {a:?} vs {b:?}");
        let adv = source.glyph_metrics(Size::unscaled(), LocationRef::from(&loc)).advance_width(source.charmap().map(c).unwrap()).unwrap();
        assert!((f64::from(heavy.advances[i]) - f64::from(adv) * k).abs() <= 0.5, "{c}");
    }
}

/// Inter with its OS/2 fsType set to `fs_type`, written to a file of its own.
fn inter_with_fs_type(fs_type: u16) -> PathBuf {
    let mut bytes = std::fs::read(asset("Inter-Regular.ttf")).unwrap();
    let os2 = {
        let font = FontRef::new(&bytes).unwrap();
        let data = font.table_data(Tag::new(b"OS/2")).unwrap().as_bytes();
        data.as_ptr() as usize - bytes.as_ptr() as usize
    };
    bytes[os2 + 8..os2 + 10].copy_from_slice(&fs_type.to_be_bytes());
    let path = std::env::temp_dir().join(format!("pdfcraft-subset-fstype-{fs_type:04x}-{}.ttf", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn installed_fonts_are_embedded_only_when_their_fs_type_allows_a_subset() {
    for (fs_type, allowed) in [
        (0x0000, true),  // installable
        (0x0008, true),  // editable
        (0x000C, true),  // legacy: editable and preview & print, the least restrictive wins
        (0x0002, false), // restricted
        (0x0004, false), // preview & print: the edited document stays editable
        (0x0100, false), // no subsetting
        (0x0200, false), // bitmap only
        (0x0208, false),
    ] {
        assert_eq!(crate::faces::subset_embedding_allowed(fs_type), allowed, "{fs_type:#06x}");
        let path = inter_with_fs_type(fs_type);
        let installed = Face::from_file(&path, "Inter", Source::Installed).unwrap();
        let result = subset(&plans(&installed, "Ab"));
        if allowed {
            assert!(result.is_ok(), "{fs_type:#06x}");
        } else {
            assert_eq!(result.unwrap_err(), SubsetError::NotPermitted("Inter".into()), "{fs_type:#06x}");
        }
        // An openly licensed look-alike's licence allows embedding whatever its fsType says.
        let alike = Face::from_file(&path, "Inter", Source::LookAlike).unwrap();
        assert!(subset(&plans(&alike, "Ab")).is_ok(), "{fs_type:#06x}");
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn the_pdf_font_has_widths_that_agree_with_the_program_and_copies_as_its_text() {
    let face = inter();
    let text = "Hé €";
    let glyphs = plans(&face, text);
    let s = subset(&glyphs).unwrap();
    let mut doc = Document::new_empty();
    let mut fonts = Dict::new();
    fonts.set(b"PCEdGlyphs".to_vec(), Object::Null);
    let texts: Vec<String> = text.chars().map(String::from).collect();
    let (name, widths) = embed_simple(&mut doc, &mut fonts, "PCEdGlyphs", &texts, &s).unwrap();
    assert_eq!(name, "PCEdGlyphs1", "a free resource name");
    let font = doc.dict(fonts.get(name.as_bytes()).unwrap()).unwrap();
    assert_eq!(font.name(b"Subtype"), Some(&b"TrueType"[..]));
    assert!(font.get(b"Encoding").is_none(), "symbolic: no /Encoding (PDF/A)");
    let base = String::from_utf8(font.name(b"BaseFont").unwrap().to_vec()).unwrap();
    assert!(base.len() > 7 && base.as_bytes()[6] == b'+' && base[..6].chars().all(|c| c.is_ascii_uppercase()), "{base}");
    assert!(base.ends_with("Inter-Regular"), "{base}");
    let m = Metrics::from_dict(&doc, &font);
    let codes = m.encode(text).unwrap();
    assert_eq!(codes, vec![1, 2, 3, 4]);
    assert_eq!(m.decode(&codes), text);
    let program = crate::pdf::embedded_sfnt(&doc, &font).unwrap();
    assert_eq!(program, s.program);
    let sfnt = FontRef::new(&program).unwrap();
    let hm = sfnt.glyph_metrics(Size::unscaled(), LocationRef::default());
    for (i, w) in widths.iter().enumerate() {
        let code = i as u32 + 1;
        let from_program = f64::from(hm.advance_width(glyph_of(&sfnt, code)).unwrap()) / f64::from(s.upem);
        assert!((m.width(code) - from_program).abs() < 1e-6, "code {code}: {} vs {from_program}", m.width(code));
        assert!((w - from_program).abs() < 1e-6);
    }
}

#[test]
fn cubic_curves_become_quadratics_within_a_tenth_of_a_unit() {
    let (p0, p1, p2, p3) = ((0.0, 0.0), (0.0, 1500.0), (1800.0, 1500.0), (1800.0, 0.0));
    let quads = cubic_to_quads(p0, p1, p2, p3);
    assert!(quads.len() > 1 && quads.len() <= 16);
    let cubic = |t: f64| {
        let u = 1.0 - t;
        (3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0, 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1)
    };
    let n = quads.len();
    let mut start = p0;
    for (i, (c, end)) in quads.iter().enumerate() {
        for s in 1..10 {
            let t = s as f64 / 10.0;
            let u = 1.0 - t;
            let q = (u * u * start.0 + 2.0 * u * t * c.0 + t * t * end.0, u * u * start.1 + 2.0 * u * t * c.1 + t * t * end.1);
            let e = cubic((i as f64 + t) / n as f64);
            assert!(((q.0 - e.0).powi(2) + (q.1 - e.1).powi(2)).sqrt() < 0.1, "{q:?} vs {e:?}");
        }
        start = *end;
    }
    // A straight cubic is one piece; a degenerate one never panics.
    assert_eq!(cubic_to_quads((0.0, 0.0), (1.0, 1.0), (2.0, 2.0), (3.0, 3.0)).len(), 1);
    assert_eq!(cubic_to_quads((0.0, 0.0), (f64::NAN, 1.0), (2.0, 2.0), (3.0, 3.0)).len(), 1);
}

#[test]
fn bad_input_is_an_error_not_a_panic() {
    assert!(matches!(subset(&[]), Err(SubsetError::Unsupported(_))));
    let face = inter();
    let p = face.plan('A').unwrap();
    assert!(subset(&vec![SubsetGlyph::planned(p); MAX_CODES + 1]).is_err());
    assert!(subset(&[SubsetGlyph { plan: Some(p), advance: f64::NAN, contours: None }]).is_err());
    // Only spaces no face maps: a program of empty glyphs.
    let spaces = subset(&[SubsetGlyph::empty(0.25)]).unwrap();
    assert_eq!(spaces.advances, vec![500]);
    // A composite glyph whose records run past its end is refused.
    let mut broken = vec![0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0x00, 0x20, 0x00, 0x05];
    assert!(remap_components(&mut broken, |_| Some(1)).is_none());
    assert!(encode_simple(&[vec![(70_000, 0, true)]]).is_none());
    let mut doc = Document::new_empty();
    assert!(embed_simple(&mut doc, &mut Dict::new(), "X", &["a".into(), "b".into()], &spaces).is_err());
}

/// Every glyph of the subset's codes draws what `text` shows in `source`, as it does there.
fn assert_draws(font: &FontRef, source: &FontRef, text: &str, from_code: u32) {
    for (i, c) in text.chars().enumerate() {
        let code = from_code + i as u32;
        let gid = glyph_of(font, code);
        assert_eq!(gid.to_u32(), code, "code k is glyph k");
        let src = source.charmap().map(c).unwrap();
        assert_eq!(outline(font, gid, LocationRef::default()).0, outline(source, src, LocationRef::default()).0, "{c}");
        let (m, sm) = (font.glyph_metrics(Size::unscaled(), LocationRef::default()), source.glyph_metrics(Size::unscaled(), LocationRef::default()));
        assert_eq!(m.advance_width(gid), sm.advance_width(src), "{c}");
    }
}

#[test]
fn an_extended_subset_keeps_its_codes_glyphs_and_hinting_and_moves_components_aside() {
    let face = inter();
    let source_bytes = std::fs::read(asset("Inter-Regular.ttf")).unwrap();
    let source = FontRef::new(&source_bytes).unwrap();
    // é is a composite: its components follow the codes, and must move when codes are added.
    let first = subset(&plans(&face, "Aé")).unwrap();
    let existing = Existing::parse(&first.program, 2).unwrap();
    assert!(existing.hinted() && existing.key() == first.key && existing.codes() == 2 && existing.upem() == 2048);
    assert_eq!(existing.room(), MAX_CODES - 2);
    let first_count = FontRef::new(&first.program).unwrap().maxp().unwrap().num_glyphs();
    assert!(usize::from(first_count) > 3, "a composite has components");
    let next = extend(&existing, &Style::of(&face), &plans(&face, "bÅ€")).unwrap();
    assert_eq!(next.advances.len(), 5);
    assert_eq!(&next.advances[..2], &first.advances[..]);
    assert!(next.hinted && next.upem == 2048 && next.key == first.key);
    let font = FontRef::new(&next.program).unwrap();
    assert_draws(&font, &source, "AébÅ€", 1);
    for tag in [b"fpgm", b"prep", b"cvt "] {
        assert_eq!(font.table_data(Tag::new(tag)).unwrap().as_bytes(), source.table_data(Tag::new(tag)).unwrap().as_bytes());
    }
    assert_eq!(checksum(&next.program), 0xB1B0_AFBA);
    // Extended once more from the extension.
    let again = extend(&Existing::parse(&next.program, 5).unwrap(), &Style::of(&face), &plans(&face, "ñ ")).unwrap();
    let font = FontRef::new(&again.program).unwrap();
    assert_draws(&font, &source, "AébÅ€ñ", 1);
    assert_eq!(again.advances.len(), 7);
    assert!(outline(&font, glyph_of(&font, 7), LocationRef::default()).0.is_empty(), "the space has no outline");
    // Hinted outlines of the old glyphs come out as the source's.
    let hinting = |f: &FontRef| {
        skrifa::outline::HintingInstance::new(
            &f.outline_glyphs(),
            Size::new(12.0),
            LocationRef::default(),
            skrifa::outline::HintingOptions::default(),
        )
        .unwrap()
    };
    let (mut a, mut b) = (Rec::default(), Rec::default());
    font.outline_glyphs().get(glyph_of(&font, 2)).unwrap().draw(&hinting(&font), &mut a).unwrap();
    source.outline_glyphs().get(source.charmap().map('é').unwrap()).unwrap().draw(&hinting(&source), &mut b).unwrap();
    assert_eq!(a.0, b.0);
}

#[test]
fn a_copied_subset_takes_fitted_glyphs_drawn_at_its_own_resolution() {
    let face = inter().as_look_alike();
    let source_bytes = std::fs::read(asset("Inter-Regular.ttf")).unwrap();
    let source = FontRef::new(&source_bytes).unwrap();
    let first = subset(&plans(&face, "ab")).unwrap();
    assert!(first.hinted);
    let target = face.advance('o').unwrap() * 1.1;
    let fitted = face.plan_fitted('o', target).unwrap();
    let next = extend(
        &Existing::parse(&first.program, 2).unwrap(),
        &Style::of(&face),
        &[SubsetGlyph::planned(fitted), SubsetGlyph::planned(face.plan('c').unwrap())],
    )
    .unwrap();
    assert!(next.hinted, "the old glyphs keep their instructions");
    assert_eq!(next.upem, 2048);
    assert_eq!(next.advances[2], (target * 2048.0).round() as u16);
    let font = FontRef::new(&next.program).unwrap();
    assert_draws(&font, &source, "ab", 1);
    assert_draws(&font, &source, "c", 4);
    // Code 3 is the source's o scaled by 1.1 in x.
    let ours = outline(&font, glyph_of(&font, 3), LocationRef::default());
    let src = outline(&source, source.charmap().map('o').unwrap(), LocationRef::default());
    let (a, b) = (ours.0.first().unwrap().1[0], src.0.first().unwrap().1[0]);
    assert!((f64::from(a.0) - f64::from(b.0) * 1.1).abs() <= 0.51 && (a.1 - b.1).abs() <= 0.51, "{a:?} vs {b:?}");
    // A drawn program takes copied-looking glyphs as drawn ones.
    let drawn = subset(&[SubsetGlyph::planned(fitted)]).unwrap();
    assert!(!drawn.hinted);
    let more = extend(&Existing::parse(&drawn.program, 1).unwrap(), &Style::of(&face), &plans(&face, "c")).unwrap();
    assert!(!more.hinted && more.upem == DRAWN_UPEM);
    let font = FontRef::new(&more.program).unwrap();
    let k = 2000.0 / 2048.0;
    let ours = outline(&font, glyph_of(&font, 2), LocationRef::default());
    let src = outline(&source, source.charmap().map('c').unwrap(), LocationRef::default());
    let (a, b) = (ours.0.first().unwrap().1[0], src.0.first().unwrap().1[0]);
    assert!((f64::from(a.0) - f64::from(b.0) * k).abs() <= 0.51, "{a:?} vs {b:?}");
}

#[test]
fn only_a_subset_of_the_same_design_is_extended() {
    let face = inter();
    let first = subset(&plans(&face, "ab")).unwrap();
    let existing = Existing::parse(&first.program, 2).unwrap();
    // Another instance, another shear, another source: each is another design.
    let sheared = face.clone().with_skew(0.2);
    let alike = face.clone().as_look_alike();
    for other in [&sheared, &alike] {
        assert_ne!(style_key(&Style::of(other)), existing.key());
        assert!(extend(&existing, &Style::of(other), &plans(other, "c")).is_err());
    }
    // A variable font's other weight (its default instance is another design).
    let dancing = Face::from_file(&asset("DancingScript.ttf"), "Dancing Script", Source::LookAlike).unwrap();
    let bold = dancing.clone().with_axes(vec![("wght", 700.0)]);
    let regular = subset(&plans(&dancing, "ab")).unwrap();
    assert_ne!(style_key(&Style::of(&bold)), regular.key);
    assert!(extend(&Existing::parse(&regular.program, 2).unwrap(), &Style::of(&bold), &plans(&bold, "c")).is_err());
    // Not a program of ours: no mark.
    let plain = std::fs::read(asset("Inter-Regular.ttf")).unwrap();
    assert!(Existing::parse(&plain, 2).is_none());
    assert!(Existing::parse(&first.program, 0).is_none());
    assert!(Existing::parse(&first.program, 500).is_none());
    assert!(Existing::parse(&first.program[..first.program.len() / 2], 2).is_none());
    // The codes must fit one simple font.
    let many: Vec<SubsetGlyph> = std::iter::repeat_n(SubsetGlyph::planned(face.plan('c').unwrap()), MAX_CODES - 1).collect();
    assert!(extend(&existing, &Style::of(&face), &many).is_err());
    let fits: Vec<SubsetGlyph> = std::iter::repeat_n(SubsetGlyph::planned(face.plan('c').unwrap()), MAX_CODES - 2).collect();
    assert_eq!(extend(&existing, &Style::of(&face), &fits).unwrap().advances.len(), MAX_CODES);
    assert!(extend(&existing, &Style::of(&face), &[]).is_err());
}

/// The first `n` characters of Inter above the ASCII controls that it has a glyph for.
fn many_chars(face: &Face, n: usize) -> String {
    (0x21u32..0x3000).filter_map(char::from_u32).filter(|c| face.plan(*c).is_some()).take(n).collect()
}

#[test]
fn more_than_a_simple_font_holds_becomes_a_cid_font_with_identity_h() {
    let face = inter();
    let source_bytes = std::fs::read(asset("Inter-Regular.ttf")).unwrap();
    let source = FontRef::new(&source_bytes).unwrap();
    let text = many_chars(&face, 600);
    assert_eq!(text.chars().count(), 600);
    assert!(subset(&plans(&face, &text)).is_err(), "a simple font holds {MAX_CODES}");
    let s = subset_as(&Style::of(&face), Layout::Cid, &plans(&face, &text)).unwrap();
    assert_eq!(s.layout, Layout::Cid);
    assert_eq!(s.advances.len(), 600);
    let font = FontRef::new(&s.program).unwrap();
    assert!(font.table_data(Tag::new(b"cmap")).is_none(), "a CID font is addressed by glyph id");
    let (m, sm) = (font.glyph_metrics(Size::unscaled(), LocationRef::default()), source.glyph_metrics(Size::unscaled(), LocationRef::default()));
    for (i, c) in text.chars().enumerate() {
        let gid = GlyphId::new(i as u32 + 1);
        let src = source.charmap().map(c).unwrap();
        assert_eq!(outline(&font, gid, LocationRef::default()).0, outline(&source, src, LocationRef::default()).0, "{c}");
        assert_eq!(m.advance_width(gid), sm.advance_width(src), "{c}");
    }
    // The wrapper: Type 0 + CIDFontType2 + Identity-H, two-byte codes, widths and text that agree.
    let mut doc = Document::new_empty();
    let texts: Vec<String> = text.chars().map(String::from).collect();
    let (font_ref, widths) = embed_cid(&mut doc, &texts, &s).unwrap();
    let dict = doc.dict(&Object::Ref(font_ref)).unwrap();
    assert_eq!(dict.name(b"Subtype"), Some(&b"Type0"[..]));
    assert_eq!(dict.name(b"Encoding"), Some(&b"Identity-H"[..]));
    assert_eq!(audit(&doc, &dict), Vec::<String>::new());
    let m = Metrics::from_dict(&doc, &dict);
    let probe: String = text.chars().skip(250).take(20).collect();
    let bytes = m.encode(&probe).unwrap();
    assert_eq!(bytes.len(), 40, "two bytes per code");
    assert_eq!(m.decode(&bytes), probe);
    assert!((m.width(251) - widths[250]).abs() < 1e-9 && widths[250] > 0.0);
    assert!(embed_cid(&mut doc, &texts[..10], &s).is_err(), "texts and glyphs must agree");
    assert!(embed_simple(&mut doc, &mut Dict::new(), "X", &texts, &s).is_err());
}

#[test]
fn growing_a_font_in_place_keeps_its_objects_codes_and_widths() {
    let face = inter();
    let first = subset(&plans(&face, "Hé")).unwrap();
    let mut doc = Document::new_empty();
    let mut fonts = Dict::new();
    let (name, widths) = embed_simple(&mut doc, &mut fonts, "PCEdGlyphs", &["H".into(), "é".into()], &first).unwrap();
    let font_ref = fonts.get(name.as_bytes()).unwrap().as_ref().unwrap();
    let before = doc.dict(&Object::Ref(font_ref)).unwrap();
    let opened = open_embedded(&doc, font_ref).unwrap();
    assert_eq!(opened.texts, vec!["H".to_string(), "é".to_string()]);
    assert_eq!(opened.existing.codes(), 2);
    let next = extend(&opened.existing, &Style::of(&face), &plans(&face, "i€")).unwrap();
    let texts: Vec<String> = ["H", "é", "i", "€"].iter().map(|s| s.to_string()).collect();
    let grown = update_simple(&mut doc, font_ref, &texts, &next).unwrap();
    assert_eq!(&grown[..2], &widths[..]);
    // The same objects, rewritten: the descriptor and program keep their numbers.
    let after = doc.dict(&Object::Ref(font_ref)).unwrap();
    assert_eq!(after.get(b"FontDescriptor"), before.get(b"FontDescriptor"));
    assert_eq!(after.get(b"ToUnicode"), before.get(b"ToUnicode"));
    assert_eq!(after.name(b"BaseFont"), before.name(b"BaseFont"));
    assert_eq!(after.int(b"LastChar"), Some(4));
    assert_eq!(audit(&doc, &after), Vec::<String>::new());
    let m = Metrics::from_dict(&doc, &after);
    assert_eq!(m.encode("Hi€é").unwrap(), vec![1, 3, 4, 2]);
    assert_eq!(m.decode(&[1, 2, 3, 4]), "Héi€");
    // Opening it again sees four codes; the program is the extension.
    let reopened = open_embedded(&doc, font_ref).unwrap();
    assert_eq!((reopened.existing.codes(), reopened.texts.len()), (4, 4));
    assert_eq!(crate::pdf::embedded_sfnt(&doc, &after).unwrap(), next.program);
    // A refused update changes nothing.
    let snapshot = doc.dict(&Object::Ref(font_ref)).unwrap();
    assert!(update_simple(&mut doc, font_ref, &texts[..2], &next).is_err());
    assert_eq!(doc.dict(&Object::Ref(font_ref)).unwrap(), snapshot);
    // Fonts that are not ours are not opened.
    let mut other = Dict::new();
    other.set(b"Subtype".to_vec(), Object::name("TrueType"));
    let other = doc.add(Object::Dict(other));
    assert!(open_embedded(&doc, other).is_none());
}

#[test]
fn the_audit_names_what_a_pdf_a_checker_would_object_to() {
    let face = inter();
    let s = subset(&plans(&face, "Hé")).unwrap();
    let mut doc = Document::new_empty();
    let mut fonts = Dict::new();
    let (name, _) = embed_simple(&mut doc, &mut fonts, "F", &["H".into(), "é".into()], &s).unwrap();
    let font = doc.dict(fonts.get(name.as_bytes()).unwrap()).unwrap();
    assert!(audit(&doc, &font).is_empty());
    let mut broken = font.clone();
    broken.set(b"Widths".to_vec(), Object::Array(vec![Object::Int(500), Object::Int(500)]));
    broken.set(b"Encoding".to_vec(), Object::name("WinAnsiEncoding"));
    broken.set(b"BaseFont".to_vec(), Object::name("Inter"));
    broken.remove(b"ToUnicode");
    let problems = audit(&doc, &broken).join("; ");
    for expected in ["width", "Encoding", "subset tag", "ToUnicode"] {
        assert!(problems.contains(expected), "{expected}: {problems}");
    }
    let mut type3 = Dict::new();
    type3.set(b"Subtype".to_vec(), Object::name("Type3"));
    assert_eq!(audit(&doc, &type3), vec!["a Type 3 font".to_string()]);
}

#[test]
fn outlines_from_elsewhere_are_written_as_drawn_glyphs() {
    // A square 0.5 em wide and a triangle, flattened outlines like the craft fonts give.
    let square = vec![vec![[0.1, 0.0], [0.6, 0.0], [0.6, 0.5], [0.1, 0.5]]];
    let triangle = vec![vec![[0.0, 0.0], [0.4, 0.0], [0.2, 0.6]], vec![[0.05, 0.0]]];
    let glyphs = [SubsetGlyph::outline(&square, 0.7), SubsetGlyph::outline(&triangle, 0.4), SubsetGlyph::empty(0.25)];
    let s = subset_as(&Style::named("Test-Regular"), Layout::Simple, &glyphs).unwrap();
    assert_eq!(s.name, "Test-Regular");
    assert!(!s.hinted && s.upem == DRAWN_UPEM);
    assert_eq!(s.advances, vec![1400, 800, 500]);
    let font = FontRef::new(&s.program).unwrap();
    let ours = outline(&font, glyph_of(&font, 1), LocationRef::default());
    assert_eq!(ours.0.iter().filter(|(op, _)| *op == 'l').count(), 3);
    // The square was written counter-clockwise; TrueType outer contours run clockwise.
    let pts: Vec<(f32, f32)> = ours.0.iter().filter(|(op, _)| matches!(op, 'm' | 'l')).map(|(_, p)| p[0]).collect();
    let area: f32 = pts.iter().zip(pts.iter().cycle().skip(1)).map(|(a, b)| a.0 * b.1 - b.0 * a.1).sum();
    assert!(area < 0.0, "{pts:?}");
    assert!(pts.contains(&(200.0, 0.0)) && pts.contains(&(1200.0, 1000.0)), "{pts:?}");
    // The degenerate one-point contour is dropped; the triangle remains.
    assert_eq!(outline(&font, glyph_of(&font, 2), LocationRef::default()).0.iter().filter(|(op, _)| *op == 'm').count(), 1);
    assert!(outline(&font, glyph_of(&font, 3), LocationRef::default()).0.is_empty());
    assert_eq!(style_key(&Style::named("Test-Regular")), s.key);
    assert_ne!(style_key(&Style::named("Other")), s.key);
}
