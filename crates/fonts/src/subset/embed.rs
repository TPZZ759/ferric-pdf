//! The PDF side of a subset: the font objects around a program, rewriting them when the subset
//! grows, and an audit of the result against what PDF/A asks of an embedded TrueType font.

use std::fmt::Write as _;

use pdfcraft_cos::{Dict, Document, ObjRef, Object, Stream};
use skrifa::instance::{LocationRef, Size};
use skrifa::raw::TableProvider;
use skrifa::{FontRef, GlyphId, MetadataProvider};

use super::{Existing, Layout, MAX_CID_CODES, MAX_CODES, Subset, SubsetError, tag, unsupported};

/// Longest ToUnicode text of one code.
const MAX_TEXT_BYTES: usize = 64;

fn unicode_hex(s: &str) -> String {
    s.encode_utf16().map(|u| format!("{u:04X}")).collect()
}

/// A ToUnicode CMap giving code `k + 1` the text `texts[k]`; codes are two bytes when `wide`.
fn to_unicode_cmap(texts: &[String], wide: bool) -> String {
    let (space, width) = if wide { ("<0000> <FFFF>", 4) } else { ("<00> <FF>", 2) };
    let mut cmap = format!(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /PCEdUnicode def\n/CMapType 2 def\n1 begincodespacerange\n{space}\nendcodespacerange\n"
    );
    for (block_index, block) in texts.chunks(100).enumerate() {
        let _ = writeln!(cmap, "{} beginbfchar", block.len());
        for (i, t) in block.iter().enumerate() {
            let _ = writeln!(cmap, "<{:0width$X}> <{}>", block_index * 100 + i + 1, unicode_hex(t));
        }
        cmap.push_str("endbfchar\n");
    }
    cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    cmap
}

fn real(v: f64) -> Object {
    Object::Real((v * 1000.0).round() / 1000.0)
}

/// The widths of the codes in 1000-unit em exactly as `/Widths` and the program's `hmtx` give them
/// (to three decimals).
fn pdf_widths(subset: &Subset) -> Vec<f64> {
    let k = 1000.0 / f64::from(subset.upem.max(1));
    subset.advances.iter().map(|a| (f64::from(*a) * k * 1000.0).round() / 1000.0).collect()
}

fn check_texts(texts: &[String], subset: &Subset, limit: usize) -> Result<(), SubsetError> {
    if texts.len() != subset.advances.len()
        || texts.is_empty()
        || texts.len() > limit
        || texts.iter().any(|t| t.is_empty() || t.len() > MAX_TEXT_BYTES)
    {
        return Err(unsupported("codes and glyphs disagree"));
    }
    Ok(())
}

fn base_font(subset: &Subset) -> String {
    let clean: String = subset.name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(56).collect();
    format!("{}+{}", tag(&subset.program), if clean.is_empty() { "PCEdFont" } else { clean.as_str() })
}

fn program_stream(subset: &Subset) -> Stream {
    let mut file = Dict::new();
    file.set(b"Length1".to_vec(), Object::Int(subset.program.len() as i64));
    Stream::flate(file, &subset.program)
}

fn font_bbox(subset: &Subset) -> Object {
    let k = 1000.0 / f64::from(subset.upem.max(1));
    Object::Array(subset.bbox.iter().map(|v| Object::Int((f64::from(*v) * k).round() as i64)).collect())
}

fn add_descriptor(doc: &mut Document, subset: &Subset, base: &str, file: ObjRef) -> ObjRef {
    let k = 1000.0 / f64::from(subset.upem.max(1));
    let mut descriptor = Dict::new();
    descriptor.set(b"Type".to_vec(), Object::name("FontDescriptor"));
    descriptor.set(b"FontName".to_vec(), Object::name(base));
    // Symbolic (bit 3): codes select glyphs through the program, not an encoding; italic (bit 7).
    descriptor.set(b"Flags".to_vec(), Object::Int(if subset.italic_angle != 0.0 { 4 | 64 } else { 4 }));
    descriptor.set(b"FontBBox".to_vec(), font_bbox(subset));
    descriptor.set(b"ItalicAngle".to_vec(), real(subset.italic_angle));
    descriptor.set(b"Ascent".to_vec(), real(subset.ascent * k));
    descriptor.set(b"Descent".to_vec(), real(subset.descent * k));
    descriptor.set(b"CapHeight".to_vec(), real(subset.cap_height * k));
    // The stem the weight suggests (80 regular, about 140 bold), and the weight itself.
    descriptor.set(b"StemV".to_vec(), Object::Int((80.0 + (subset.weight - 400.0).max(-300.0) * 0.2).round() as i64));
    descriptor.set(b"FontWeight".to_vec(), Object::Int(subset.weight.round() as i64));
    descriptor.set(b"FontFile2".to_vec(), Object::Ref(file));
    doc.add(Object::Dict(descriptor))
}

/// Embeds `subset` as a simple TrueType font showing `texts` (code `k + 1` is `texts[k]`, what copy
/// gives back) under a new resource name starting with `prefix` in `fonts_res`. Returns the name and
/// each code's width in em, exactly as `/Widths` and the program's `hmtx` give it.
pub fn embed_simple(
    doc: &mut Document,
    fonts_res: &mut Dict,
    prefix: &str,
    texts: &[String],
    subset: &Subset,
) -> Result<(String, Vec<f64>), SubsetError> {
    check_texts(texts, subset, MAX_CODES)?;
    if subset.layout != Layout::Simple {
        return Err(unsupported("not a simple-font program"));
    }
    let widths = pdf_widths(subset);
    let base = base_font(subset);
    let file = doc.add(Object::Stream(program_stream(subset)));
    let descriptor = add_descriptor(doc, subset, &base, file);
    let to_unicode = doc.add(Object::Stream(Stream::flate(Dict::new(), to_unicode_cmap(texts, false).as_bytes())));
    let mut font = Dict::new();
    font.set(b"Type".to_vec(), Object::name("Font"));
    font.set(b"Subtype".to_vec(), Object::name("TrueType"));
    font.set(b"BaseFont".to_vec(), Object::name(&base));
    font.set(b"FirstChar".to_vec(), Object::Int(1));
    font.set(b"LastChar".to_vec(), Object::Int(texts.len() as i64));
    font.set(b"Widths".to_vec(), Object::Array(widths.iter().map(|w| real(*w)).collect()));
    font.set(b"FontDescriptor".to_vec(), Object::Ref(descriptor));
    font.set(b"ToUnicode".to_vec(), Object::Ref(to_unicode));
    let font = doc.add(Object::Dict(font));
    let mut name = prefix.to_string();
    let mut suffix = 0usize;
    while fonts_res.contains(name.as_bytes()) {
        suffix = suffix.saturating_add(1);
        name = format!("{prefix}{suffix}");
    }
    fonts_res.set(name.as_bytes().to_vec(), Object::Ref(font));
    Ok((name, widths.iter().map(|w| w / 1000.0).collect()))
}

/// Embeds `subset` ([`Layout::Cid`]) as a Type 0 font with a CIDFontType2 descendant and the
/// `Identity-H` encoding: two-byte codes, code `k + 1` showing `texts[k]` through glyph `k + 1`
/// (`/CIDToGIDMap /Identity`). Returns the font object, for the caller to name in its resources, and
/// each code's width in em.
pub fn embed_cid(doc: &mut Document, texts: &[String], subset: &Subset) -> Result<(ObjRef, Vec<f64>), SubsetError> {
    embed_cid_as(doc, texts, subset, false)
}

/// [`embed_cid`] written vertically: the `Identity-V` encoding and the default vertical metrics
/// (`/DW2 [880 -1000]`: each glyph one em down the column, its horizontal origin half its width
/// left of the column's centre and 0.88 em below the text position), for text set in a font
/// written vertically (ISO 32000-2 §9.7.4.3).
pub fn embed_cid_vertical(doc: &mut Document, texts: &[String], subset: &Subset) -> Result<(ObjRef, Vec<f64>), SubsetError> {
    embed_cid_as(doc, texts, subset, true)
}

fn embed_cid_as(doc: &mut Document, texts: &[String], subset: &Subset, vertical: bool) -> Result<(ObjRef, Vec<f64>), SubsetError> {
    check_texts(texts, subset, MAX_CID_CODES)?;
    if subset.layout != Layout::Cid {
        return Err(unsupported("not a CID-font program"));
    }
    let widths = pdf_widths(subset);
    let base = base_font(subset);
    let file = doc.add(Object::Stream(program_stream(subset)));
    let descriptor = add_descriptor(doc, subset, &base, file);
    let to_unicode = doc.add(Object::Stream(Stream::flate(Dict::new(), to_unicode_cmap(texts, true).as_bytes())));
    let mut info = Dict::new();
    info.set(b"Registry".to_vec(), Object::String(pdfcraft_cos::PdfString::literal(b"Adobe".to_vec())));
    info.set(b"Ordering".to_vec(), Object::String(pdfcraft_cos::PdfString::literal(b"Identity".to_vec())));
    info.set(b"Supplement".to_vec(), Object::Int(0));
    let mut cid = Dict::new();
    cid.set(b"Type".to_vec(), Object::name("Font"));
    cid.set(b"Subtype".to_vec(), Object::name("CIDFontType2"));
    cid.set(b"BaseFont".to_vec(), Object::name(&base));
    cid.set(b"CIDSystemInfo".to_vec(), Object::Dict(info));
    cid.set(b"FontDescriptor".to_vec(), Object::Ref(descriptor));
    cid.set(b"DW".to_vec(), Object::Int(1000));
    cid.set(b"W".to_vec(), Object::Array(vec![Object::Int(1), Object::Array(widths.iter().map(|w| real(*w)).collect())]));
    cid.set(b"CIDToGIDMap".to_vec(), Object::name("Identity"));
    if vertical {
        cid.set(b"DW2".to_vec(), Object::Array(vec![Object::Int(880), Object::Int(-1000)]));
    }
    let cid = doc.add(Object::Dict(cid));
    let mut font = Dict::new();
    font.set(b"Type".to_vec(), Object::name("Font"));
    font.set(b"Subtype".to_vec(), Object::name("Type0"));
    font.set(b"BaseFont".to_vec(), Object::name(&base));
    font.set(b"Encoding".to_vec(), Object::name(if vertical { "Identity-V" } else { "Identity-H" }));
    font.set(b"DescendantFonts".to_vec(), Object::Array(vec![Object::Ref(cid)]));
    font.set(b"ToUnicode".to_vec(), Object::Ref(to_unicode));
    let font = doc.add(Object::Dict(font));
    Ok((font, widths.iter().map(|w| w / 1000.0).collect()))
}

/// A simple font an earlier call embedded, read back to be extended.
#[derive(Clone, Debug)]
pub struct Embedded {
    /// The font object.
    pub font: ObjRef,
    pub existing: Existing,
    /// The text of code `k + 1`.
    pub texts: Vec<String>,
}

/// Reads the font object `font` as a font [`embed_simple`] or [`update_simple`] made. `None` for
/// any other font, or one whose parts can't be rewritten in place (a direct or missing program or
/// ToUnicode object).
pub fn open_embedded(doc: &Document, font: ObjRef) -> Option<Embedded> {
    let object = doc.get(font);
    let Object::Dict(dict) = object.as_ref() else { return None };
    if dict.name(b"Subtype") != Some(b"TrueType") || dict.contains(b"Encoding") {
        return None;
    }
    let (first, last) = (dict.int(b"FirstChar")?, dict.int(b"LastChar")?);
    let codes = usize::try_from(last).ok().filter(|n| first == 1 && (1..=MAX_CODES).contains(n))?;
    let widths = doc.resolve(dict.get(b"Widths")?);
    if widths.as_array()?.len() != codes {
        return None;
    }
    dict.get(b"ToUnicode")?.as_ref()?;
    let descriptor = doc.resolve(dict.get(b"FontDescriptor")?);
    let file = descriptor.as_dict()?.get(b"FontFile2")?.as_ref()?;
    let program = match doc.get(file).as_ref() {
        Object::Stream(s) => s.decoded_within(8 << 20).ok()?,
        _ => return None,
    };
    let existing = Existing::parse(&program, codes)?;
    let metrics = crate::pdf::Metrics::from_dict(doc, dict);
    let texts: Vec<String> =
        (1..=codes as u32).map(|c| metrics.text_of(c).map(|t| t.into_owned()).filter(|t| !t.is_empty())).collect::<Option<_>>()?;
    Some(Embedded { font, existing, texts })
}

/// Rewrites the simple font `font` ([`open_embedded`]) for the grown `subset`: the program, `/Widths`,
/// `/LastChar`, the box, and the ToUnicode CMap giving code `k + 1` the text `texts[k]`. The codes
/// the font had keep their glyphs and widths, so text drawn before still shows. Returns each code's
/// width in em. Nothing is changed when an error is returned.
pub fn update_simple(doc: &mut Document, font: ObjRef, texts: &[String], subset: &Subset) -> Result<Vec<f64>, SubsetError> {
    check_texts(texts, subset, MAX_CODES)?;
    if subset.layout != Layout::Simple {
        return Err(unsupported("not a simple-font program"));
    }
    let Object::Dict(dict) = doc.get(font).as_ref().clone() else { return Err(unsupported("not an embedded subset font")) };
    let descriptor_ref = dict.get(b"FontDescriptor").and_then(Object::as_ref).ok_or_else(|| unsupported("no font descriptor"))?;
    let descriptor = doc.dict(&Object::Ref(descriptor_ref)).ok_or_else(|| unsupported("no font descriptor"))?;
    let file = descriptor.get(b"FontFile2").and_then(Object::as_ref).ok_or_else(|| unsupported("no font program"))?;
    let to_unicode = dict.get(b"ToUnicode").and_then(Object::as_ref).ok_or_else(|| unsupported("no ToUnicode map"))?;
    let widths = pdf_widths(subset);
    let mut dict = dict;
    dict.set(b"LastChar".to_vec(), Object::Int(texts.len() as i64));
    dict.set(b"Widths".to_vec(), Object::Array(widths.iter().map(|w| real(*w)).collect()));
    doc.set(file, Object::Stream(program_stream(subset)));
    doc.set(to_unicode, Object::Stream(Stream::flate(Dict::new(), to_unicode_cmap(texts, false).as_bytes())));
    let bbox = font_bbox(subset);
    let _ = doc.update_dict(descriptor_ref, |d| d.set(b"FontBBox".to_vec(), bbox));
    doc.set(font, Object::Dict(dict));
    Ok(widths.iter().map(|w| w / 1000.0).collect())
}

/// A CID or character code from a PDF integer (out of range: the largest code).
fn cid_of(v: i64) -> u32 {
    u32::try_from(v.clamp(0, i64::from(u32::MAX >> 1))).unwrap_or(0)
}

fn dict_of(doc: &Document, o: Option<&Object>) -> Option<Dict> {
    o.and_then(|o| doc.dict(o))
}

/// Checks the embedded font `font` against what PDF/A asks of a TrueType font, and returns what is
/// wrong (empty when nothing is). A simple font: a subset tag; symbolic flags and no `/Encoding`; a
/// program (`/FontFile2`) with exactly one (3,0) `cmap` subtable that maps every code to a glyph;
/// `/Widths` within 1/1000 em of the program's `hmtx`; a ToUnicode map with a text for every code.
/// A Type 0 font: `Identity-H`, one CIDFontType2 descendant with `/CIDToGIDMap /Identity`, `/W`
/// within 1/1000 em of `hmtx`, a ToUnicode map. Type 3 fonts are reported too: edits should not
/// introduce them.
pub fn audit(doc: &Document, font: &Dict) -> Vec<String> {
    let mut problems = Vec::new();
    let mut bad = |what: String| problems.push(what);
    let subtype = font.name(b"Subtype").map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
    let composite = subtype == "Type0";
    if subtype == "Type3" {
        bad("a Type 3 font".into());
        return problems;
    }
    if !composite && subtype != "TrueType" {
        bad(format!("unexpected font type {subtype}"));
        return problems;
    }
    let base = font.name(b"BaseFont").map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
    let tagged = base.len() > 7 && base.as_bytes().get(6) == Some(&b'+') && base.chars().take(6).all(|c| c.is_ascii_uppercase());
    if !tagged {
        bad(format!("BaseFont {base:?} has no subset tag"));
    }
    if font.get(b"ToUnicode").is_none() {
        bad("no ToUnicode".into());
    }
    let descendant;
    let holder: &Dict = if composite {
        if font.name(b"Encoding") != Some(b"Identity-H") {
            bad("encoding is not Identity-H".into());
        }
        let first = font.get(b"DescendantFonts").map(|o| doc.resolve(o)).and_then(|a| a.as_array().and_then(|a| a.first().cloned()));
        let Some(d) = dict_of(doc, first.as_ref()) else {
            bad("no descendant font".into());
            return problems;
        };
        if d.name(b"Subtype") != Some(b"CIDFontType2") {
            bad("descendant is not a CIDFontType2".into());
        }
        if d.name(b"CIDToGIDMap") != Some(b"Identity") && d.get(b"CIDToGIDMap").is_none() {
            bad("no CIDToGIDMap".into());
        }
        if d.get(b"CIDSystemInfo").is_none() {
            bad("no CIDSystemInfo".into());
        }
        descendant = d;
        &descendant
    } else {
        if font.contains(b"Encoding") {
            bad("a symbolic TrueType font has an Encoding".into());
        }
        font
    };
    let Some(descriptor) = dict_of(doc, holder.get(b"FontDescriptor")) else {
        bad("no FontDescriptor".into());
        return problems;
    };
    let flags = descriptor.int(b"Flags").unwrap_or(0);
    if flags & 4 == 0 || flags & 32 != 0 {
        bad(format!("flags {flags} are not symbolic"));
    }
    if descriptor.name(b"FontName") != font.name(b"BaseFont") && descriptor.name(b"FontName") != holder.name(b"BaseFont") {
        bad("FontName differs from BaseFont".into());
    }
    let program = match descriptor.get(b"FontFile2").map(|o| doc.resolve(o)).as_deref() {
        Some(Object::Stream(s)) => s.decoded_within(16 << 20).ok(),
        _ => None,
    };
    let Some(program) = program else {
        bad("no embedded FontFile2 program".into());
        return problems;
    };
    let Ok(sfnt) = FontRef::new(&program) else {
        bad("the program is not a font".into());
        return problems;
    };
    let upem = f64::from(sfnt.head().map(|h| h.units_per_em()).unwrap_or(1000).max(1));
    let glyphs = sfnt.maxp().map(|m| u32::from(m.num_glyphs())).unwrap_or(0);
    let metrics = sfnt.glyph_metrics(Size::unscaled(), LocationRef::default());
    let advance_of = |gid: u32| metrics.advance_width(GlyphId::new(gid)).map(|a| f64::from(a) * 1000.0 / upem);
    let unicode = crate::pdf::Metrics::from_dict(doc, font);
    let mut widths: Vec<(u32, f64)> = Vec::new();
    if composite {
        // /W: `c [w ...]` or `c1 c2 w`.
        let w = holder.get(b"W").map(|o| doc.resolve(o)).and_then(|a| a.as_array().cloned()).unwrap_or_default();
        let mut i = 0usize;
        while let Some(first) = w.get(i).and_then(|o| doc.resolve(o).as_int()) {
            match w.get(i + 1).map(|o| doc.resolve(o)) {
                Some(list) if list.as_array().is_some() => {
                    for (k, v) in list.as_array().into_iter().flatten().enumerate() {
                        widths.push((cid_of(first).saturating_add(k as u32), doc.resolve(v).as_f64().unwrap_or(0.0)));
                    }
                    i += 2;
                }
                Some(last) => {
                    let (Some(last), Some(v)) = (last.as_int(), w.get(i + 2).and_then(|o| doc.resolve(o).as_f64())) else { break };
                    for c in cid_of(first)..=cid_of(last).min(cid_of(first).saturating_add(20_000)) {
                        widths.push((c, v));
                    }
                    i += 3;
                }
                None => break,
            }
        }
    } else {
        let first = cid_of(font.int(b"FirstChar").unwrap_or(0));
        let list = font.get(b"Widths").map(|o| doc.resolve(o)).and_then(|a| a.as_array().cloned()).unwrap_or_default();
        if font.int(b"LastChar").unwrap_or(-1) != i64::from(first).saturating_add(list.len() as i64).saturating_sub(1) {
            bad("LastChar disagrees with Widths".into());
        }
        for (k, v) in list.iter().enumerate() {
            widths.push((first.saturating_add(k as u32), doc.resolve(v).as_f64().unwrap_or(0.0)));
        }
        // cmap: exactly one subtable, (3,0), mapping each code to a glyph.
        match sfnt.cmap() {
            Ok(cmap) => {
                let records = cmap.encoding_records();
                let symbol = |r: &&skrifa::raw::tables::cmap::EncodingRecord| r.platform_id() as u16 == 3 && r.encoding_id() == 0;
                if records.len() != 1 || !records.iter().all(|r| symbol(&r)) {
                    bad(format!("cmap has {} subtable(s), not exactly one (3,0)", records.len()));
                }
                if let Some(sub) = records.iter().find(symbol).and_then(|r| r.subtable(cmap.offset_data()).ok()) {
                    for (code, _) in &widths {
                        if sub.map_codepoint(0xF000u32.saturating_add(*code)).is_none() {
                            bad(format!("code {code} has no glyph in the (3,0) cmap"));
                        }
                    }
                }
            }
            Err(_) => bad("no cmap".into()),
        }
    }
    if widths.is_empty() {
        bad("no widths".into());
    }
    for (code, width) in &widths {
        if *code >= glyphs {
            bad(format!("code {code} is outside the program's {glyphs} glyphs"));
            continue;
        }
        // The code is the glyph id in both layouts this module writes.
        match advance_of(*code) {
            Some(h) if (h - width).abs() <= 1.0 => {}
            other => bad(format!("code {code}: width {width} vs hmtx {other:?}")),
        }
        if unicode.text_of(*code).is_none_or(|t| t.is_empty()) {
            bad(format!("code {code} has no ToUnicode text"));
        }
    }
    problems
}
