//! Embedded TrueType subsets for the glyphs an edit draws from a [`Face`] (the document's own font
//! installed here, or its open look-alike), in place of Type 3 outlines: a real font program holds
//! only the glyphs used, is hinted where the source is, is selected and copied like any other
//! text, and is what PDF/A expects.
//!
//! [`subset_as`] builds the program; [`embed_simple`] wraps it as a simple TrueType font (ISO 32000-2
//! §9.6.3) with one single-byte code per character, `/Widths` that agree with the program's `hmtx`
//! and a `/ToUnicode` CMap. Codes run from 1, and code `k` is glyph `k`; the program's one symbolic
//! (3,0) `cmap` subtable says so, as §9.6.5.4 reads it, without an `/Encoding` (PDF/A-1 asks for
//! exactly one subtable, PDF/A-2 for the (3,0) one or exactly one). More than [`MAX_CODES`]
//! characters take a CIDFontType2 with `Identity-H` ([`Layout::Cid`], [`embed_cid`]): two-byte
//! codes that are the glyph ids.
//!
//! Two ways to build the program:
//! - **Copied**: every glyph comes unchanged from one static TrueType face (Carlito for Calibri,
//!   the installed font itself): the glyph data, its instructions and the hinting tables (`fpgm`,
//!   `prep`, `cvt `, `gasp`) are copied, composite glyphs bring their components, and the glyph ids
//!   are renumbered.
//! - **Drawn**: the glyphs are fitted to the original's advances, sheared for a missing italic, come
//!   from a variable font's instance or from several faces (a mixed-script line), from CFF
//!   outlines or from flattened outlines ([`SubsetGlyph::outline`]). Each outline is drawn by skrifa
//!   with that transform at that instance and written as TrueType contours at 2000 units to the em
//!   (cubic curves become quadratic ones within a tenth of a unit). Such glyphs carry no instructions.
//!
//! A subset can grow: [`Existing::parse`] reads back a program this module wrote, and [`extend`]
//! returns it with more codes after the ones it has, so earlier text keeps its codes and its look
//! ([`update_simple`] rewrites the font object). The program records the style it draws
//! ([`style_key`]) in `head.created`, so only a font of the same face, instance and shear is
//! extended.
//!
//! Installed faces are embedded only when their OS/2 `fsType` allows a subset
//! ([`crate::faces::subset_embedding_allowed`]); look-alikes are openly licensed (OFL-1.1, Apache-2.0
//! or Bitstream Vera), which allows embedding whatever their `fsType` says.

use std::collections::HashMap;

use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::{TableProvider, types::Tag};
use skrifa::{FontRef, GlyphId, MetadataProvider};

use crate::faces::{Face, GlyphPlan, Source};

mod embed;

pub use embed::{Embedded, audit, embed_cid, embed_cid_vertical, embed_simple, open_embedded, update_simple};

/// Codes (and glyphs besides `.notdef` and composite components) one simple font holds.
pub const MAX_CODES: usize = 254;
/// Codes one CID font holds.
pub const MAX_CID_CODES: usize = 6000;
/// Glyphs a subset may hold, components included.
const MAX_GLYPHS: usize = 8192;
/// Points one drawn glyph may have.
const MAX_POINTS: usize = 20_000;
/// Units to the em of a drawn program: a multiple of 1000, so PDF widths stay exact.
const DRAWN_UPEM: u16 = 2000;
/// `head.modified` of a program this module wrote ("PCEdSUB1"); `head.created` holds its style key.
const MAGIC: u64 = 0x5043_4564_5355_4231;

/// How a subset's codes reach its glyphs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// A simple TrueType font: one byte per code, a symbolic (3,0) `cmap`.
    Simple,
    /// A CIDFontType2 with `Identity-H`: two bytes per code, the code is the glyph id (no `cmap`).
    Cid,
}

impl Layout {
    fn max_codes(self) -> usize {
        match self {
            Layout::Simple => MAX_CODES,
            Layout::Cid => MAX_CID_CODES,
        }
    }
}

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

/// One code of the subset: drawn as `plan` says, from flattened `contours`, or empty (a space the
/// face has no glyph for) with `advance` em.
#[derive(Clone, Copy, Debug)]
pub struct SubsetGlyph<'a> {
    pub plan: Option<GlyphPlan<'a>>,
    pub advance: f64,
    /// Outline polygons in em (baseline at y = 0), used instead of `plan`.
    pub contours: Option<&'a [Vec<[f64; 2]>]>,
}

impl<'a> SubsetGlyph<'a> {
    /// The glyph `plan` draws, with the advance it takes.
    pub fn planned(plan: GlyphPlan<'a>) -> Self {
        SubsetGlyph { plan: Some(plan), advance: plan.advance, contours: None }
    }

    /// No outline, `advance` em wide.
    pub fn empty(advance: f64) -> Self {
        SubsetGlyph { plan: None, advance, contours: None }
    }

    /// Flattened outlines (em units) that advance `advance` em.
    pub fn outline(contours: &'a [Vec<[f64; 2]>], advance: f64) -> Self {
        SubsetGlyph { plan: None, advance, contours: Some(contours) }
    }
}

/// The design a subset carries: it names the font, gives its metrics and, with the face's
/// variation and shear, is what [`style_key`] identifies.
#[derive(Clone, Copy, Debug, Default)]
pub struct Style<'a> {
    pub face: Option<&'a Face>,
    /// The font's name when there is no face to name it (outlines from elsewhere).
    pub name: Option<&'a str>,
}

impl<'a> Style<'a> {
    pub fn of(face: &'a Face) -> Self {
        Style { face: Some(face), name: None }
    }

    pub fn named(name: &'a str) -> Self {
        Style { face: None, name: Some(name) }
    }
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
    /// The weight the design draws at (100 to 900), written as the descriptor's `/FontWeight`.
    pub weight: f64,
    /// Copied with the source's instructions (rather than drawn).
    pub hinted: bool,
    /// The PostScript-style name of the (primary) face.
    pub name: String,
    /// [`style_key`] of the design, as recorded in the program.
    pub key: u64,
    pub layout: Layout,
}

/// The `fsType` rule for `face`: look-alikes always, installed faces when their OS/2 table allows a
/// subset (a face without an OS/2 table carries no restriction).
fn permitted(face: &Face) -> bool {
    if face.source == Source::LookAlike {
        return true;
    }
    face.font().is_some_and(|f| f.os2().map_or(true, |t| crate::faces::subset_embedding_allowed(t.fs_type())))
}

fn fnv(mut h: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Identifies the design `style` draws: the face's PostScript name, variation coordinates and
/// shear. Two subsets with one key draw a character the same way at one advance.
pub fn style_key(style: &Style) -> u64 {
    let (_, _, _, _, name) = style_info(style, 1000);
    let mut h = fnv(0xcbf2_9ce4_8422_2325, name.as_bytes());
    if let Some(face) = style.face {
        if let Some(font) = face.font() {
            for c in face.location(&font).coords() {
                h = fnv(h, &c.to_bits().to_be_bytes());
            }
        }
        h = fnv(h, &face.skew.to_bits().to_be_bytes());
        h = fnv(h, &[u8::from(face.source == Source::LookAlike)]);
    }
    h
}

fn check_glyphs(layout: Layout, glyphs: &[SubsetGlyph]) -> Result<(), SubsetError> {
    if glyphs.is_empty() || glyphs.len() > layout.max_codes() {
        return Err(unsupported("the number of characters doesn't fit one font"));
    }
    if glyphs.iter().any(|g| !g.advance.is_finite() || !(0.0..=8.0).contains(&g.advance)) {
        return Err(unsupported("an advance is out of range"));
    }
    if let Some(p) = glyphs.iter().filter_map(|g| g.plan.as_ref()).find(|p| !permitted(p.face)) {
        return Err(SubsetError::NotPermitted(p.face.family.clone()));
    }
    Ok(())
}

/// Builds the subset holding `glyphs` (code `k + 1` is `glyphs[k]`), named after the face of the
/// first glyph that has one.
pub fn subset(glyphs: &[SubsetGlyph]) -> Result<Subset, SubsetError> {
    let face = glyphs.iter().find_map(|g| g.plan.as_ref()).map(|p| p.face);
    subset_as(&Style { face, name: None }, Layout::Simple, glyphs)
}

/// [`subset`] named and measured after `style`, with the codes laid out as `layout` says.
pub fn subset_as(style: &Style, layout: Layout, glyphs: &[SubsetGlyph]) -> Result<Subset, SubsetError> {
    check_glyphs(layout, glyphs)?;
    let planned: Vec<&GlyphPlan> = glyphs.iter().filter_map(|g| g.plan.as_ref()).collect();
    let all_planned_or_empty = glyphs.iter().all(|g| g.contours.is_none());
    let primary = planned.first().map(|p| p.face);
    let copied = primary
        .filter(|face| all_planned_or_empty && planned.iter().all(|p| std::ptr::eq(p.face, *face) && p.sx == 1.0 && p.dx == 0.0) && copyable(face));
    let style = &Style { face: style.face.or(primary), name: style.name };
    let key = style_key(style);
    match copied {
        Some(face) => {
            let font = face.font().ok_or_else(|| unsupported("the face can't be read"))?;
            let source = CopySource::new(&font)?;
            let mut order = vec![Slot::Src(0)];
            for g in glyphs {
                order.push(match &g.plan {
                    Some(p) => {
                        if p.gid.to_u32() >= source.count {
                            return Err(unsupported("glyph id outside the font"));
                        }
                        Slot::Src(p.gid.to_u32())
                    }
                    None => Slot::Empty(units(g.advance * f64::from(source.upem))?),
                });
            }
            let templates = source_templates(&font)?;
            let built = build_glyphs(order, None, 0, Some(&source))?;
            finish(layout, source.upem, built, glyphs.len(), templates, key, style)
        }
        None => {
            let mut order = vec![Slot::Empty(0)];
            for g in glyphs {
                order.push(drawn_slot(g, DRAWN_UPEM)?);
            }
            let (ascent, descent, _, italic_angle, _) = style_info(style, DRAWN_UPEM);
            let templates = drawn_templates(DRAWN_UPEM, ascent, descent, italic_angle);
            let built = build_glyphs(order, None, 0, None)?;
            finish(layout, DRAWN_UPEM, built, glyphs.len(), templates, key, style)
        }
    }
}

/// A program written by this module, read back so it can be extended: its glyphs, metrics and
/// the tables that make up the rest.
#[derive(Clone, Debug)]
pub struct Existing {
    key: u64,
    upem: u16,
    codes: usize,
    glyphs: Vec<Vec<u8>>,
    advances: Vec<u16>,
    lsbs: Vec<i16>,
    templates: Templates,
}

impl Existing {
    /// Reads `program`, which has `codes` codes (glyphs 1 to `codes`). `None` for anything this
    /// module did not write: a program without its mark, or with another layout.
    pub fn parse(program: &[u8], codes: usize) -> Option<Existing> {
        if program.len() > 8 << 20 || codes == 0 || codes > MAX_CODES {
            return None;
        }
        let font = FontRef::new(program).ok()?;
        let head = table(&font, b"head").filter(|h| h.len() >= 54)?;
        let (created, modified) = (be64(head, 20)?, be64(head, 28)?);
        if modified != MAGIC || be16(head, 50)? != 1 {
            return None;
        }
        let upem = be16(head, 18).filter(|u| (16..=16384).contains(u))?;
        let hhea = table(&font, b"hhea").filter(|h| h.len() >= 36)?;
        let maxp = table(&font, b"maxp").filter(|h| h.len() >= 6)?;
        let post = table(&font, b"post").filter(|h| h.len() >= 32)?;
        let count = usize::from(be16(maxp, 4)?);
        if count <= codes || count > MAX_GLYPHS {
            return None;
        }
        let glyf = table(&font, b"glyf")?;
        let loca = font.loca(None).ok()?;
        let metrics = font.glyph_metrics(Size::unscaled(), LocationRef::default());
        let mut glyphs = Vec::with_capacity(count);
        let mut advances = Vec::with_capacity(count);
        let mut lsbs = Vec::with_capacity(count);
        for gid in 0..count {
            let g = u32::try_from(gid).ok()?;
            glyphs.push(raw_glyph(glyf, &loca, g).ok()?.to_vec());
            advances.push(units(f64::from(metrics.advance_width(GlyphId::new(g))?)).ok()?);
            lsbs.push(clamp16(metrics.left_side_bearing(GlyphId::new(g))?.round() as i32));
        }
        let mut hinting = Vec::new();
        for tag in [b"cvt ", b"fpgm", b"prep", b"gasp"] {
            if let Some(t) = table(&font, tag).filter(|t| !t.is_empty() && t.len() <= 1 << 20) {
                hinting.push((*tag, t.to_vec()));
            }
        }
        let templates = Templates {
            head: head.get(..54)?.to_vec(),
            hhea: hhea.get(..36)?.to_vec(),
            maxp: maxp.get(..maxp.len().min(32))?.to_vec(),
            post: post.get(..32)?.to_vec(),
            hinting,
        };
        Some(Existing { key: created, upem, codes, glyphs, advances, lsbs, templates })
    }

    /// The [`style_key`] of the design the program draws.
    pub fn key(&self) -> u64 {
        self.key
    }

    pub fn upem(&self) -> u16 {
        self.upem
    }

    /// How many codes the program has.
    pub fn codes(&self) -> usize {
        self.codes
    }

    /// How many more codes a simple font can take.
    pub fn room(&self) -> usize {
        MAX_CODES.saturating_sub(self.codes)
    }

    /// Whether the program carries the source's instructions.
    pub fn hinted(&self) -> bool {
        self.templates.hinting.iter().any(|(t, _)| t != b"gasp")
    }

    /// The advance of code `code` (1 to [`Existing::codes`]) in em.
    pub fn advance_em(&self, code: usize) -> Option<f64> {
        if code == 0 || code > self.codes {
            return None;
        }
        Some(f64::from(*self.advances.get(code)?) / f64::from(self.upem))
    }

    fn table(&self, tag: &[u8; 4]) -> Option<&[u8]> {
        self.templates.hinting.iter().find(|(t, _)| t == tag).map(|(_, d)| d.as_slice())
    }
}

/// `existing` with `glyphs` after its codes (code `existing.codes() + k + 1` is `glyphs[k]`); the
/// codes it has, their glyphs and advances stay as they are. Glyphs of the face the program was
/// copied from keep their hinting; the others are drawn at the program's own resolution. Fails when
/// `style` is not the design the program draws, or the codes don't fit one simple font.
pub fn extend(existing: &Existing, style: &Style, glyphs: &[SubsetGlyph]) -> Result<Subset, SubsetError> {
    check_glyphs(Layout::Simple, glyphs)?;
    let style = &Style { face: style.face.or_else(|| glyphs.iter().find_map(|g| g.plan.as_ref()).map(|p| p.face)), name: style.name };
    let key = style_key(style);
    if key != existing.key {
        return Err(unsupported("the program draws another design"));
    }
    let total =
        existing.codes.checked_add(glyphs.len()).filter(|t| *t <= MAX_CODES).ok_or_else(|| unsupported("the codes don't fit one simple font"))?;
    let hinted = existing.hinted();
    // The face the copied glyphs come from: a static TrueType face with the program's own hinting.
    let source_face = glyphs
        .iter()
        .filter_map(|g| g.plan.as_ref().filter(|p| g.contours.is_none() && p.sx == 1.0 && p.dx == 0.0))
        .map(|p| p.face)
        .find(|face| hinted && same_hinting(existing, face));
    let font = source_face.and_then(Face::font);
    let source = font.as_ref().map(CopySource::new).transpose()?;
    let mut order: Vec<Slot> = (0..=existing.codes).map(|g| Slot::Old(g as u32)).collect();
    for g in glyphs {
        let copy = match (&g.plan, &source, source_face) {
            (Some(p), Some(source), Some(face)) if g.contours.is_none() && p.sx == 1.0 && p.dx == 0.0 && std::ptr::eq(p.face, face) => {
                (p.gid.to_u32() < source.count).then_some(Slot::Src(p.gid.to_u32()))
            }
            _ => None,
        };
        order.push(match copy {
            Some(slot) => slot,
            None => drawn_slot(g, existing.upem)?,
        });
    }
    // The components of the old composite glyphs follow the new codes.
    for gid in existing.codes + 1..existing.glyphs.len() {
        order.push(Slot::Old(u32::try_from(gid).map_err(|_| unsupported("too many glyphs"))?));
    }
    let built = build_glyphs(order, Some(existing), glyphs.len(), source.as_ref())?;
    finish(Layout::Simple, existing.upem, built, total, existing.templates.clone(), key, style)
}

/// Whether `face` is the static TrueType face `existing` was copied from: same units per em and the
/// same instructions and control values.
fn same_hinting(existing: &Existing, face: &Face) -> bool {
    let Some(font) = face.font() else { return false };
    if !copyable(face) || table(&font, b"head").and_then(|h| be16(h, 18)) != Some(existing.upem) {
        return false;
    }
    [b"cvt ", b"fpgm", b"prep"].iter().all(|tag| table(&font, tag).filter(|t| !t.is_empty()) == existing.table(tag))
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

fn be64(b: &[u8], at: usize) -> Option<u64> {
    let bytes: [u8; 8] = b.get(at..at.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

fn put16(b: &mut [u8], at: usize, v: u16) -> Option<()> {
    let [hi, lo] = v.to_be_bytes();
    *b.get_mut(at)? = hi;
    *b.get_mut(at.checked_add(1)?)? = lo;
    Some(())
}

fn put64(b: &mut [u8], at: usize, v: u64) -> Option<()> {
    b.get_mut(at..at.checked_add(8)?)?.copy_from_slice(&v.to_be_bytes());
    Some(())
}

fn table<'a>(font: &FontRef<'a>, tag: &[u8; 4]) -> Option<&'a [u8]> {
    font.table_data(Tag::new(tag)).map(|d| d.as_bytes())
}

/// The design's metrics for the PDF descriptor, in `upem_out` units: ascent, descent, cap height,
/// italic angle and the PostScript-style name.
fn style_info(style: &Style, upem_out: u16) -> (f64, f64, f64, f64, String) {
    let (ascent, descent, cap, angle, name, _) = style_details(style, upem_out);
    (ascent, descent, cap, angle, name)
}

/// [`style_info`] and the weight (100 to 900) the design draws at: a variable face's `wght`, else
/// the OS/2 weight class, else 400. A variable face's instance names itself by its weight
/// (`Arimo-Medium` for Arimo at `wght` 500), not by the default instance (`Arimo-Regular`).
fn style_details(style: &Style, upem_out: u16) -> (f64, f64, f64, f64, String, f64) {
    let k = f64::from(upem_out) / 1000.0;
    let fallback_name = style.name.unwrap_or_default().to_string();
    let Some((face, font)) = style.face.and_then(|f| Some((f, f.font()?))) else {
        return (800.0 * k, -200.0 * k, 700.0 * k, 0.0, fallback_name, 400.0);
    };
    let loc = face.location(&font);
    let m = font.metrics(Size::unscaled(), LocationRef::from(&loc));
    let k = f64::from(upem_out) / f64::from(m.units_per_em.max(1));
    let ascent = f64::from(m.ascent) * k;
    let cap = m.cap_height.map_or(ascent * 0.9, |c| f64::from(c) * k);
    let skew_angle = if face.skew != 0.0 { -face.skew.atan().to_degrees() } else { 0.0 };
    let angle = if m.italic_angle != 0.0 { f64::from(m.italic_angle) } else { skew_angle };
    let mut name = font
        .localized_strings(skrifa::string::StringId::POSTSCRIPT_NAME)
        .next()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| face.family.split(',').next().unwrap_or_default().to_string());
    let class = font.os2().ok().map(|t| f64::from(t.us_weight_class())).filter(|w| (100.0..=900.0).contains(w));
    let axis = font.axes().iter().find(|a| a.tag() == Tag::new(b"wght"));
    let set = face.axes.iter().find(|(tag, _)| *tag == "wght").map(|(_, v)| f64::from(*v)).filter(|v| v.is_finite());
    let weight = match (axis, set) {
        (Some(axis), Some(v)) => {
            let v = v.clamp(f64::from(axis.min_value()), f64::from(axis.max_value()));
            if (v - f64::from(axis.default_value())).abs() >= 1.0 {
                let family = name.split('-').next().unwrap_or_default().to_string();
                let italic = name.split_once('-').is_some_and(|(_, style)| style.contains("Italic"));
                let weight = match weight_name(v) {
                    "Regular" if italic => "",
                    w => w,
                };
                name = format!("{family}-{weight}{}", if italic { "Italic" } else { "" });
            }
            v
        }
        (Some(axis), None) => f64::from(axis.default_value()),
        _ => class.unwrap_or(400.0),
    };
    (ascent, f64::from(m.descent) * k, cap, angle, name, weight.clamp(100.0, 900.0))
}

/// The usual name of the weight nearest `w`.
fn weight_name(w: f64) -> &'static str {
    const NAMES: [&str; 9] = ["Thin", "ExtraLight", "Light", "Regular", "Medium", "SemiBold", "Bold", "ExtraBold", "Black"];
    let i = ((w / 100.0).round() as i64).clamp(1, 9) - 1;
    NAMES.get(usize::try_from(i).unwrap_or(3)).copied().unwrap_or("Regular")
}

/// The tables a program starts from and the hinting it carries.
#[derive(Clone, Debug)]
struct Templates {
    head: Vec<u8>,
    hhea: Vec<u8>,
    maxp: Vec<u8>,
    post: Vec<u8>,
    /// `cvt `, `fpgm`, `prep` and `gasp`, whichever the source has.
    hinting: Vec<([u8; 4], Vec<u8>)>,
}

/// The tables of a copied program: the source's, with its hinting.
fn source_templates(font: &FontRef) -> Result<Templates, SubsetError> {
    let head = table(font, b"head").filter(|h| h.len() >= 54).ok_or_else(|| unsupported("no head table"))?;
    let hhea = table(font, b"hhea").filter(|h| h.len() >= 36).ok_or_else(|| unsupported("no hhea table"))?;
    let maxp = table(font, b"maxp").filter(|h| h.len() >= 6).ok_or_else(|| unsupported("no maxp table"))?;
    let mut post = post_table(table(font, b"post"), 0.0, false);
    if post.len() < 32 {
        post = post_table(None, 0.0, false);
    }
    let mut hinting = Vec::new();
    for tag in [b"cvt ", b"fpgm", b"prep", b"gasp"] {
        if let Some(t) = table(font, tag).filter(|t| !t.is_empty() && t.len() <= 1 << 20) {
            hinting.push((*tag, t.to_vec()));
        }
    }
    Ok(Templates {
        head: head.get(..54).unwrap_or_default().to_vec(),
        hhea: hhea.get(..36).unwrap_or_default().to_vec(),
        maxp: maxp.get(..maxp.len().min(32)).unwrap_or_default().to_vec(),
        post,
        hinting,
    })
}

/// The tables of a drawn program at `upem` units to the em.
fn drawn_templates(upem: u16, ascent: f64, descent: f64, italic_angle: f64) -> Templates {
    let mut head = vec![0u8; 54];
    for (at, v) in [(0usize, 1u16), (4, 1), (12, 0x5F0F), (14, 0x3CF5), (16, 0x0003), (18, upem), (46, 8), (48, 2)] {
        let _ = put16(&mut head, at, v);
    }
    let mut hhea = vec![0u8; 36];
    let a16 = |v: f64| v.round().clamp(-32768.0, 32767.0) as i16 as u16;
    for (at, v) in [(0usize, 1u16), (4, a16(ascent)), (6, a16(descent)), (18, 1)] {
        let _ = put16(&mut hhea, at, v);
    }
    let mut maxp = vec![0u8; 32];
    for (at, v) in [(0usize, 1u16), (14, 2)] {
        let _ = put16(&mut maxp, at, v);
    }
    Templates { head, hhea, maxp, post: post_table(None, italic_angle, false), hinting: Vec::new() }
}

/// The source face's glyph tables, ready to copy glyphs from.
struct CopySource<'a> {
    glyf: &'a [u8],
    loca: skrifa::raw::tables::loca::Loca<'a>,
    count: u32,
    upem: u16,
    metrics: skrifa::metrics::GlyphMetrics<'a>,
}

impl<'a> CopySource<'a> {
    fn new(font: &FontRef<'a>) -> Result<Self, SubsetError> {
        let glyf = table(font, b"glyf").ok_or_else(|| unsupported("no glyf table"))?;
        let loca = font.loca(None).map_err(|_| unsupported("no loca table"))?;
        let head = table(font, b"head").filter(|h| h.len() >= 54).ok_or_else(|| unsupported("no head table"))?;
        let maxp = table(font, b"maxp").filter(|h| h.len() >= 6).ok_or_else(|| unsupported("no maxp table"))?;
        let upem = be16(head, 18).filter(|u| (16..=16384).contains(u)).ok_or_else(|| unsupported("bad units per em"))?;
        Ok(CopySource {
            glyf,
            loca,
            count: u32::from(be16(maxp, 4).unwrap_or(0)),
            upem,
            metrics: font.glyph_metrics(Size::unscaled(), LocationRef::default()),
        })
    }
}

/// Where a glyph of the program comes from.
enum Slot {
    /// A glyph of the program being extended.
    Old(u32),
    /// A glyph copied from the source face.
    Src(u32),
    /// A glyph drawn: its data, advance and left side bearing.
    Drawn(Vec<u8>, u16, i16),
    /// No outline, this advance.
    Empty(u16),
}

/// A glyph of the program: data, advance and left side bearing.
struct Built {
    bytes: Vec<u8>,
    advance: u16,
    lsb: i16,
}

/// The slot for a glyph drawn at `upem` units to the em.
fn drawn_slot(g: &SubsetGlyph, upem: u16) -> Result<Slot, SubsetError> {
    let contours = match (g.contours, &g.plan) {
        (Some(polygons), _) => polygon_glyph(polygons, upem)?,
        (None, Some(plan)) => drawn_glyph(plan, upem)?,
        (None, None) => Vec::new(),
    };
    let adv = units(g.advance * f64::from(upem))?;
    let (bytes, b) = encode_simple(&contours).ok_or_else(|| unsupported("a glyph's coordinates don't fit"))?;
    let lsb = if bytes.is_empty() { 0 } else { b[0] };
    Ok(if bytes.is_empty() { Slot::Empty(adv) } else { Slot::Drawn(bytes, adv, lsb) })
}

/// The glyphs of the program in order (`.notdef`, the codes, then the components): `order` lists
/// where each comes from, and components of copied composites are added to it as they are found.
/// `shift` is how many codes were added to `old`, which moves its components up.
fn build_glyphs(mut order: Vec<Slot>, old: Option<&Existing>, shift: usize, src: Option<&CopySource>) -> Result<Vec<Built>, SubsetError> {
    let mut new_of: HashMap<u32, u16> = HashMap::new();
    for (i, slot) in order.iter().enumerate() {
        if let Slot::Src(g) = slot {
            new_of.entry(*g).or_insert(u16::try_from(i).map_err(|_| unsupported("too many glyphs"))?);
        }
    }
    let mut out: Vec<Built> = Vec::with_capacity(order.len());
    let mut i = 0usize;
    while let Some(slot) = order.get_mut(i).map(|s| std::mem::replace(s, Slot::Empty(0))) {
        out.push(match slot {
            Slot::Empty(advance) => Built { bytes: Vec::new(), advance, lsb: 0 },
            Slot::Drawn(bytes, advance, lsb) => Built { bytes, advance, lsb },
            Slot::Old(gid) => {
                let old = old.ok_or_else(|| unsupported("no program to extend"))?;
                let index = gid as usize;
                let mut bytes = old.glyphs.get(index).cloned().ok_or_else(|| unsupported("glyph outside the program"))?;
                if is_composite(&bytes) {
                    remap_components(&mut bytes, |component| {
                        let component = component as usize;
                        if component >= old.glyphs.len() {
                            return None;
                        }
                        let moved = if component <= old.codes { component } else { component.checked_add(shift)? };
                        u16::try_from(moved).ok()
                    })
                    .ok_or_else(|| unsupported("a composite glyph is malformed"))?;
                }
                Built { bytes, advance: *old.advances.get(index).unwrap_or(&0), lsb: *old.lsbs.get(index).unwrap_or(&0) }
            }
            Slot::Src(gid) => {
                let src = src.ok_or_else(|| unsupported("no face to copy from"))?;
                let mut bytes = raw_glyph(src.glyf, &src.loca, gid)?.to_vec();
                if is_composite(&bytes) {
                    remap_components(&mut bytes, |component| {
                        if let Some(n) = new_of.get(&component) {
                            return Some(*n);
                        }
                        if component >= src.count || order.len() >= MAX_GLYPHS {
                            return None;
                        }
                        let n = u16::try_from(order.len()).ok()?;
                        order.push(Slot::Src(component));
                        new_of.insert(component, n);
                        Some(n)
                    })
                    .ok_or_else(|| unsupported("a composite glyph is malformed"))?;
                }
                let advance = units(f64::from(src.metrics.advance_width(GlyphId::new(gid)).unwrap_or(0.0)))?;
                let lsb = match glyph_bbox(&bytes) {
                    Some(_) => src.metrics.left_side_bearing(GlyphId::new(gid)).map_or(0, |v| clamp16(v.round() as i32)),
                    None => 0,
                };
                Built { bytes, advance, lsb }
            }
        });
        i = i.saturating_add(1);
    }
    Ok(out)
}

/// The font program from its glyphs: `ncodes` codes after `.notdef`, then components.
fn finish(layout: Layout, upem: u16, built: Vec<Built>, ncodes: usize, t: Templates, key: u64, style: &Style) -> Result<Subset, SubsetError> {
    if built.len() <= ncodes || built.len() > MAX_GLYPHS {
        return Err(unsupported("the glyphs and codes disagree"));
    }
    let mut hmtx = Vec::with_capacity(built.len().saturating_mul(4));
    let mut bbox = [i16::MAX, i16::MAX, i16::MIN, i16::MIN];
    let (mut max_adv, mut min_lsb, mut min_rsb, mut max_extent) = (0u16, i16::MAX, i16::MAX, i16::MIN);
    let (mut max_points, mut max_contours) = (0usize, 0usize);
    for g in &built {
        hmtx.extend_from_slice(&g.advance.to_be_bytes());
        hmtx.extend_from_slice(&g.lsb.to_be_bytes());
        max_adv = max_adv.max(g.advance);
        if let Some((contours, points)) = glyph_points(&g.bytes) {
            max_points = max_points.max(points);
            max_contours = max_contours.max(contours);
        }
        if let Some(b) = glyph_bbox(&g.bytes) {
            bbox = [bbox[0].min(b[0]), bbox[1].min(b[1]), bbox[2].max(b[2]), bbox[3].max(b[3])];
            let width = i32::from(b[2]) - i32::from(b[0]);
            min_lsb = min_lsb.min(g.lsb);
            min_rsb = min_rsb.min(clamp16(i32::from(g.advance) - i32::from(g.lsb) - width));
            max_extent = max_extent.max(clamp16(i32::from(g.lsb) + width));
        }
    }
    if bbox[0] > bbox[2] {
        bbox = [0; 4];
        (min_lsb, min_rsb, max_extent) = (0, 0, 0);
    }
    let num = u16::try_from(built.len()).map_err(|_| unsupported("too many glyphs"))?;
    let data: Vec<Vec<u8>> = built.iter().map(|g| g.bytes.clone()).collect();
    let (glyf, loca) = glyf_and_loca(&data)?;
    let mut head = t.head.clone();
    finish_head(&mut head, bbox);
    let _ = put64(&mut head, 20, key);
    let _ = put64(&mut head, 28, MAGIC);
    let mut hhea = t.hhea.clone();
    let _ = put16(&mut hhea, 10, max_adv);
    let _ = put16(&mut hhea, 12, min_lsb as u16);
    let _ = put16(&mut hhea, 14, min_rsb as u16);
    let _ = put16(&mut hhea, 16, max_extent as u16);
    let _ = put16(&mut hhea, 34, num);
    let mut maxp = t.maxp.clone();
    let _ = put16(&mut maxp, 4, num);
    for (at, v) in [(6usize, max_points), (8, max_contours)] {
        let v = u16::try_from(v).map_err(|_| unsupported("too many points"))?;
        if let Some(have) = be16(&maxp, at) {
            let _ = put16(&mut maxp, at, have.max(v));
        }
    }
    let mut tables: Vec<([u8; 4], Vec<u8>)> =
        vec![(*b"glyf", glyf), (*b"head", head), (*b"hhea", hhea), (*b"hmtx", hmtx), (*b"loca", loca), (*b"maxp", maxp), (*b"post", t.post.clone())];
    if layout == Layout::Simple {
        tables.push((*b"cmap", cmap_table(ncodes)?));
    }
    let hinted = t.hinting.iter().any(|(tag, _)| tag != b"gasp");
    tables.extend(t.hinting);
    let advances: Vec<u16> = built.iter().skip(1).take(ncodes).map(|g| g.advance).collect();
    let (ascent, descent, cap_height, italic_angle, name, weight) = style_details(style, upem);
    Ok(Subset { program: sfnt(tables), upem, advances, bbox, ascent, descent, cap_height, italic_angle, weight, hinted, name, key, layout })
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

fn is_composite(bytes: &[u8]) -> bool {
    bytes.len() >= 10 && be16(bytes, 0).is_some_and(|n| n & 0x8000 != 0)
}

/// The contours and points of a simple glyph.
fn glyph_points(bytes: &[u8]) -> Option<(usize, usize)> {
    let n = be16(bytes, 0)? as i16;
    if n <= 0 {
        return None;
    }
    let n = n as usize;
    let last = be16(bytes, 10usize.checked_add(n.checked_sub(1)?.checked_mul(2)?)?)?;
    Some((n, usize::from(last) + 1))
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

/// cmap: one symbolic (3,0) format 4 subtable mapping U+F000 + `k` to glyph `k` for the codes 1 to `codes`.
fn cmap_table(codes: usize) -> Result<Vec<u8>, SubsetError> {
    let n = u16::try_from(codes).ok().filter(|n| (1..=255).contains(n)).ok_or_else(|| unsupported("code count"))?;
    let mut out = Vec::new();
    for v in [0u16, 1, 3, 0] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend_from_slice(&12u32.to_be_bytes());
    // Two segments: U+F001..U+F000+n → 1..n (delta 0x1000 wraps U+F000 + k to k), and the final U+FFFF.
    for v in [4u16, 32, 0, 4, 4, 1, 0, 0xF000 + n, 0xFFFF, 0, 0xF001, 0xFFFF, 0x1000, 1, 0, 0] {
        out.extend_from_slice(&v.to_be_bytes());
    }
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

/// TrueType draws outer contours clockwise (CFF and flattened outlines may run the other way): a
/// glyph whose contours as a whole run counter-clockwise (y up) is reversed, so the nesting of its
/// holes stays what it was and every rasterizer, nonzero or not, fills it the same.
fn clockwise(contours: &mut [Contour]) {
    let area: f64 = contours
        .iter()
        .map(|c| {
            let next = c.iter().cycle().skip(1);
            c.iter().zip(next).map(|(a, b)| f64::from(a.0) * f64::from(b.1) - f64::from(b.0) * f64::from(a.1)).sum::<f64>()
        })
        .sum();
    if area > 0.0 {
        for c in contours.iter_mut() {
            c.reverse();
        }
    }
}

/// Rounds output units to the integer grid TrueType uses.
fn round_unit(v: f64) -> i32 {
    if v.is_finite() { v.round().clamp(-40_000.0, 40_000.0) as i32 } else { 0 }
}

/// A glyph `plan` draws, as TrueType contours at `upem` units to the em.
fn drawn_glyph(plan: &GlyphPlan, upem: u16) -> Result<Vec<Contour>, SubsetError> {
    let face = plan.face;
    let font = face.font().ok_or_else(|| unsupported("the face can't be read"))?;
    let loc = face.location(&font);
    let loc = LocationRef::from(&loc);
    let face_upem = f64::from(font.metrics(Size::unscaled(), loc).units_per_em.max(1));
    let k = f64::from(upem) / 1000.0;
    let mut pen = ContourPen {
        scale: f64::from(upem) / face_upem,
        sx: plan.sx,
        skew: face.skew,
        dx: plan.dx * k,
        contours: Vec::new(),
        last: (0.0, 0.0),
        points: 0,
    };
    if !crate::glyf_guard::drawable(&font, plan.gid) {
        return Err(unsupported("an outline is damaged"));
    }
    if let Some(glyph) = font.outline_glyphs().get(plan.gid) {
        glyph.draw(DrawSettings::unhinted(Size::unscaled(), loc), &mut pen).map_err(|_| unsupported("an outline can't be drawn"))?;
    }
    if pen.points > MAX_POINTS {
        return Err(unsupported("a glyph is too complex"));
    }
    let mut contours: Vec<Contour> = pen
        .contours
        .into_iter()
        .map(|c| {
            let mut pts: Vec<(i32, i32, bool)> = c.into_iter().map(|(x, y, on)| (round_unit(x), round_unit(y), on)).collect();
            // The closing point repeats the first: TrueType contours close themselves.
            if pts.len() > 1 && pts.first() == pts.last() {
                pts.pop();
            }
            pts
        })
        .filter(|c| !c.is_empty())
        .collect();
    clockwise(&mut contours);
    Ok(contours)
}

/// Flattened outlines (em units) as TrueType contours at `upem` units to the em, every point on the curve.
fn polygon_glyph(polygons: &[Vec<[f64; 2]>], upem: u16) -> Result<Vec<Contour>, SubsetError> {
    let k = f64::from(upem);
    if polygons.iter().map(Vec::len).sum::<usize>() > MAX_POINTS {
        return Err(unsupported("a glyph is too complex"));
    }
    let mut contours: Vec<Contour> = polygons
        .iter()
        .map(|c| {
            let mut pts: Vec<(i32, i32, bool)> = Vec::with_capacity(c.len());
            for p in c {
                let q = (round_unit(p[0] * k), round_unit(p[1] * k), true);
                if pts.last() != Some(&q) {
                    pts.push(q);
                }
            }
            if pts.len() > 1 && pts.first() == pts.last() {
                pts.pop();
            }
            pts
        })
        .filter(|c| c.len() >= 3)
        .collect();
    clockwise(&mut contours);
    Ok(contours)
}

/// A subset tag (six capitals) from the program's bytes, so the same subset gets the same name.
fn tag(program: &[u8]) -> String {
    let mut h = fnv(0xcbf2_9ce4_8422_2325, program);
    (0..6)
        .map(|_| {
            let c = char::from(b'A' + (h % 26) as u8);
            h /= 26;
            c
        })
        .collect()
}

#[cfg(test)]
mod tests;
