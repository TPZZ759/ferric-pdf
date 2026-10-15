//! Arabic items: their glyphs as Type 3 fonts (the fallback, and `PDFCRAFT_TYPE3_FALLBACK=1`) and as
//! embedded TrueType subsets. Shaped clusters and glyph outlines are injected here, so these run
//! without the craft-fonts Arabic face. Shaping itself is covered by the face tests in `tests.rs`,
//! which run where the face is built in.

use std::cell::Cell;

use super::*;

/// [`draw_laid_shaped_as`] with Type 3 fonts: the tests below that count Type 3 glyphs.
fn draw_laid_shaped(
    doc: &mut Document,
    t: &AddedText,
    laid: &[LaidLine],
    taken: &Dict,
    fonts: &mut Dict,
    out: &mut Vec<u8>,
    outline: impl Fn(ShapedScript, u32) -> Result<GlyphOutline, GlyphError>,
) -> Result<(), EditError> {
    draw_laid_shaped_as(doc, t, laid, taken, fonts, out, outline, ShapedFonts::Type3)
}

/// [`draw_laid_shaped_as`] with embedded subsets, as an item is drawn.
fn draw_embedded(
    doc: &mut Document,
    t: &AddedText,
    laid: &[LaidLine],
    taken: &Dict,
    fonts: &mut Dict,
    out: &mut Vec<u8>,
    outline: impl Fn(ShapedScript, u32) -> Result<GlyphOutline, GlyphError>,
) -> Result<(), EditError> {
    draw_laid_shaped_as(doc, t, laid, taken, fonts, out, outline, ShapedFonts::Embedded)
}

/// Regression fingerprint for the small-item fixture: drawing bytes, font map and document
/// objects, with generated streams decoded so Flate backend selection cannot change the hash.
const SMALL_ITEM_FINGERPRINT: u64 = 4_811_174_621_764_261_623;

/// A cluster that shows one character with the single glyph `id`, at `advance` em.
fn cluster(id: u32, advance: f64) -> ShapedCluster {
    ShapedCluster { script: ShapedScript::Arabic, glyphs: vec![(id, [0.0, 0.0])], advance, text: "ب".into() }
}

/// One run of `clusters` as a line of an item at `item()`'s size.
fn line(clusters: Vec<ShapedCluster>, rtl: bool) -> LaidLine {
    let text = clusters.iter().map(|c| c.text.as_str()).collect();
    let width = clusters.iter().map(|c| c.advance).sum::<f64>() * item().size;
    (text, rtl, vec![Piece::Shaped(clusters)], width)
}

/// A glyph outline: a box on the baseline, `advance` em wide.
fn boxed(advance: f64) -> GlyphOutline {
    let contours = vec![vec![[0.0, 0.0], [advance, 0.0], [advance, 0.5], [0.0, 0.5]]];
    GlyphOutline { contours, width: advance, bbox: [0.0, 0.0, advance, 0.5] }
}

fn item() -> AddedText {
    AddedText { rect: [72.0, 600.0, 540.0, 700.0], ..AddedText::default() }
}

/// Every object of `doc`, serialised: equal snapshots mean the document did not change.
fn snapshot(doc: &Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    for num in doc.object_numbers() {
        let obj = doc.get(ObjRef { num, generation: doc.generation(num) });
        pdfcraft_cos::serialize(&obj, &mut bytes);
        bytes.push(b'\n');
    }
    bytes
}

/// Serialize generated objects with decoded stream bytes so the golden does not depend on which
/// Flate backend Cargo's unified dependency features select for the test binary. Only the raw
/// bytes (and so `/Length`, which the writer takes from them) are normalised: `/Filter` and
/// `/DecodeParms` stay in the hash, so a change that stops compressing generated streams, or
/// switches filters, still fails the golden.
fn golden_snapshot(doc: &Document) -> Vec<u8> {
    let mut bytes = Vec::new();
    for num in doc.object_numbers() {
        let mut obj = (*doc.get(ObjRef { num, generation: doc.generation(num) })).clone();
        if let Object::Stream(ref mut stream) = obj {
            let decoded = stream.decoded_strict().expect("generated stream decodes");
            stream.raw = decoded.into();
        }
        pdfcraft_cos::serialize(&obj, &mut bytes);
        bytes.push(b'\n');
    }
    bytes
}

/// The fonts an item drew, in creation order, with their glyph counts.
fn fonts_of(doc: &Document, fonts: &Dict) -> Vec<(Vec<u8>, usize)> {
    fonts
        .iter()
        .map(|(name, font)| {
            let glyphs = match doc.dict(font).as_ref().and_then(|f| f.get(b"CharProcs")) {
                Some(Object::Dict(procs)) => procs.len(),
                _ => 0,
            };
            (name.clone(), glyphs)
        })
        .collect()
}

/// The font and code of every glyph the content stream shows, in drawing order.
fn glyphs_shown(out: &[u8]) -> Vec<(Vec<u8>, u8)> {
    let mut font = Vec::new();
    let mut shown = Vec::new();
    for op in pdfcraft_content::parse(out).ops {
        if op.is("Tf") {
            font = op.name(0).unwrap_or_default().to_vec();
        } else if op.is("Tj")
            && let Some(Object::String(s)) = op.operands.first()
        {
            shown.push((font.clone(), s.bytes.first().copied().unwrap_or_default()));
        }
    }
    shown
}

/// 64-bit FNV-1a: a stable fingerprint for the golden check.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

#[test]
fn an_item_past_the_old_glyph_limit_gets_a_font_per_240_glyphs() {
    // Sixteen fonts of 240 glyphs was the most an item could use. This one needs 3,841 glyphs.
    let n = 16 * GLYPHS_PER_FONT + 1;
    let laid = vec![line((0..n).map(|i| cluster(i as u32 + 1, 0.5)).collect(), false)];
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    let drawn = draw_laid_shaped(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, _| Ok(boxed(0.5)));
    assert!(drawn.is_ok(), "{drawn:?}");
    let made = fonts_of(&doc, &fonts);
    let mut expected = vec![GLYPHS_PER_FONT; 16];
    expected.push(1);
    assert_eq!(made.iter().map(|(_, glyphs)| *glyphs).collect::<Vec<_>>(), expected);
    let shown = glyphs_shown(&out);
    assert_eq!(shown.len(), n);
    for (k, (font, code)) in shown.iter().enumerate() {
        assert_eq!(font, &made[k / GLYPHS_PER_FONT].0, "glyph {k} is drawn from the wrong font");
        assert_eq!(usize::from(*code), k % GLYPHS_PER_FONT + 1, "glyph {k} has the wrong code");
    }
}

#[test]
fn an_outline_missing_from_a_later_font_leaves_the_document_unchanged() {
    // Two fonts' worth of glyphs; the glyph in the second font has no outline.
    let n = 2 * GLYPHS_PER_FONT;
    let laid = vec![line((0..n).map(|i| cluster(i as u32 + 1, 0.5)).collect(), false)];
    let mut doc = Document::new_empty();
    let before = snapshot(&doc);
    let missing = n as u32;
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    let drawn = draw_laid_shaped(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, id| {
        if id == missing { Err(GlyphError::Missing) } else { Ok(boxed(0.5)) }
    });
    assert!(matches!(&drawn, Err(EditError::Invalid(msg)) if msg.contains("can't show")), "{drawn:?}");
    assert_eq!(snapshot(&doc), before);
    assert!(fonts.is_empty() && out.is_empty());
}

#[test]
fn an_item_below_the_old_limit_is_drawn_exactly_as_before() {
    // A left-to-right line with a Latin run, a space and a two-glyph cluster, then a right-to-left
    // line. Glyphs repeat across the two lines and share one font.
    let space = ShapedCluster { script: ShapedScript::Arabic, glyphs: vec![(6, [0.0, 0.0])], advance: 0.25, text: " ".into() };
    let ligature = ShapedCluster { script: ShapedScript::Arabic, glyphs: vec![(4, [0.0, 0.0]), (5, [-0.1, 0.2])], advance: 0.6, text: "لا".into() };
    let mixed: LaidLine =
        ("Hi ب".into(), false, vec![Piece::Latin("Hi ".into()), Piece::Shaped(vec![cluster(1, 0.5), cluster(2, 0.5), space, ligature])], 4.0);
    let rtl = line(vec![cluster(2, 0.5), cluster(9, 0.75)], true);
    let laid = vec![mixed, rtl];
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    let drawn = draw_laid_shaped(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, id| Ok(boxed(0.5 + f64::from(id) * 0.01)));
    assert!(drawn.is_ok(), "{drawn:?}");
    assert_eq!(fonts.len(), 1);
    // The injected outlines are fixed; only the descriptor's family comes from craft-fonts.
    // Check that metadata separately, then normalize those two fields to the original golden.
    // The drawing bytes and semantic object fields must match in both font build modes.
    let family = pdfcraft_fonts::document_arabic_font().map_or("Arabic", |face| face.family);
    for (_, font) in fonts.iter() {
        let descriptor = doc.dict(font).unwrap().get(b"FontDescriptor").and_then(Object::as_ref).unwrap();
        let dict = doc.dict(&Object::Ref(descriptor)).unwrap();
        assert_eq!(dict.name(b"FontName"), Some(family.replace(' ', "").as_bytes()));
        assert_eq!(dict.get(b"FontFamily").and_then(Object::as_string).unwrap().bytes, family.as_bytes());
        doc.update_dict(descriptor, |d| {
            d.set(b"FontName".to_vec(), Object::name("Arabic"));
            d.set(b"FontFamily".to_vec(), Object::String(PdfString::literal(b"Arabic".to_vec())));
        })
        .unwrap();
    }
    let mut bytes = out.clone();
    pdfcraft_cos::serialize(&Object::Dict(fonts.clone()), &mut bytes);
    bytes.extend(golden_snapshot(&doc));
    assert_eq!(fnv1a(&bytes), SMALL_ITEM_FINGERPRINT, "small-item output changed");
}

#[test]
fn long_text_with_few_distinct_glyphs_needs_one_font() {
    // 5,000 clusters that repeat three glyphs: one font, and one outline read per glyph.
    let clusters: Vec<ShapedCluster> = (0..5_000u32).map(|i| cluster(1 + i % 3, 0.5)).collect();
    let laid = vec![line(clusters, false)];
    let reads = Cell::new(0usize);
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    let drawn = draw_laid_shaped(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, _| {
        reads.set(reads.get() + 1);
        Ok(boxed(0.5))
    });
    assert!(drawn.is_ok(), "{drawn:?}");
    assert_eq!(fonts_of(&doc, &fonts).iter().map(|(_, glyphs)| *glyphs).collect::<Vec<_>>(), [3]);
    assert_eq!(reads.get(), 3);
    assert_eq!(glyphs_shown(&out).len(), 5_000);
}

#[test]
fn distinct_clusters_past_the_old_limit_share_their_glyph_outlines() {
    // 3,841 different clusters (their advances differ) built from four glyphs: four outlines are read.
    let clusters: Vec<ShapedCluster> = (0..3_841u32)
        .map(|i| ShapedCluster {
            script: ShapedScript::Arabic,
            glyphs: vec![(1 + i % 4, [0.0, 0.0])],
            advance: 0.5 + f64::from(i) * 1e-6,
            text: "ب".into(),
        })
        .collect();
    let laid = vec![line(clusters, false)];
    let reads = Cell::new(0usize);
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    let drawn = draw_laid_shaped(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, _| {
        reads.set(reads.get() + 1);
        Ok(boxed(0.5))
    });
    assert!(drawn.is_ok(), "{drawn:?}");
    assert_eq!(fonts.len(), 17);
    assert_eq!(reads.get(), 4);
    assert_eq!(glyphs_shown(&out).len(), 3_841);
}

#[test]
fn hostile_clusters_draw_empty_or_fail_without_changing_the_document() {
    // A cluster with no glyphs and no text draws nothing, but it is still one glyph of a font.
    let empty = ShapedCluster { script: ShapedScript::Arabic, glyphs: Vec::new(), advance: 0.0, text: String::new() };
    let laid = vec![line(vec![empty, cluster(1, 0.5)], false)];
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    let drawn = draw_laid_shaped(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, _| Ok(boxed(0.5)));
    assert!(drawn.is_ok(), "{drawn:?}");
    assert_eq!(glyphs_shown(&out).len(), 2);
    // A glyph id the face doesn't have fails the item before anything is written.
    let before = snapshot(&doc);
    let laid = vec![line(vec![cluster(1, 0.5), cluster(u32::MAX, 0.5)], false)];
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    let drawn = draw_laid_shaped(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, id| {
        if id == u32::MAX { Err(GlyphError::Missing) } else { Ok(boxed(0.5)) }
    });
    assert!(drawn.is_err());
    assert_eq!(snapshot(&doc), before);
    assert!(fonts.is_empty() && out.is_empty());
}

#[test]
fn a_font_name_the_page_already_uses_is_not_reused() {
    let laid = vec![line(vec![cluster(1, 0.5)], false)];
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    let drawn = draw_laid_shaped(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, _| Ok(boxed(0.5)));
    assert!(drawn.is_ok(), "{drawn:?}");
    let first = fonts_of(&doc, &fonts)[0].0.clone();
    // The same item on a page whose resources already use that name.
    let mut taken = Dict::new();
    taken.set(first.clone(), Object::Null);
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    let drawn = draw_laid_shaped(&mut doc, &item(), &laid, &taken, &mut fonts, &mut out, |_, _| Ok(boxed(0.5)));
    assert!(drawn.is_ok(), "{drawn:?}");
    let second = fonts_of(&doc, &fonts)[0].0.clone();
    assert_ne!(second, first);
    assert!(second.starts_with(b"PCAr"), "{}", String::from_utf8_lossy(&second));
}

/// The fonts of an item by resource name, resolved.
fn font_dicts(doc: &Document, fonts: &Dict) -> Vec<(Vec<u8>, Dict)> {
    fonts.iter().map(|(name, font)| (name.clone(), doc.dict(font).unwrap())).collect()
}

/// A cluster showing `text` with the glyphs `ids` (each at offset 0), `advance` em wide.
fn cluster_of(ids: &[u32], advance: f64, text: &str) -> ShapedCluster {
    ShapedCluster { script: ShapedScript::Arabic, glyphs: ids.iter().map(|id| (*id, [0.0, 0.0])).collect(), advance, text: text.into() }
}

#[test]
fn an_item_is_drawn_with_one_embedded_truetype_subset_that_passes_the_pdf_a_checks() {
    // Letters, a space and a two-glyph ligature, as in the Type 3 golden test.
    let space = ShapedCluster { script: ShapedScript::Arabic, glyphs: vec![(6, [0.0, 0.0])], advance: 0.25, text: " ".into() };
    let ligature = ShapedCluster { script: ShapedScript::Arabic, glyphs: vec![(4, [0.0, 0.0]), (5, [-0.1, 0.2])], advance: 0.6, text: "لا".into() };
    let mixed: LaidLine =
        ("Hi ب".into(), false, vec![Piece::Latin("Hi ".into()), Piece::Shaped(vec![cluster(1, 0.5), cluster(2, 0.5), space, ligature])], 4.0);
    let laid = vec![mixed, line(vec![cluster(2, 0.5), cluster(9, 0.75)], true)];
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    draw_embedded(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, id| Ok(boxed(0.5 + f64::from(id) * 0.01))).unwrap();
    let made = font_dicts(&doc, &fonts);
    assert_eq!(made.len(), 1);
    let (name, font) = &made[0];
    assert!(name.starts_with(b"PCAr"));
    assert_eq!(font.name(b"Subtype"), Some(&b"TrueType"[..]));
    assert!(font.get(b"CharProcs").is_none());
    assert_eq!(pdfcraft_fonts::subset::audit(&doc, font), Vec::<String>::new());
    // Five distinct clusters (the repeated one is shared): the codes 1.. in order of first use.
    assert_eq!(font.int(b"LastChar"), Some(5));
    let shown = glyphs_shown(&out);
    assert_eq!(shown.iter().filter(|(font, _)| font.starts_with(b"PCAr")).map(|(_, code)| *code).collect::<Vec<_>>(), vec![1, 2, 3, 4, 2, 5]);
    // Copy and search get the letters back: the ToUnicode map says what each code shows.
    let m = pdfcraft_fonts::pdf::Metrics::from_dict(&doc, font);
    assert_eq!(m.decode(&[1, 2, 3, 4]), "بب لا");
    // The widths are the clusters' advances.
    assert!((m.width(4) - 0.6).abs() < 1e-3 && (m.width(3) - 0.25).abs() < 1e-3);
}

#[test]
fn a_clusters_glyphs_and_offsets_are_one_embedded_glyph() {
    let ligature = ShapedCluster { script: ShapedScript::Arabic, glyphs: vec![(4, [0.0, 0.0]), (5, [-0.1, 0.2])], advance: 0.6, text: "لا".into() };
    let laid = vec![("لا".into(), true, vec![Piece::Shaped(vec![ligature])], 0.6 * 14.0)];
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    draw_embedded(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, _| Ok(boxed(0.5))).unwrap();
    let (_, font) = &font_dicts(&doc, &fonts)[0];
    let ff = doc.resolve(doc.dict(font.get(b"FontDescriptor").unwrap()).unwrap().get(b"FontFile2").unwrap());
    let Object::Stream(stream) = ff.as_ref() else { panic!("no program") };
    let program = stream.decoded().unwrap();
    let sfnt = skrifa::FontRef::new(&program).unwrap();
    use skrifa::MetadataProvider;
    struct Starts(Vec<(f32, f32)>);
    impl skrifa::outline::OutlinePen for Starts {
        fn move_to(&mut self, x: f32, y: f32) {
            self.0.push((x, y));
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.0.push((x, y));
        }
        fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {}
        fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
        fn close(&mut self) {}
    }
    let mut pen = Starts(Vec::new());
    sfnt.outline_glyphs().get(skrifa::GlyphId::new(1)).unwrap().draw(skrifa::instance::Size::unscaled(), &mut pen).unwrap();
    // Two boxes (four corners each): one at the origin, one moved by (-0.1, 0.2) em = (-200, 400)
    // units of 2000.
    assert_eq!(pen.0.len(), 8, "{:?}", pen.0);
    let near = |p: (f32, f32), q: (f32, f32)| (p.0 - q.0).abs() <= 1.0 && (p.1 - q.1).abs() <= 1.0;
    assert!(pen.0.iter().any(|p| near(*p, (0.0, 0.0))) && pen.0.iter().any(|p| near(*p, (-200.0, 400.0))), "{:?}", pen.0);
}

#[test]
fn more_than_254_distinct_glyphs_use_one_cid_font_with_identity_h() {
    let n = 300usize;
    let clusters: Vec<ShapedCluster> = (0..n)
        .map(|i| cluster_of(&[1 + (i % 4) as u32], 0.5 + i as f64 * 1e-4, &char::from_u32(0x0621 + i as u32 % 100).unwrap_or('ب').to_string()))
        .collect();
    let laid = vec![line(clusters, false)];
    let reads = Cell::new(0usize);
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    draw_embedded(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, _| {
        reads.set(reads.get() + 1);
        Ok(boxed(0.5))
    })
    .unwrap();
    let made = font_dicts(&doc, &fonts);
    assert_eq!(made.len(), 1, "one font, not one per 240 glyphs");
    let (_, font) = &made[0];
    assert_eq!(font.name(b"Subtype"), Some(&b"Type0"[..]));
    assert_eq!(font.name(b"Encoding"), Some(&b"Identity-H"[..]));
    assert_eq!(pdfcraft_fonts::subset::audit(&doc, font), Vec::<String>::new());
    assert_eq!(reads.get(), 4);
    // Two-byte codes, big-endian, in order of first use.
    let mut codes = Vec::new();
    for op in pdfcraft_content::parse(&out).ops {
        if op.is("Tj")
            && let Some(Object::String(s)) = op.operands.first()
        {
            codes.push(u16::from_be_bytes([s.bytes[0], s.bytes[1]]));
        }
    }
    assert_eq!(codes, (1..=n as u16).collect::<Vec<_>>());
    let m = pdfcraft_fonts::pdf::Metrics::from_dict(&doc, font);
    assert!((m.width(300) - (0.5 + 299.0 * 1e-4)).abs() < 2e-3);
}

#[test]
fn what_a_subset_cant_hold_is_drawn_as_type_3_and_a_failure_leaves_the_document_as_it_was() {
    // A cluster without text can't get a ToUnicode entry: Type 3 holds it, as it always did.
    let empty = ShapedCluster { script: ShapedScript::Arabic, glyphs: Vec::new(), advance: 0.0, text: String::new() };
    let laid = vec![line(vec![empty, cluster(1, 0.5)], false)];
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    draw_embedded(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, _| Ok(boxed(0.5))).unwrap();
    assert_eq!(font_dicts(&doc, &fonts)[0].1.name(b"Subtype"), Some(&b"Type3"[..]));
    assert_eq!(glyphs_shown(&out).len(), 2);
    // More distinct clusters than a CID font holds: Type 3 fonts of 240 as before.
    let n = pdfcraft_fonts::subset::MAX_CID_CODES + 1;
    let many: Vec<ShapedCluster> = (0..n).map(|i| cluster(1, 0.5 + i as f64 * 1e-6)).collect();
    let mut doc = Document::new_empty();
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    draw_embedded(&mut doc, &item(), &[line(many, false)], &Dict::new(), &mut fonts, &mut out, |_, _| Ok(boxed(0.5))).unwrap();
    assert_eq!(fonts.len(), n.div_ceil(GLYPHS_PER_FONT));
    assert!(font_dicts(&doc, &fonts).iter().all(|(_, f)| f.name(b"Subtype") == Some(&b"Type3"[..])));
    // A missing outline fails the item before anything is written, subset or not.
    let before = snapshot(&doc);
    let (mut fonts, mut out) = (Dict::new(), Vec::new());
    let laid = vec![line(vec![cluster(1, 0.5), cluster(u32::MAX, 0.5)], false)];
    let drawn = draw_embedded(&mut doc, &item(), &laid, &Dict::new(), &mut fonts, &mut out, |_, id| {
        if id == u32::MAX { Err(GlyphError::Missing) } else { Ok(boxed(0.5)) }
    });
    assert!(drawn.is_err());
    assert_eq!(snapshot(&doc), before);
}
