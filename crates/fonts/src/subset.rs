//! Embedded TrueType subsets for the glyphs an edit draws from a [`Face`] (the document's own font
//! installed here, or its open look-alike), in place of Type 3 outlines: a real font program holds
//! only the glyphs used, is hinted where the source is, is selected and copied like any other
//! text, and is what PDF/A expects.
//!
//! [`subset`] builds the program; [`embed_simple`] wraps it as a simple TrueType font (ISO 32000-2
//! §9.6.3) with one single-byte code per character, `/Widths` that agree with the program's `hmtx`
//! and a `/ToUnicode` CMap. Codes run from 1, and code `k` is glyph `k`; the program's symbolic
//! (3,0) and (1,0) `cmap` subtables say so, as §9.6.5.4 reads them, without an `/Encoding`.
//!
//! Two ways to build the program:
//! - **Copied**: every glyph comes unchanged from one static TrueType face (Carlito for Calibri,
//!   the installed font itself): the glyph data, its instructions and the hinting tables (`fpgm`,
//!   `prep`, `cvt `, `gasp`) are copied, composite glyphs bring their components, and the glyph ids
//!   are renumbered.
//! - **Drawn**: the glyphs are fitted to the original's advances, sheared for a missing italic, come
//!   from a variable font's instance or from several faces (a mixed-script line), or from CFF
//!   outlines. Each outline is drawn by skrifa with that transform at that instance and written as
//!   TrueType contours at 2000 units to the em (cubic curves become quadratic ones within a tenth of
//!   a unit). Such glyphs carry no instructions.
//!
//! Installed faces are embedded only when their OS/2 `fsType` allows a subset
//! ([`crate::faces::subset_embedding_allowed`]); look-alikes are openly licensed (OFL-1.1, Apache-2.0
//! or Bitstream Vera), which allows embedding whatever their `fsType` says.

use std::collections::HashMap;
use std::fmt::Write as _;

use pdfcraft_cos::{Dict, Document, Object, Stream};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::{TableProvider, types::Tag};
use skrifa::{FontRef, GlyphId, MetadataProvider};

use crate::faces::{Face, GlyphPlan, Source};

/// Codes (and glyphs besides `.notdef` and composite components) one simple font holds.
pub const MAX_CODES: usize = 254;
/// Glyphs a subset may hold, components included.
const MAX_GLYPHS: usize = 4096;
/// Points one drawn glyph may have.
const MAX_POINTS: usize = 20_000;
/// Units to the em of a drawn program: a multiple of 1000, so PDF widths stay exact.
const DRAWN_UPEM: u16 = 2000;

/// Why no subset was built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubsetError {
    /// An installed face whose OS/2 `fsType` forbids embedding a subset (the family named).
    NotPermitted(String),
    /// The glyphs can't be put into a TrueType program (what went wrong); Type 3 outlines can.
    Unsupported(String),
}

impl std::fmt::Display for SubsetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SubsetError::NotPermitted(family) => write!(f, "{family}'s licence (OS/2 fsType) does not allow embedding a subset of it"),
            SubsetError::Unsupported(why) => write!(f, "no TrueType subset: {why}"),
        }
    }
}

fn unsupported(why: &str) -> SubsetError {
    SubsetError::Unsupported(why.to_string())
}

/// One code of the subset: drawn as `plan` says, or empty (a space the face has no glyph for)
/// with `advance` em.
#[derive(Clone, Copy, Debug)]
pub struct SubsetGlyph<'a> {
    pub plan: Option<GlyphPlan<'a>>,
    pub advance: f64,
}

/// A built TrueType subset program and what its PDF font needs.
#[derive(Clone, Debug)]
pub struct Subset {
    pub program: Vec<u8>,
    pub upem: u16,
    /// Advance of code `k + 1` in font units (= its glyph `k + 1`'s `hmtx` advance).
    pub advances: Vec<u16>,
    /// The program's bounding box, font units.
    pub bbox: [i16; 4],
    pub ascent: f64,
    pub descent: f64,
    pub cap_height: f64,
    pub italic_angle: f64,
    /// Copied with the source's instructions (rather than drawn).
    pub hinted: bool,
    /// The PostScript-style name of the (primary) face.
    pub name: String,
}

/// The `fsType` rule for `face`: look-alikes always, installed faces when their OS/2 table allows a
/// subset (a face without an OS/2 table carries no restriction).
fn permitted(face: &Face) -> bool {
    if face.source == Source::LookAlike {
        return true;
    }
    face.font().is_some_and(|f| f.os2().map_or(true, |t| crate::faces::subset_embedding_allowed(t.fs_type())))
}

/// Builds the subset holding `glyphs` (code `k + 1` is `glyphs[k]`).
pub fn subset(glyphs: &[SubsetGlyph]) -> Result<Subset, SubsetError> {
    if glyphs.is_empty() || glyphs.len() > MAX_CODES {
        return Err(unsupported("the number of characters doesn't fit one simple font"));
    }
    if glyphs.iter().any(|g| !g.advance.is_finite() || !(0.0..=8.0).contains(&g.advance)) {
        return Err(unsupported("an advance is out of range"));
    }
    let planned: Vec<&GlyphPlan> = glyphs.iter().filter_map(|g| g.plan.as_ref()).collect();
    if let Some(p) = planned.iter().find(|p| !permitted(p.face)) {
        return Err(SubsetError::NotPermitted(p.face.family.clone()));
    }
    let primary = planned.first().map(|p| p.face);
    let copied = primary.filter(|face| planned.iter().all(|p| std::ptr::eq(p.face, *face) && p.sx == 1.0 && p.dx == 0.0) && copyable(face));
    match copied {
        Some(face) => copy(face, glyphs),
        None => draw(primary, glyphs),
    }
}

/// Whether `face`'s glyphs can be copied as they are: a TrueType face at its default instance,
/// unsheared.
fn copyable(face: &Face) -> bool {
    let Some(font) = face.font() else { return false };
    face.skew == 0.0
        && font.table_data(Tag::new(b"glyf")).is_some()
        && font.loca(None).is_ok()
        && face.location(&font).coords().iter().all(|c| c.to_bits() == 0)
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at.checked_add(1)?)?]))
}

fn put16(b: &mut [u8], at: usize, v: u16) -> Option<()> {
    let [hi, lo] = v.to_be_bytes();
    *b.get_mut(at)? = hi;
    *b.get_mut(at.checked_add(1)?)? = lo;
    Some(())
}

fn table<'a>(font: &FontRef<'a>, tag: &[u8; 4]) -> Option<&'a [u8]> {
    font.table_data(Tag::new(tag)).map(|d| d.as_bytes())
}

/// The face's metrics for the PDF descriptor, in `upem_out` units.
fn face_metrics(face: Option<&Face>, upem_out: u16) -> (f64, f64, f64, f64, String) {
    let k = f64::from(upem_out) / 1000.0;
    let Some((face, font)) = face.and_then(|f| Some((f, f.font()?))) else { return (800.0 * k, -200.0 * k, 700.0 * k, 0.0, String::new()) };
    let loc = face.location(&font);
    let m = font.metrics(Size::unscaled(), LocationRef::from(&loc));
    let k = f64::from(upem_out) / f64::from(m.units_per_em.max(1));
    let ascent = f64::from(m.ascent) * k;
    let cap = m.cap_height.map_or(ascent * 0.9, |c| f64::from(c) * k);
    let skew_angle = if face.skew != 0.0 { -face.skew.atan().to_degrees() } else { 0.0 };
    let angle = if m.italic_angle != 0.0 { f64::from(m.italic_angle) } else { skew_angle };
    let name = font
        .localized_strings(skrifa::string::StringId::POSTSCRIPT_NAME)
        .next()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| face.family.split(',').next().unwrap_or_default().to_string());
    (ascent, f64::from(m.descent) * k, cap, angle, name)
}

/// The copied program: glyph data, instructions and hinting tables taken from `face` as they are.
fn copy(face: &Face, glyphs: &[SubsetGlyph]) -> Result<Subset, SubsetError> {
    let font = face.font().ok_or_else(|| unsupported("the face can't be read"))?;
    let glyf = table(&font, b"glyf").ok_or_else(|| unsupported("no glyf table"))?;
    let loca = font.loca(None).map_err(|_| unsupported("no loca table"))?;
    let head = table(&font, b"head").filter(|h| h.len() >= 54).ok_or_else(|| unsupported("no head table"))?;
    let hhea = table(&font, b"hhea").filter(|h| h.len() >= 36).ok_or_else(|| unsupported("no hhea table"))?;
    let maxp = table(&font, b"maxp").filter(|h| h.len() >= 6).ok_or_else(|| unsupported("no maxp table"))?;
    let upem = be16(head, 18).filter(|u| (16..=16384).contains(u)).ok_or_else(|| unsupported("bad units per em"))?;
    let count = u32::from(be16(maxp, 4).unwrap_or(0));
    let metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
    // New glyph k (1..=N) shows code k; components follow.
    let mut order: Vec<Option<u32>> = vec![Some(0)];
    let mut advances = Vec::with_capacity(glyphs.len());
    for g in glyphs {
        match &g.plan {
            Some(p) if p.gid.to_u32() < count => {
                order.push(Some(p.gid.to_u32()));
                let adv = metrics.advance_width(p.gid).unwrap_or(0.0);
                advances.push(units(f64::from(adv))?);
            }
            Some(_) => return Err(unsupported("glyph id outside the font")),
            None => {
                order.push(None);
                advances.push(units(g.advance * f64::from(upem))?);
            }
        }
    }
    let mut new_of: HashMap<u32, u16> = HashMap::new();
    for (i, g) in order.iter().enumerate() {
        if let Some(g) = g {
            new_of.entry(*g).or_insert(u16::try_from(i).map_err(|_| unsupported("too many glyphs"))?);
        }
    }
    let mut data: Vec<Vec<u8>> = Vec::with_capacity(order.len());
    let mut i = 0usize;
    while let Some(entry) = order.get(i).copied() {
        let bytes = match entry {
            None => Vec::new(),
            Some(gid) => {
                let mut bytes = raw_glyph(glyf, &loca, gid)?.to_vec();
                if bytes.len() >= 10 && be16(&bytes, 0).is_some_and(|n| n & 0x8000 != 0) {
                    remap_components(&mut bytes, |old| {
                        if let Some(n) = new_of.get(&old) {
                            return Some(*n);
                        }
                        if old >= count || order.len() >= MAX_GLYPHS {
                            return None;
                        }
                        let n = u16::try_from(order.len()).ok()?;
                        order.push(Some(old));
                        new_of.insert(old, n);
                        Some(n)
                    })
                    .ok_or_else(|| unsupported("a composite glyph is malformed"))?;
                }
                bytes
            }
        };
        data.push(bytes);
        i = i.saturating_add(1);
    }
    // hmtx: the codes' advances (= the PDF widths), the source's for .notdef and components.
    let mut hmtx = Vec::with_capacity(order.len().saturating_mul(4));
    let mut bbox = [i16::MAX, i16::MAX, i16::MIN, i16::MIN];
    let (mut max_adv, mut min_lsb, mut min_rsb, mut max_extent) = (0u16, i16::MAX, i16::MAX, i16::MIN);
    for (i, (entry, bytes)) in order.iter().zip(&data).enumerate() {
        let adv = match i.checked_sub(1).and_then(|k| advances.get(k)) {
            Some(a) => *a,
            None => units(f64::from(entry.map_or(0.0, |g| metrics.advance_width(GlyphId::new(g)).unwrap_or(0.0))))?,
        };
        let glyph_box = glyph_bbox(bytes);
        let lsb = match (entry, glyph_box) {
            (Some(g), Some(_)) => metrics.left_side_bearing(GlyphId::new(*g)).map_or(0, |v| v.round().clamp(-32768.0, 32767.0) as i16),
            _ => 0,
        };
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&lsb.to_be_bytes());
        max_adv = max_adv.max(adv);
        if let Some(b) = glyph_box {
            bbox = [bbox[0].min(b[0]), bbox[1].min(b[1]), bbox[2].max(b[2]), bbox[3].max(b[3])];
            min_lsb = min_lsb.min(lsb);
            let width = i32::from(b[2]) - i32::from(b[0]);
            min_rsb = min_rsb.min(clamp16(i32::from(adv) - i32::from(lsb) - width));
            max_extent = max_extent.max(clamp16(i32::from(lsb) + width));
        }
    }
    if bbox[0] > bbox[2] {
        bbox = [0; 4];
        (min_lsb, min_rsb, max_extent) = (0, 0, 0);
    }
    let num = u16::try_from(order.len()).map_err(|_| unsupported("too many glyphs"))?;
    let (glyf_out, loca_out) = glyf_and_loca(&data)?;
    let mut head_out = head.get(..54).unwrap_or_default().to_vec();
    finish_head(&mut head_out, bbox);
    let mut hhea_out = hhea.get(..36).unwrap_or_default().to_vec();
    let _ = put16(&mut hhea_out, 10, max_adv);
    let _ = put16(&mut hhea_out, 12, min_lsb as u16);
    let _ = put16(&mut hhea_out, 14, min_rsb as u16);
    let _ = put16(&mut hhea_out, 16, max_extent as u16);
    let _ = put16(&mut hhea_out, 34, num);
    let mut maxp_out = maxp.get(..maxp.len().min(32)).unwrap_or_default().to_vec();
    let _ = put16(&mut maxp_out, 4, num);
    let mut post = post_table(table(&font, b"post"), 0.0, false);
    if post.len() < 32 {
        post = post_table(None, 0.0, false);
    }
    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"cmap", cmap_table(glyphs.len())?),
        (*b"glyf", glyf_out),
        (*b"head", head_out),
        (*b"hhea", hhea_out),
        (*b"hmtx", hmtx),
        (*b"loca", loca_out),
        (*b"maxp", maxp_out),
        (*b"post", post),
    ];
    let mut hinted = false;
    for tag in [b"cvt ", b"fpgm", b"prep", b"gasp"] {
        if let Some(t) = table(&font, tag).filter(|t| !t.is_empty() && t.len() <= 1 << 20) {
            hinted |= tag != b"gasp";
            tables.push((*tag, t.to_vec()));
        }
    }
    let (ascent, descent, cap_height, italic_angle, name) = face_metrics(Some(face), upem);
    Ok(Subset { program: sfnt(tables), upem, advances, bbox, ascent, descent, cap_height, italic_angle, hinted, name })
}

/// Glyph `gid`'s bytes in the source glyf table.
fn raw_glyph<'a>(glyf: &'a [u8], loca: &skrifa::raw::tables::loca::Loca, gid: u32) -> Result<&'a [u8], SubsetError> {
    let i = usize::try_from(gid).map_err(|_| unsupported("glyph id"))?;
    let (Some(a), Some(b)) = (loca.get_raw(i), loca.get_raw(i.saturating_add(1))) else { return Err(unsupported("glyph outside loca")) };
    glyf.get(a as usize..b as usize).ok_or_else(|| unsupported("glyph outside glyf"))
}

fn clamp16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

fn units(v: f64) -> Result<u16, SubsetError> {
    let r = v.round();
    if r.is_finite() && (0.0..=65535.0).contains(&r) { Ok(r as u16) } else { Err(unsupported("an advance doesn't fit the font")) }
}

/// A glyph's box from its header, if it has an outline.
fn glyph_bbox(bytes: &[u8]) -> Option<[i16; 4]> {
    if bytes.len() < 10 {
        return None;
    }
    let v = |at| be16(bytes, at).map(|v| v as i16);
    Some([v(2)?, v(4)?, v(6)?, v(8)?])
}

/// Rewrites the component glyph ids of a composite glyph through `map` (ISO/IEC 14496-22 §5.3.3.3).
fn remap_components(bytes: &mut [u8], mut map: impl FnMut(u32) -> Option<u16>) -> Option<()> {
    let mut pos = 10usize;
    for _ in 0..1024 {
        let flags = be16(bytes, pos)?;
        let old = be16(bytes, pos.checked_add(2)?)?;
        put16(bytes, pos.checked_add(2)?, map(u32::from(old))?)?;
        let args = if flags & 0x0001 != 0 { 4 } else { 2 };
        let transform = if flags & 0x0008 != 0 {
            2
        } else if flags & 0x0040 != 0 {
            4
        } else if flags & 0x0080 != 0 {
            8
        } else {
            0
        };
        pos = pos.checked_add(4 + args + transform)?;
        if pos > bytes.len() {
            return None;
        }
        if flags & 0x0020 == 0 {
            return Some(());
        }
    }
    None
}

/// The glyf table (each glyph padded to four bytes) and its long loca.
fn glyf_and_loca(data: &[Vec<u8>]) -> Result<(Vec<u8>, Vec<u8>), SubsetError> {
    let mut glyf = Vec::new();
    let mut loca = Vec::with_capacity(data.len().saturating_add(1).saturating_mul(4));
    for g in data {
        loca.extend_from_slice(&u32::try_from(glyf.len()).map_err(|_| unsupported("glyf too large"))?.to_be_bytes());
        glyf.extend_from_slice(g);
        while glyf.len() % 4 != 0 {
            glyf.push(0);
        }
    }
    loca.extend_from_slice(&u32::try_from(glyf.len()).map_err(|_| unsupported("glyf too large"))?.to_be_bytes());
    Ok((glyf, loca))
}

/// A head table with long loca offsets, `bbox`, and the checksum adjustment cleared (set by [`sfnt`]).
fn finish_head(head: &mut [u8], bbox: [i16; 4]) {
    if let Some(adj) = head.get_mut(8..12) {
        adj.copy_from_slice(&[0; 4]);
    }
    for (i, v) in bbox.iter().enumerate() {
        let _ = put16(head, 36 + 2 * i, *v as u16);
    }
    let _ = put16(head, 50, 1);
}

/// A version 3 post table (no glyph names), keeping the source's angle, underline and pitch.
fn post_table(source: Option<&[u8]>, italic_angle: f64, fixed: bool) -> Vec<u8> {
    let mut post = vec![0u8; 32];
    match source.and_then(|s| s.get(4..16)) {
        Some(kept) => {
            if let Some(dst) = post.get_mut(4..16) {
                dst.copy_from_slice(kept);
            }
        }
        None => {
            let angle = (italic_angle * 65536.0).round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            if let Some(dst) = post.get_mut(4..8) {
                dst.copy_from_slice(&angle.to_be_bytes());
            }
            let _ = put16(&mut post, 8, (-150i16) as u16);
            let _ = put16(&mut post, 10, 100);
            if let Some(dst) = post.get_mut(12..16) {
                dst.copy_from_slice(&u32::from(fixed).to_be_bytes());
            }
        }
    }
    if let Some(v) = post.get_mut(0..4) {
        v.copy_from_slice(&0x0003_0000u32.to_be_bytes());
    }
    post
}

/// cmap: (1,0) format 6 and (3,0) format 4, mapping code `k` (and U+F000 + `k`) to glyph `k`.
fn cmap_table(codes: usize) -> Result<Vec<u8>, SubsetError> {
    let n = u16::try_from(codes).ok().filter(|n| (1..=255).contains(n)).ok_or_else(|| unsupported("code count"))?;
    let mut mac = Vec::new();
    for v in [6u16, 10 + 2 * n, 0, 1, n] {
        mac.extend_from_slice(&v.to_be_bytes());
    }
    for k in 1..=n {
        mac.extend_from_slice(&k.to_be_bytes());
    }
    let mut win = Vec::new();
    // Two segments: U+F001..U+F000+n → 1..n (delta 0x1000 wraps U+F000 + k to k), and the final U+FFFF.
    for v in [4u16, 32, 0, 4, 4, 1, 0, 0xF000 + n, 0xFFFF, 0, 0xF001, 0xFFFF, 0x1000, 1, 0, 0] {
        win.extend_from_slice(&v.to_be_bytes());
    }
    let mut out = Vec::new();
    for v in [0u16, 2, 1, 0] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend_from_slice(&20u32.to_be_bytes());
    for v in [3u16, 0] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend_from_slice(&(20u32 + mac.len() as u32).to_be_bytes());
    out.extend_from_slice(&mac);
    out.extend_from_slice(&win);
    Ok(out)
}

fn checksum(data: &[u8]) -> u32 {
    data.chunks(4).fold(0u32, |sum, c| {
        let mut word = [0u8; 4];
        for (d, s) in word.iter_mut().zip(c) {
            *d = *s;
        }
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

/// The font file: the table directory (tags sorted), the tables padded to four bytes, and head's
/// checksum adjustment.
fn sfnt(mut tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|t| t.0);
    let n = tables.len() as u16;
    let mut pow = 1u16;
    let mut selector = 0u16;
    while pow.saturating_mul(2) <= n {
        pow = pow.saturating_mul(2);
        selector = selector.saturating_add(1);
    }
    let range = pow.saturating_mul(16);
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    for v in [n, range, selector, n.saturating_mul(16).saturating_sub(range)] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    let mut offset = 12 + 16 * tables.len();
    let mut head_at = None;
    for (tag, data) in &tables {
        if tag == b"head" {
            head_at = Some(offset);
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(data).to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += data.len().div_ceil(4) * 4;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    if let Some(at) = head_at {
        let adjust = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
        if let Some(dst) = out.get_mut(at + 8..at + 12) {
            dst.copy_from_slice(&adjust.to_be_bytes());
        }
    }
    out
}

/// Collects one glyph's outline as TrueType contours in output units: x scaled by `sx`, sheared by
/// `skew` and moved by `dx`, every point scaled by `scale`.
struct ContourPen {
    scale: f64,
    sx: f64,
    skew: f64,
    dx: f64,
    contours: Vec<Vec<(f64, f64, bool)>>,
    last: (f64, f64),
    points: usize,
}

impl ContourPen {
    fn pt(&self, x: f32, y: f32) -> (f64, f64) {
        let (x, y) = (f64::from(x) * self.scale, f64::from(y) * self.scale);
        (x * self.sx + y * self.skew + self.dx, y)
    }

    fn push(&mut self, p: (f64, f64), on: bool) {
        self.points = self.points.saturating_add(1);
        if self.points > MAX_POINTS {
            return;
        }
        if let Some(c) = self.contours.last_mut() {
            c.push((p.0, p.1, on));
        }
        if on {
            self.last = p;
        }
    }
}

impl OutlinePen for ContourPen {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        self.contours.push(Vec::new());
        self.push(p, true);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        self.push(p, true);
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (c, p) = (self.pt(cx, cy), self.pt(x, y));
        self.push(c, false);
        self.push(p, true);
    }

    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        let p0 = self.last;
        let (p1, p2, p3) = (self.pt(c0x, c0y), self.pt(c1x, c1y), self.pt(x, y));
        for (c, p) in cubic_to_quads(p0, p1, p2, p3) {
            self.push(c, false);
            self.push(p, true);
        }
    }

    fn close(&mut self) {}
}

/// Quadratic pieces (control, end) within a tenth of a unit of a cubic curve: the curve is cut into
/// equal parameter steps, each replaced by the quadratic through its ends whose control point is
/// the mean of the two the cubic's tangents give (error ≈ √3/36 · |third difference| / n³).
fn cubic_to_quads(p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), p3: (f64, f64)) -> Vec<((f64, f64), (f64, f64))> {
    let d = (p3.0 - 3.0 * p2.0 + 3.0 * p1.0 - p0.0, p3.1 - 3.0 * p2.1 + 3.0 * p1.1 - p0.1);
    let err = (d.0 * d.0 + d.1 * d.1).sqrt() * 3f64.sqrt() / 36.0;
    let n = if err.is_finite() { (err / 0.1).cbrt().ceil().clamp(1.0, 16.0) as usize } else { 1 };
    let at = |t: f64| {
        let u = 1.0 - t;
        let (a, b, c, e) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
        (a * p0.0 + b * p1.0 + c * p2.0 + e * p3.0, a * p0.1 + b * p1.1 + c * p2.1 + e * p3.1)
    };
    let tangent = |t: f64| {
        let u = 1.0 - t;
        let (a, b, c) = (3.0 * u * u, 6.0 * u * t, 3.0 * t * t);
        (a * (p1.0 - p0.0) + b * (p2.0 - p1.0) + c * (p3.0 - p2.0), a * (p1.1 - p0.1) + b * (p2.1 - p1.1) + c * (p3.1 - p2.1))
    };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (t0, t1) = (i as f64 / n as f64, (i + 1) as f64 / n as f64);
        let h = (t1 - t0) / 3.0;
        let (a, b) = (at(t0), at(t1));
        let (ta, tb) = (tangent(t0), tangent(t1));
        // Control points of the piece as a cubic, then the quadratic's control between them.
        let c1 = (a.0 + ta.0 * h, a.1 + ta.1 * h);
        let c2 = (b.0 - tb.0 * h, b.1 - tb.1 * h);
        let q = ((3.0 * (c1.0 + c2.0) - a.0 - b.0) / 4.0, (3.0 * (c1.1 + c2.1) - a.1 - b.1) / 4.0);
        out.push((q, b));
    }
    out
}

/// One TrueType contour: points (x, y, on curve) in font units.
type Contour = Vec<(i32, i32, bool)>;

/// A simple glyph (ISO/IEC 14496-22 §5.3.3.2) from contours in font units, without instructions.
/// `None` when a coordinate doesn't fit 16 bits.
fn encode_simple(contours: &[Contour]) -> Option<(Vec<u8>, [i16; 4])> {
    let contours: Vec<&Contour> = contours.iter().filter(|c| !c.is_empty()).collect();
    if contours.is_empty() {
        return Some((Vec::new(), [0; 4]));
    }
    let all = || contours.iter().flat_map(|c| c.iter());
    let fit = |v: i32| i16::try_from(v).ok();
    let bbox = [fit(all().map(|p| p.0).min()?)?, fit(all().map(|p| p.1).min()?)?, fit(all().map(|p| p.0).max()?)?, fit(all().map(|p| p.1).max()?)?];
    let mut out = Vec::new();
    out.extend_from_slice(&i16::try_from(contours.len()).ok()?.to_be_bytes());
    for v in bbox {
        out.extend_from_slice(&v.to_be_bytes());
    }
    let mut end = 0usize;
    for c in &contours {
        end = end.checked_add(c.len())?;
        out.extend_from_slice(&u16::try_from(end.checked_sub(1)?).ok()?.to_be_bytes());
    }
    out.extend_from_slice(&0u16.to_be_bytes());
    let (mut flags, mut xs, mut ys) = (Vec::new(), Vec::new(), Vec::new());
    let (mut px, mut py) = (0i32, 0i32);
    for &(x, y, on) in all() {
        let mut f = u8::from(on);
        for (delta, short, same, bytes) in [(x - px, 0x02u8, 0x10u8, &mut xs), (y - py, 0x04, 0x20, &mut ys)] {
            if delta == 0 {
                f |= same;
            } else if delta.unsigned_abs() <= 255 {
                f |= short | if delta > 0 { same } else { 0 };
                bytes.push(delta.unsigned_abs() as u8);
            } else {
                bytes.extend_from_slice(&i16::try_from(delta).ok()?.to_be_bytes());
            }
        }
        flags.push(f);
        (px, py) = (x, y);
    }
    let mut i = 0usize;
    while let Some(&f) = flags.get(i) {
        let mut run = 0usize;
        while run < 255 && flags.get(i + 1 + run) == Some(&f) {
            run += 1;
        }
        if run > 0 {
            out.push(f | 0x08);
            out.push(run as u8);
        } else {
            out.push(f);
        }
        i += 1 + run;
    }
    out.extend_from_slice(&xs);
    out.extend_from_slice(&ys);
    Some((out, bbox))
}

/// A glyph `plan` draws, as TrueType contours at [`DRAWN_UPEM`].
fn drawn_glyph(plan: &GlyphPlan) -> Result<Vec<Contour>, SubsetError> {
    let face = plan.face;
    let font = face.font().ok_or_else(|| unsupported("the face can't be read"))?;
    let loc = face.location(&font);
    let loc = LocationRef::from(&loc);
    let upem = f64::from(font.metrics(Size::unscaled(), loc).units_per_em.max(1));
    let k = f64::from(DRAWN_UPEM) / 1000.0;
    let mut pen = ContourPen {
        scale: f64::from(DRAWN_UPEM) / upem,
        sx: plan.sx,
        skew: face.skew,
        dx: plan.dx * k,
        contours: Vec::new(),
        last: (0.0, 0.0),
        points: 0,
    };
    if let Some(glyph) = font.outline_glyphs().get(plan.gid) {
        glyph.draw(DrawSettings::unhinted(Size::unscaled(), loc), &mut pen).map_err(|_| unsupported("an outline can't be drawn"))?;
    }
    if pen.points > MAX_POINTS {
        return Err(unsupported("a glyph is too complex"));
    }
    let round = |v: f64| if v.is_finite() { v.round().clamp(-40_000.0, 40_000.0) as i32 } else { 0 };
    Ok(pen
        .contours
        .into_iter()
        .map(|c| {
            let mut pts: Vec<(i32, i32, bool)> = c.into_iter().map(|(x, y, on)| (round(x), round(y), on)).collect();
            // The closing point repeats the first: TrueType contours close themselves.
            if pts.len() > 1 && pts.first() == pts.last() {
                pts.pop();
            }
            pts
        })
        .filter(|c| !c.is_empty())
        .collect())
}

/// The drawn program: every glyph drawn from its plan at [`DRAWN_UPEM`] units to the em; the
/// metrics come from `primary` (none when every glyph is an empty space).
fn draw(primary: Option<&Face>, glyphs: &[SubsetGlyph]) -> Result<Subset, SubsetError> {
    let mut data = vec![Vec::new()];
    let mut hmtx = vec![0u8; 4];
    let mut advances = Vec::with_capacity(glyphs.len());
    let mut bbox = [i16::MAX, i16::MAX, i16::MIN, i16::MIN];
    let (mut max_adv, mut min_lsb, mut min_rsb, mut max_extent) = (0u16, i16::MAX, i16::MAX, i16::MIN);
    let (mut max_points, mut max_contours) = (0usize, 0usize);
    for g in glyphs {
        let adv = units(g.advance * f64::from(DRAWN_UPEM))?;
        let contours = match &g.plan {
            Some(p) => drawn_glyph(p)?,
            None => Vec::new(),
        };
        max_points = max_points.max(contours.iter().map(Vec::len).sum());
        max_contours = max_contours.max(contours.len());
        let (bytes, b) = encode_simple(&contours).ok_or_else(|| unsupported("a glyph's coordinates don't fit"))?;
        let lsb = if bytes.is_empty() { 0 } else { b[0] };
        if !bytes.is_empty() {
            bbox = [bbox[0].min(b[0]), bbox[1].min(b[1]), bbox[2].max(b[2]), bbox[3].max(b[3])];
            min_lsb = min_lsb.min(lsb);
            min_rsb = min_rsb.min(clamp16(i32::from(adv) - i32::from(b[2])));
            max_extent = max_extent.max(b[2]);
        }
        max_adv = max_adv.max(adv);
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&lsb.to_be_bytes());
        advances.push(adv);
        data.push(bytes);
    }
    if bbox[0] > bbox[2] {
        bbox = [0; 4];
        (min_lsb, min_rsb, max_extent) = (0, 0, 0);
    }
    let num = u16::try_from(data.len()).map_err(|_| unsupported("too many glyphs"))?;
    let (ascent, descent, cap_height, italic_angle, name) = face_metrics(primary, DRAWN_UPEM);
    let (glyf, loca) = glyf_and_loca(&data)?;
    let mut head = vec![0u8; 54];
    for (at, v) in [(0usize, 1u16), (4, 1), (12, 0x5F0F), (14, 0x3CF5), (16, 0x0003), (18, DRAWN_UPEM), (46, 8), (48, 2)] {
        let _ = put16(&mut head, at, v);
    }
    finish_head(&mut head, bbox);
    let mut hhea = vec![0u8; 36];
    let a16 = |v: f64| v.round().clamp(-32768.0, 32767.0) as i16 as u16;
    for (at, v) in [
        (0usize, 1u16),
        (4, a16(ascent)),
        (6, a16(descent)),
        (10, max_adv),
        (12, min_lsb as u16),
        (14, min_rsb as u16),
        (16, max_extent as u16),
        (18, 1),
        (34, num),
    ] {
        let _ = put16(&mut hhea, at, v);
    }
    let mut maxp = vec![0u8; 32];
    let max_points = u16::try_from(max_points).map_err(|_| unsupported("too many points"))?;
    let max_contours = u16::try_from(max_contours).map_err(|_| unsupported("too many contours"))?;
    for (at, v) in [(0usize, 1u16), (4, num), (6, max_points), (8, max_contours), (14, 2)] {
        let _ = put16(&mut maxp, at, v);
    }
    let tables = vec![
        (*b"cmap", cmap_table(glyphs.len())?),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
        (*b"post", post_table(None, italic_angle, false)),
    ];
    Ok(Subset { program: sfnt(tables), upem: DRAWN_UPEM, advances, bbox, ascent, descent, cap_height, italic_angle, hinted: false, name })
}

/// A subset tag (six capitals) from the program's bytes, so the same subset gets the same name.
fn tag(program: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in program {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    (0..6)
        .map(|_| {
            let c = char::from(b'A' + (h % 26) as u8);
            h /= 26;
            c
        })
        .collect()
}

fn unicode_hex(s: &str) -> String {
    s.encode_utf16().map(|u| format!("{u:04X}")).collect()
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
    if texts.len() != subset.advances.len() || texts.is_empty() || texts.len() > MAX_CODES || texts.iter().any(|t| t.is_empty() || t.len() > 64) {
        return Err(unsupported("codes and glyphs disagree"));
    }
    let upem = f64::from(subset.upem.max(1));
    let k = 1000.0 / upem;
    let widths: Vec<f64> = subset.advances.iter().map(|a| (f64::from(*a) * k * 1000.0).round() / 1000.0).collect();
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /PCEdUnicode def\n/CMapType 2 def\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n",
    );
    for (block_index, block) in texts.chunks(100).enumerate() {
        let _ = writeln!(cmap, "{} beginbfchar", block.len());
        for (i, t) in block.iter().enumerate() {
            let _ = writeln!(cmap, "<{:02X}> <{}>", block_index * 100 + i + 1, unicode_hex(t));
        }
        cmap.push_str("endbfchar\n");
    }
    cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    let clean: String = subset.name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(56).collect();
    let base = format!("{}+{}", tag(&subset.program), if clean.is_empty() { "PCEdFont" } else { clean.as_str() });
    let mut file = Dict::new();
    file.set(b"Length1".to_vec(), Object::Int(subset.program.len() as i64));
    let file = doc.add(Object::Stream(Stream::flate(file, &subset.program)));
    let mut descriptor = Dict::new();
    descriptor.set(b"Type".to_vec(), Object::name("FontDescriptor"));
    descriptor.set(b"FontName".to_vec(), Object::name(&base));
    // Symbolic (bit 3): codes select glyphs through the program's (3,0) cmap; italic (bit 7).
    descriptor.set(b"Flags".to_vec(), Object::Int(if subset.italic_angle != 0.0 { 4 | 64 } else { 4 }));
    descriptor.set(b"FontBBox".to_vec(), Object::Array(subset.bbox.iter().map(|v| Object::Int((f64::from(*v) * k).round() as i64)).collect()));
    let real = |v: f64| Object::Real((v * 1000.0).round() / 1000.0);
    descriptor.set(b"ItalicAngle".to_vec(), real(subset.italic_angle));
    descriptor.set(b"Ascent".to_vec(), real(subset.ascent * k));
    descriptor.set(b"Descent".to_vec(), real(subset.descent * k));
    descriptor.set(b"CapHeight".to_vec(), real(subset.cap_height * k));
    descriptor.set(b"StemV".to_vec(), Object::Int(80));
    descriptor.set(b"FontFile2".to_vec(), Object::Ref(file));
    let descriptor = doc.add(Object::Dict(descriptor));
    let to_unicode = doc.add(Object::Stream(Stream::flate(Dict::new(), cmap.as_bytes())));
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

#[cfg(test)]
mod tests;
