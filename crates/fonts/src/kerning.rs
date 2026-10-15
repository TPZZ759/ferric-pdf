//! Pair kerning from a font program: how much closer (or further apart) two glyphs are set than
//! their advances say. Read from the OpenType `GPOS` table (pair adjustment lookups of the `kern`
//! feature) and, failing that, the TrueType `kern` table (formats 0 and 2). Values are in em
//! (font units ÷ units per em), negative where the pair is set tighter.
//!
//! PDF producers that kern write the result as `TJ` adjustments, and embedded subsets usually
//! drop these tables. So callers use this for new text only, and only when the page's own
//! spacing agrees with it (see `pdfcraft-edit`'s patching).
//!
//! The mapping from a PDF font's character codes to the program's glyph IDs follows ISO 32000-2
//! §9.6.5.4 (simple TrueType fonts: the Unicode `cmap` for the code's meaning, else the
//! (3,0)/(1,0) `cmap` with the code itself) and §9.7.4.2 (`/CIDToGIDMap`).

use std::sync::Arc;

use pdfcraft_cos::{Dict, Document, Object};
use skrifa::raw::tables::gpos::{PairPos, PositionSubtables};
use skrifa::raw::tables::kern::SubtableKind;
use skrifa::raw::types::{GlyphId, Tag};
use skrifa::raw::{FontRef, TableProvider};
use skrifa::{MetadataProvider, instance::LocationRef, instance::Size};

use crate::pdf::Metrics;

/// Most `kern` lookups (and subtables per lookup) read, so a hostile font can't make a pair cost
/// more than a bounded amount of work.
const MAX_LOOKUPS: usize = 64;
const MAX_SUBTABLES: usize = 64;

/// A font program with pair kerning.
#[derive(Clone)]
pub struct PairKerning {
    bytes: Arc<Vec<u8>>,
    index: u32,
    upem: f64,
    /// `GPOS` lookups of the `kern` feature (pair adjustment), in lookup-list order.
    lookups: Vec<u16>,
    has_kern_table: bool,
}

impl std::fmt::Debug for PairKerning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairKerning").field("upem", &self.upem).field("lookups", &self.lookups).field("kern", &self.has_kern_table).finish()
    }
}

impl PairKerning {
    /// The kerning of the sfnt (TrueType or OpenType) font `bytes`, face `index`; `None` when it has
    /// none (or isn't a font).
    pub fn new(bytes: Arc<Vec<u8>>, index: u32) -> Option<PairKerning> {
        let font = FontRef::from_index(&bytes, index).ok()?;
        let upem = f64::from(font.head().ok()?.units_per_em());
        if !(16.0..=16384.0).contains(&upem) {
            return None;
        }
        let mut lookups = Vec::new();
        if let Ok(gpos) = font.gpos()
            && let Ok(features) = gpos.feature_list()
        {
            let data = features.offset_data();
            for record in features.feature_records().iter().filter(|r| r.feature_tag() == Tag::new(b"kern")) {
                let Ok(feature) = record.feature(data) else { continue };
                for index in feature.lookup_list_indices() {
                    let index = index.get();
                    if !lookups.contains(&index) && lookups.len() < MAX_LOOKUPS {
                        lookups.push(index);
                    }
                }
            }
            lookups.sort_unstable();
        }
        let has_kern_table = font.kern().is_ok_and(|k| k.subtables().next().is_some());
        (!lookups.is_empty() || has_kern_table).then_some(PairKerning { bytes, index, upem, lookups, has_kern_table })
    }

    /// The adjustment between glyphs `left` and `right` in em (0 when the font doesn't kern them).
    pub fn glyphs(&self, left: GlyphId, right: GlyphId) -> f64 {
        let Ok(font) = FontRef::from_index(&self.bytes, self.index) else { return 0.0 };
        let units = if self.lookups.is_empty() { kern_table(&font, left, right) } else { gpos_pair(&font, &self.lookups, left, right) };
        let em = f64::from(units) / self.upem;
        if em.is_finite() { em } else { 0.0 }
    }

    /// The adjustment between characters `left` and `right` (their glyphs in the Unicode `cmap`).
    pub fn chars(&self, left: char, right: char) -> f64 {
        let Ok(font) = skrifa::FontRef::from_index(&self.bytes, self.index) else { return 0.0 };
        let map = font.charmap();
        match (map.map(left), map.map(right)) {
            (Some(a), Some(b)) => self.glyphs(a, b),
            _ => 0.0,
        }
    }

    /// The font's advance of `glyph` in em, for checks.
    pub fn advance(&self, glyph: GlyphId) -> Option<f64> {
        let font = skrifa::FontRef::from_index(&self.bytes, self.index).ok()?;
        let w = font.glyph_metrics(Size::unscaled(), LocationRef::default()).advance_width(glyph)?;
        Some(f64::from(w) / self.upem)
    }
}

/// The sum of the first matching pair adjustment (first glyph's x advance) in each lookup.
fn gpos_pair(font: &FontRef, lookups: &[u16], left: GlyphId, right: GlyphId) -> i32 {
    let Ok(gpos) = font.gpos() else { return 0 };
    let Ok(list) = gpos.lookup_list() else { return 0 };
    let mut total = 0i32;
    for &index in lookups {
        let Ok(lookup) = list.lookups().get(usize::from(index)) else { continue };
        let Ok(PositionSubtables::Pair(subtables)) = lookup.subtables() else { continue };
        for subtable in subtables.iter().take(MAX_SUBTABLES) {
            let Ok(subtable) = subtable else { continue };
            if let Some(v) = pair_value(&subtable, left, right) {
                total = total.saturating_add(v);
                break;
            }
        }
    }
    total
}

/// The pair's x advance adjustment in one pair-positioning subtable, `None` when it doesn't cover
/// the pair (so the next subtable is asked).
fn pair_value(subtable: &PairPos, left: GlyphId, right: GlyphId) -> Option<i32> {
    match subtable {
        PairPos::Format1(t) => {
            let index = t.coverage().ok()?.get(left)?;
            let set = t.pair_sets().get(usize::from(index)).ok()?;
            let records = set.pair_value_records();
            for record in records.iter() {
                let record = record.ok()?;
                if GlyphId::from(record.second_glyph()) == right {
                    return Some(i32::from(record.value_record1().x_advance().unwrap_or(0)));
                }
            }
            None
        }
        PairPos::Format2(t) => {
            t.coverage().ok()?.get(left)?;
            let class1 = t.class_def1().ok()?.get(left);
            let class2 = t.class_def2().ok()?.get(right);
            let row = t.class1_records().get(usize::from(class1)).ok()?;
            let cell = row.class2_records().get(usize::from(class2)).ok()?;
            Some(i32::from(cell.value_record1().x_advance().unwrap_or(0)))
        }
    }
}

/// The TrueType `kern` table's horizontal kerning for the pair (formats 0 and 2), summed.
fn kern_table(font: &FontRef, left: GlyphId, right: GlyphId) -> i32 {
    let Ok(kern) = font.kern() else { return 0 };
    let mut total = 0i32;
    for subtable in kern.subtables().take(MAX_SUBTABLES) {
        let Ok(subtable) = subtable else { continue };
        if !subtable.is_horizontal() || subtable.is_cross_stream() || subtable.is_variable() {
            continue;
        }
        let v = match subtable.kind() {
            Ok(SubtableKind::Format0(t)) => t.kerning(left, right),
            Ok(SubtableKind::Format2(t)) => t.kerning(left, right),
            _ => None,
        };
        total = total.saturating_add(v.unwrap_or(0));
    }
    total
}

/// How a PDF font's codes find their glyphs in its embedded program.
#[derive(Clone, Debug)]
enum Glyphs {
    /// Composite font: CID = glyph ID (`/CIDToGIDMap /Identity`, or a CFF/OpenType program).
    Identity,
    /// Composite font with a `/CIDToGIDMap` stream (two bytes per CID).
    Map(Arc<Vec<u8>>),
    /// Simple font: code → glyph ID.
    Simple(Box<[u16; 256]>),
}

/// Pair kerning of a PDF font's embedded program, by character code.
#[derive(Clone, Debug)]
pub struct CodeKerning {
    kerning: PairKerning,
    glyphs: Glyphs,
}

impl CodeKerning {
    /// The kerning of `font`'s embedded TrueType/OpenType program, `None` when it has no program,
    /// or none with kerning (subsets usually leave the tables out).
    pub fn of(doc: &Document, font: &Dict, metrics: &Metrics) -> Option<CodeKerning> {
        let bytes = Arc::new(crate::pdf::embedded_program(doc, font)?);
        let kerning = PairKerning::new(bytes.clone(), 0)?;
        let glyphs = if metrics.composite {
            let descendant = font
                .get(b"DescendantFonts")
                .map(|o| doc.resolve(o))
                .and_then(|a| a.as_array().and_then(|a| a.first().cloned()))
                .and_then(|d| doc.resolve(&d).as_dict().cloned())
                .unwrap_or_default();
            match descendant.get(b"CIDToGIDMap").map(|o| doc.resolve(o)).as_deref() {
                Some(Object::Stream(s)) => Glyphs::Map(Arc::new(s.decoded_within(1 << 20).ok()?)),
                _ => Glyphs::Identity,
            }
        } else {
            let font_ref = skrifa::FontRef::from_index(&bytes, 0).ok()?;
            let unicode = font_ref.charmap();
            let cmap = font_ref.cmap().ok();
            let mut table = Box::new([0u16; 256]);
            for (code, slot) in (0u32..).zip(table.iter_mut()) {
                let by_meaning = metrics.text_of(code).and_then(|t| {
                    let mut chars = t.chars();
                    match (chars.next(), chars.next()) {
                        (Some(c), None) => unicode.map(c),
                        _ => None,
                    }
                });
                let by_code = || cmap.as_ref().and_then(|c| c.map_codepoint(code).or_else(|| c.map_codepoint(code + 0xF000)));
                if let Some(g) = by_meaning.or_else(by_code) {
                    *slot = u16::try_from(g.to_u32()).unwrap_or(0);
                }
            }
            Glyphs::Simple(table)
        };
        Some(CodeKerning { kerning, glyphs })
    }

    fn glyph(&self, metrics: &Metrics, code: u32) -> Option<GlyphId> {
        let gid = match &self.glyphs {
            Glyphs::Identity => metrics.cid_of(code),
            Glyphs::Map(map) => {
                let at = usize::try_from(metrics.cid_of(code)).ok()?.checked_mul(2)?;
                let b = map.get(at..at.checked_add(2)?)?;
                u32::from(u16::from_be_bytes([b[0], b[1]]))
            }
            Glyphs::Simple(table) => u32::from(*table.get(usize::try_from(code).ok()?)?),
        };
        (gid != 0).then(|| GlyphId::new(gid))
    }

    /// The adjustment between codes `left` and `right` in em (0 when not kerned or unknown).
    pub fn pair(&self, metrics: &Metrics, left: u32, right: u32) -> f64 {
        match (self.glyph(metrics, left), self.glyph(metrics, right)) {
            (Some(a), Some(b)) => self.kerning.glyphs(a, b),
            _ => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal TrueType-flavoured sfnt with `head` and a format-0 `kern` table holding one pair.
    fn sfnt_with_kern(left: u16, right: u16, value: i16) -> Vec<u8> {
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut kern = Vec::new();
        kern.extend_from_slice(&0u16.to_be_bytes()); // version
        kern.extend_from_slice(&1u16.to_be_bytes()); // one subtable
        let mut sub = Vec::new();
        sub.extend_from_slice(&0u16.to_be_bytes()); // version
        sub.extend_from_slice(&(6u16 + 8 + 6).to_be_bytes()); // length
        sub.extend_from_slice(&0x0001u16.to_be_bytes()); // horizontal, format 0
        sub.extend_from_slice(&1u16.to_be_bytes()); // nPairs
        sub.extend_from_slice(&6u16.to_be_bytes()); // searchRange
        sub.extend_from_slice(&0u16.to_be_bytes()); // entrySelector
        sub.extend_from_slice(&0u16.to_be_bytes()); // rangeShift
        sub.extend_from_slice(&left.to_be_bytes());
        sub.extend_from_slice(&right.to_be_bytes());
        sub.extend_from_slice(&value.to_be_bytes());
        kern.extend_from_slice(&sub);
        let tables: [(&[u8; 4], Vec<u8>); 2] = [(b"head", head), (b"kern", kern)];
        let mut out = Vec::new();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        let mut offset = 12 + 16 * tables.len();
        let mut body = Vec::new();
        for (tag, data) in &tables {
            out.extend_from_slice(*tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut d = data.clone();
            while d.len() % 4 != 0 {
                d.push(0);
            }
            offset += d.len();
            body.extend_from_slice(&d);
        }
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn a_kern_table_pair_is_read_in_em() {
        let k = PairKerning::new(Arc::new(sfnt_with_kern(36, 57, -80)), 0).expect("has kerning");
        assert!((k.glyphs(GlyphId::new(36), GlyphId::new(57)) + 0.08).abs() < 1e-9);
        assert_eq!(k.glyphs(GlyphId::new(57), GlyphId::new(36)), 0.0);
    }

    #[test]
    fn fonts_without_kerning_or_garbage_have_none() {
        assert!(PairKerning::new(Arc::new(b"not a font".to_vec()), 0).is_none());
        let inter = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
        // Inter has GPOS kerning: "AV" (and "To") are set tighter than their advances.
        let k = PairKerning::new(Arc::new(inter.to_vec()), 0).expect("Inter kerns");
        assert!(k.chars('A', 'V') < -0.01, "{}", k.chars('A', 'V'));
        assert!(k.chars('T', 'o') < -0.01, "{}", k.chars('T', 'o'));
        assert_eq!(k.chars('l', 'l'), 0.0);
    }
}
