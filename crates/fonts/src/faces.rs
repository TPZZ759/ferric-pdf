//! Faces to draw edited text in when a PDF's embedded font lacks a glyph (a subset holds only the
//! glyphs the document used): the same font installed on this computer, when its licence allows
//! embedding a subset of it, else an open metric-compatible look-alike (Carlito for Calibri,
//! Arimo for Arial, …) fetched by `cargo xtask models` beside the OCR models.
//!
//! Only the glyphs an edit needs go into the PDF, as an embedded TrueType subset
//! ([`crate::subset`]) or, where that can't be built, as Type 3 outlines (see AGENTS.md §1.4). An
//! installed font is never copied, shipped or committed. `PDFCRAFT_SYSTEM_FONTS=0` turns
//! installed fonts off (tests and published screenshots), and `PDFCRAFT_FONT_DIRS` (a path list)
//! replaces the system font folders.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use skrifa::instance::{Location, LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, MetadataProvider};

/// Larger files are not read: a font file is still untrusted input.
const MAX_BYTES: u64 = 64 << 20;
/// Files looked at when indexing the font folders, and how deep they are searched.
const MAX_FILES: usize = 6000;
const MAX_DEPTH: usize = 4;
/// Faces read from one collection (`.ttc`).
const MAX_FACES: u32 = 64;
/// Points one glyph may have.
const MAX_POINTS: usize = 20_000;
/// Faces one mixed-script face may fall back to.
const MAX_FALLBACKS: usize = 8;
/// Font bytes kept in memory for reuse (the CJK faces are 13 to 19 MB each).
const MAX_CACHED_BYTES: usize = 160 << 20;
/// Longest text [`faces_for_runs`] splits into script runs.
const MAX_RUN_CHARS: usize = 4096;

/// Where a face comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The document's own font, installed on this computer.
    Installed,
    /// An open font with the same metrics (look-alike).
    LookAlike,
}

/// A face loaded for drawing glyphs.
#[derive(Clone)]
pub struct Face {
    pub(crate) bytes: Arc<Vec<u8>>,
    pub(crate) index: u32,
    /// Variable font axes to set (`wght` for bold), as (tag, value).
    pub(crate) axes: Vec<(&'static str, f32)>,
    /// Horizontal shear for an italic the family has no file for (x += y * skew).
    pub(crate) skew: f64,
    /// Whether the face has the metrics of the font it stands in for (the installed font itself, or
    /// Carlito for Calibri): then no advance needs fitting ([`Face::glyph_fitted`]).
    exact: bool,
    pub family: String,
    pub source: Source,
    /// Faces that draw what this one has no glyph for ([`Face::with_fallbacks`]): the other scripts of
    /// a mixed-script text. Flat: these have none of their own.
    fallbacks: Vec<Face>,
}

impl std::fmt::Debug for Face {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Face")
            .field("family", &self.family)
            .field("source", &self.source)
            .field("index", &self.index)
            .field("fallbacks", &self.fallbacks.len())
            .finish()
    }
}

/// One glyph as PDF path operators in a 1000-unit em (baseline at 0), its advance and the box
/// around its outline.
#[derive(Clone, Debug, PartialEq)]
pub struct GlyphPath {
    pub ops: Vec<u8>,
    pub advance: f64,
    pub bbox: [f64; 4],
}

/// How one character is drawn ([`Face::plan`], [`Fitter::plan`]): by which face (the one that owns
/// the character, never a face with fallbacks), which glyph, with its outline's x scaled by `sx` and
/// moved by `dx` (1000-unit em), and the advance it takes in em.
#[derive(Clone, Copy, Debug)]
pub struct GlyphPlan<'a> {
    pub(crate) face: &'a Face,
    pub(crate) gid: skrifa::GlyphId,
    pub(crate) sx: f64,
    pub(crate) dx: f64,
    /// The advance the glyph is drawn with, in em.
    pub advance: f64,
}

impl<'a> GlyphPlan<'a> {
    /// This glyph moved right by `dx_em` and taking `advance` em: a fallback glyph respaced to sit
    /// with the text around it.
    pub fn respaced(self, dx_em: f64, advance: f64) -> GlyphPlan<'a> {
        GlyphPlan { dx: self.dx + dx_em * 1000.0, advance, ..self }
    }
}

/// Whether a font's OS/2 `fsType` lets a subset of it be embedded in a document that stays
/// editable: installable (0) or editable (bit 3; of several legacy bits the least restrictive wins).
/// Never restricted (bit 1) or preview & print (bit 2) alone, no subsetting (0x0100) or bitmap only
/// (0x0200). The installed-font index and the subset embedder both apply this one rule.
pub fn subset_embedding_allowed(fs_type: u16) -> bool {
    let usage = fs_type & 0x000F;
    (usage == 0 || usage & 0x0008 != 0) && fs_type & 0x0300 == 0
}

impl Face {
    pub(crate) fn font(&self) -> Option<FontRef<'_>> {
        FontRef::from_index(&self.bytes, self.index).ok()
    }

    pub(crate) fn location(&self, font: &FontRef) -> Location {
        font.axes().location(self.axes.iter().copied())
    }

    /// Whether the face (or one of its fallbacks) has a glyph for every one of `chars`.
    pub fn covers(&self, chars: impl IntoIterator<Item = char>) -> bool {
        let own = self.font();
        let others: Vec<FontRef> = self.fallbacks.iter().filter_map(Face::font).collect();
        if own.is_none() && others.is_empty() {
            return false;
        }
        let maps: Vec<_> = own.iter().chain(others.iter()).map(|f| f.charmap()).collect();
        chars.into_iter().all(|c| c.is_whitespace() || maps.iter().any(|m| m.map(c).is_some()))
    }

    /// Whether `other` is the same font file, face, variation and shear as this one.
    fn same_font(&self, other: &Face) -> bool {
        Arc::ptr_eq(&self.bytes, &other.bytes) && self.index == other.index && self.axes == other.axes && self.skew == other.skew
    }

    /// Whether this face itself (not a fallback) has a glyph for `c`.
    fn has_glyph(&self, c: char) -> bool {
        self.font().is_some_and(|f| f.charmap().map(c).is_some())
    }

    /// The face that draws `c`: this one, else the first fallback that has it. A character of a
    /// script that has faces of its own ([`Script`]) goes to the first fallback that has it before
    /// this face (a Latin face may carry a few glyphs of other scripts, in another design).
    fn owner(&self, c: char) -> &Face {
        if self.fallbacks.is_empty() {
            return self;
        }
        let fallback = || self.fallbacks.iter().find(|f| f.has_glyph(c));
        if Script::of(c).is_some()
            && let Some(f) = fallback()
        {
            return f;
        }
        if self.has_glyph(c) { self } else { fallback().unwrap_or(self) }
    }

    /// One row of `text` shaped with this face's own OpenType tables and UAX #9 runs
    /// ([`crate::source_shaping::shape`]), at its default instance: for text a document's font
    /// can't shape (its subset has no layout tables). Its fallbacks are not used.
    pub fn shape(&self, text: &str) -> Result<crate::source_shaping::ShapedRun, String> {
        if self.index != 0 {
            return Err("only the first face of a collection is shaped".into());
        }
        crate::source_shaping::shape(&self.bytes, text)
    }

    /// The glyph this face (not a fallback) draws each character of `text` with when it is set
    /// vertically: shaped top to bottom, so the face's vertical forms (`vert`, `vrt2`: rotated
    /// brackets and dashes, the long vowel mark) are taken. `None` unless every character has
    /// exactly one glyph of its own.
    pub fn vertical_glyphs(&self, text: &str) -> Option<Vec<skrifa::GlyphId>> {
        if self.index != 0 || text.is_empty() || text.len() > 4096 {
            return None;
        }
        let font = self.font()?;
        let data = harfrust::ShaperData::new(&font);
        let shaper = data.shaper(&font).build();
        let mut buffer = harfrust::UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        buffer.set_direction(harfrust::Direction::TopToBottom);
        let shaped = shaper.shape(buffer, harfrust::ShapeOptions::new());
        let infos = shaped.glyph_infos();
        if infos.len() != text.chars().count() || infos.iter().any(|g| g.glyph_id == 0) {
            return None;
        }
        Some(infos.iter().map(|g| skrifa::GlyphId::new(g.glyph_id)).collect())
    }

    /// Glyph `gid` of this face (not a fallback) as it is, to go into a subset
    /// ([`crate::subset::SubsetGlyph::planned`]): a glyph shaping chose. `None` past its glyphs.
    pub fn plan_glyph(&self, gid: skrifa::GlyphId) -> Option<GlyphPlan<'_>> {
        let font = self.font()?;
        let loc = self.location(&font);
        let loc = LocationRef::from(&loc);
        let metrics = font.metrics(Size::unscaled(), loc);
        let upem = f64::from(metrics.units_per_em.max(1));
        if gid.to_u32() >= u32::from(metrics.glyph_count) {
            return None;
        }
        let advance = f64::from(font.glyph_metrics(Size::unscaled(), loc).advance_width(gid).unwrap_or(0.0)) / upem;
        Some(GlyphPlan { face: self, gid, sx: 1.0, dx: 0.0, advance })
    }

    /// Whether `c` is drawn by this face itself, not by one of its fallbacks.
    pub fn is_primary(&self, c: char) -> bool {
        std::ptr::eq(self.owner(c), self)
    }

    /// This face with `more` behind it: a character it has no glyph for is drawn (and measured) by
    /// the first of `more` that has one, so one face can show a text of several scripts. Metrics
    /// questions ([`Face::is_metric_compatible`]) stay with this face. A face already present is not
    /// added twice, and faces beyond [`MAX_FALLBACKS`] are ignored.
    pub fn with_fallbacks(mut self, more: impl IntoIterator<Item = Face>) -> Face {
        for f in more {
            if self.fallbacks.len() >= MAX_FALLBACKS {
                break;
            }
            if self.same_font(&f) || self.fallbacks.iter().any(|o| o.same_font(&f)) {
                continue;
            }
            self.family = format!("{}, {}", self.family, f.family);
            if f.source == Source::LookAlike {
                self.source = Source::LookAlike;
            }
            self.fallbacks.push(Face { fallbacks: Vec::new(), ..f });
        }
        self
    }

    /// The outline of `c`, or `None` if the face has no glyph for it (or it is too complex).
    pub fn glyph(&self, c: char) -> Option<GlyphPath> {
        self.glyph_xf(c, 1.0, 0.0)
    }

    /// The advance of `c` in em, if the face has a glyph for it.
    pub fn advance(&self, c: char) -> Option<f64> {
        let owner = self.owner(c);
        if !std::ptr::eq(owner, self) {
            return owner.advance(c);
        }
        let font = self.font()?;
        let loc = self.location(&font);
        let loc = LocationRef::from(&loc);
        let upem = f64::from(font.metrics(Size::unscaled(), loc).units_per_em.max(1));
        let gid = font.charmap().map(c)?;
        Some(f64::from(font.glyph_metrics(Size::unscaled(), loc).advance_width(gid)?) / upem)
    }

    /// Whether this face has the metrics of the font it stands in for.
    pub fn is_metric_compatible(&self) -> bool {
        self.exact
    }

    /// [`Face::glyph`] made `target_advance_em` wide, so a line keeps the length the original font
    /// gave it. A face that is not metric-compatible with the original is stretched or squeezed
    /// horizontally by the ratio, within 0.8 to 1.25 (more would distort the letter); beyond that the
    /// outline keeps those limits and sits centred in the target advance. The advance reported is
    /// always the target. A metric-compatible face, or a target that is not a positive finite
    /// number, gives the plain glyph.
    pub fn glyph_fitted(&self, c: char, target_advance_em: f64) -> Option<GlyphPath> {
        let plan = self.plan_fitted(c, target_advance_em)?;
        let mut g = plan.face.glyph_xf(c, plan.sx, plan.dx)?;
        g.advance = plan.advance;
        Some(g)
    }

    /// How [`Face::glyph`] draws `c`: its own glyph and advance, unscaled.
    pub fn plan(&self, c: char) -> Option<GlyphPlan<'_>> {
        let owner = self.owner(c);
        let gid = owner.font()?.charmap().map(c)?;
        Some(GlyphPlan { face: owner, gid, sx: 1.0, dx: 0.0, advance: owner.advance(c)? })
    }

    /// How [`Face::glyph_fitted`] draws `c` to take `target_advance_em`.
    pub fn plan_fitted(&self, c: char, target_advance_em: f64) -> Option<GlyphPlan<'_>> {
        let owner = self.owner(c);
        if !std::ptr::eq(owner, self) {
            return owner.plan_fitted(c, target_advance_em);
        }
        let plain = self.plan(c)?;
        if self.exact || !target_advance_em.is_finite() || target_advance_em <= 0.0 || target_advance_em > 8.0 || plain.advance <= 1e-6 {
            return Some(plain);
        }
        let scale = (target_advance_em / plain.advance).clamp(0.8, 1.25);
        // Centre what is left over (or taken away) in 1000-unit em.
        let dx = (target_advance_em - plain.advance * scale) * 500.0;
        Some(GlyphPlan { sx: scale, dx, advance: target_advance_em, ..plain })
    }

    /// The outline with x scaled by `sx` and moved by `dx` (1000-unit em), advance unscaled.
    fn glyph_xf(&self, c: char, sx: f64, dx: f64) -> Option<GlyphPath> {
        let owner = self.owner(c);
        if !std::ptr::eq(owner, self) {
            return owner.glyph_xf(c, sx, dx);
        }
        let font = self.font()?;
        let loc = self.location(&font);
        let loc = LocationRef::from(&loc);
        let upem = f64::from(font.metrics(Size::unscaled(), loc).units_per_em.max(1));
        let gid = font.charmap().map(c)?;
        let advance = f64::from(font.glyph_metrics(Size::unscaled(), loc).advance_width(gid)?) / upem;
        let mut pen = PdfPen::new(1000.0 / upem);
        pen.sx = sx;
        pen.dx = dx;
        pen.skew = self.skew;
        if let Some(glyph) = font.outline_glyphs().get(gid).filter(|_| crate::glyf_guard::drawable(&font, gid)) {
            glyph.draw(DrawSettings::unhinted(Size::unscaled(), loc), &mut pen).ok()?;
        }
        if pen.points > MAX_POINTS {
            return None;
        }
        let bbox = if pen.points == 0 { [0.0; 4] } else { pen.bbox };
        Some(GlyphPath { ops: pen.out, advance, bbox })
    }

    /// `letters` (one letter, or the two of a ligature such as lam-alef) drawn as this face's
    /// shaping tables draw them where the letter before joins them (`joined_before`) and the
    /// letter after does (`joined_after`): an Arabic letter's initial, medial or final form, for
    /// a face that maps no presentation forms. The letters are shaped right to left between
    /// zero-width joiners standing in for their neighbours; every glyph shaping gives them goes
    /// into one outline (1000-unit em, laid out from 0), its advance their advances. `None` when
    /// the face (or the fallback that has the first letter) lacks one of them.
    pub fn joined_glyph(&self, letters: &str, joined_before: bool, joined_after: bool) -> Option<GlyphPath> {
        let first = letters.chars().next()?;
        let owner = self.owner(first);
        if !std::ptr::eq(owner, self) {
            return owner.joined_glyph(letters, joined_before, joined_after);
        }
        if letters.len() > 64 {
            return None;
        }
        let font = self.font()?;
        let data = harfrust::ShaperData::new(&font);
        let shaper = data.shaper(&font).build();
        let upem = f64::from(shaper.units_per_em().max(1));
        let zwj = "\u{200D}";
        let before = if joined_before { zwj } else { "" };
        let text = format!("{before}{letters}{}", if joined_after { zwj } else { "" });
        let (from, to) = (before.len(), before.len() + letters.len());
        let mut buffer = harfrust::UnicodeBuffer::new();
        buffer.push_str(&text);
        buffer.guess_segment_properties();
        buffer.set_direction(harfrust::Direction::RightToLeft);
        let shaped = shaper.shape(buffer, harfrust::ShapeOptions::new());
        let loc = self.location(&font);
        let loc = LocationRef::from(&loc);
        let mut pen = PdfPen::new(1000.0 / upem);
        pen.skew = self.skew;
        // Shaped right to left, the glyphs come in drawing order (left to right).
        let mut x = 0.0f64;
        let mut any = false;
        for (info, pos) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
            if !(from..to).contains(&(info.cluster as usize)) {
                continue;
            }
            if info.glyph_id == 0 {
                return None;
            }
            any = true;
            pen.dx = (x + f64::from(pos.x_offset)) * 1000.0 / upem;
            pen.dy = f64::from(pos.y_offset) * 1000.0 / upem;
            let gid = skrifa::GlyphId::new(info.glyph_id);
            if let Some(glyph) = font.outline_glyphs().get(gid).filter(|_| crate::glyf_guard::drawable(&font, gid)) {
                glyph.draw(DrawSettings::unhinted(Size::unscaled(), loc), &mut pen).ok()?;
            }
            if pen.points > MAX_POINTS {
                return None;
            }
            x += f64::from(pos.x_advance);
        }
        let advance = x / upem;
        if !any || !advance.is_finite() {
            return None;
        }
        let bbox = if pen.points == 0 { [0.0; 4] } else { pen.bbox };
        Some(GlyphPath { ops: pen.out, advance, bbox })
    }
}

/// Writes outlines as PDF path operators (quadratic curves raised to cubic ones).
struct PdfPen {
    out: Vec<u8>,
    scale: f64,
    /// Horizontal scale, shift (1000-unit em) and shear applied to every point.
    sx: f64,
    dx: f64,
    /// Vertical shift (1000-unit em), for a glyph shaping puts above or below the pen.
    dy: f64,
    skew: f64,
    last: [f64; 2],
    bbox: [f64; 4],
    points: usize,
}

impl PdfPen {
    fn new(scale: f64) -> Self {
        PdfPen {
            out: Vec::new(),
            scale,
            sx: 1.0,
            dx: 0.0,
            dy: 0.0,
            skew: 0.0,
            last: [0.0; 2],
            bbox: [f64::MAX, f64::MAX, f64::MIN, f64::MIN],
            points: 0,
        }
    }

    fn pt(&mut self, x: f32, y: f32) -> [f64; 2] {
        let (px, py) = (f64::from(x) * self.scale, f64::from(y) * self.scale);
        let p = [px * self.sx + py * self.skew + self.dx, py + self.dy];
        self.bbox = [self.bbox[0].min(p[0]), self.bbox[1].min(p[1]), self.bbox[2].max(p[0]), self.bbox[3].max(p[1])];
        self.points += 1;
        p
    }

    fn write(&mut self, nums: &[f64], op: &str) {
        if self.points > MAX_POINTS {
            return;
        }
        for v in nums {
            self.out.extend_from_slice(num(*v).as_bytes());
            self.out.push(b' ');
        }
        self.out.extend_from_slice(op.as_bytes());
        self.out.push(b'\n');
    }
}

fn num(v: f64) -> String {
    let s = format!("{:.2}", if v.abs() < 1e-9 { 0.0 } else { v });
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

impl OutlinePen for PdfPen {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        self.last = p;
        self.write(&p, "m");
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        self.last = p;
        self.write(&p, "l");
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let c = self.pt(cx, cy);
        let p = self.pt(x, y);
        let l = self.last;
        let c1 = [l[0] + 2.0 / 3.0 * (c[0] - l[0]), l[1] + 2.0 / 3.0 * (c[1] - l[1])];
        let c2 = [p[0] + 2.0 / 3.0 * (c[0] - p[0]), p[1] + 2.0 / 3.0 * (c[1] - p[1])];
        self.last = p;
        self.write(&[c1[0], c1[1], c2[0], c2[1], p[0], p[1]], "c");
    }

    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        let a = self.pt(c0x, c0y);
        let b = self.pt(c1x, c1y);
        let p = self.pt(x, y);
        self.last = p;
        self.write(&[a[0], a[1], b[0], b[1], p[0], p[1]], "c");
    }

    fn close(&mut self) {
        self.write(&[], "h");
    }
}

/// What the index knows about one installed face.
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    path: PathBuf,
    index: u32,
    /// PostScript name, and family name, folded ([`fold`]).
    postscript: String,
    family: String,
    bold: bool,
    italic: bool,
    /// The OS/2 weight class (100 to 900).
    weight: u16,
    /// The family as the font names it, for messages.
    family_name: String,
}

/// Lower case without spaces, hyphens, commas or underscores: "Times New Roman" and
/// "TimesNewRoman" compare equal.
fn fold(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, ' ' | '-' | ',' | '_')).flat_map(char::to_lowercase).collect()
}

/// A PDF `/BaseFont` without its subset tag (`ABCDEF+`).
pub fn untagged(base_font: &str) -> &str {
    match base_font.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()) => rest,
        _ => base_font,
    }
}

/// The family a `/BaseFont` names, folded: the part before a style suffix (`-Bold`, `,Italic`),
/// without the `PS`/`MT` that PostScript names of Monotype fonts carry ("TimesNewRomanPS-BoldMT").
fn base_family(base_font: &str) -> String {
    let name = untagged(base_font);
    let family = name.split(['-', ',']).next().unwrap_or(name);
    let mut f = fold(family);
    for suffix in ["psmt", "mt", "ps"] {
        if f.len() > suffix.len() + 2 && f.ends_with(suffix) {
            f.truncate(f.len() - suffix.len());
            break;
        }
    }
    f
}

fn system_font_dirs() -> Vec<PathBuf> {
    if let Some(list) = std::env::var_os("PDFCRAFT_FONT_DIRS") {
        return std::env::split_paths(&list).collect();
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let mut dirs = Vec::new();
    if cfg!(windows) {
        let windir =
            std::env::var_os("WINDIR").or_else(|| std::env::var_os("SystemRoot")).map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        dirs.push(windir.join("Fonts"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join(r"Microsoft\Windows\Fonts"));
        }
    } else if cfg!(target_os = "macos") {
        dirs.extend(["/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
        if let Some(h) = &home {
            dirs.push(h.join("Library/Fonts"));
        }
    } else {
        dirs.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
        if let Some(h) = &home {
            dirs.push(h.join(".local/share/fonts"));
            dirs.push(h.join(".fonts"));
        }
    }
    dirs
}

fn font_files(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = dirs.iter().map(|d| (d.clone(), 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        for entry in read.flatten() {
            if out.len() >= MAX_FILES {
                return out;
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() && depth < MAX_DEPTH {
                stack.push((path, depth + 1));
            } else if kind.is_file()
                && path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc"))
            {
                out.push(path);
            }
        }
    }
    out
}

/// A big-endian `u16`/`u32` at `at`.
fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes([*b.get(at)?, *b.get(at + 1)?, *b.get(at + 2)?, *b.get(at + 3)?]))
}

/// Reads byte ranges of a font file, without loading all of it.
struct Reader {
    file: std::fs::File,
}

impl Reader {
    fn read(&mut self, at: u64, len: usize) -> Option<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        if len > (1 << 20) {
            return None;
        }
        self.file.seek(SeekFrom::Start(at)).ok()?;
        let mut buf = vec![0u8; len];
        self.file.read_exact(&mut buf).ok()?;
        Some(buf)
    }
}

/// The names, style and licence of the face whose table directory starts at `start`.
fn read_face(r: &mut Reader, path: &Path, start: u64, index: u32) -> Option<Entry> {
    let head = r.read(start, 12)?;
    let tables = usize::from(u16_at(&head, 4)?).min(256);
    let dir = r.read(start + 12, 16 * tables)?;
    let find = |tag: &[u8; 4]| {
        (0..tables).find_map(|i| (dir.get(i * 16..i * 16 + 4)? == tag).then(|| (u32_at(&dir, i * 16 + 8), u32_at(&dir, i * 16 + 12))))
    };
    let (name_at, name_len) = find(b"name")?;
    let (os2_at, os2_len) = find(b"OS/2")?;
    let name = r.read(u64::from(name_at?), usize::try_from(name_len?).ok()?.min(1 << 20))?;
    let os2 = r.read(u64::from(os2_at?), usize::try_from(os2_len?).ok()?.min(256))?;
    let fs_type = u16_at(&os2, 8)?;
    let weight = u16_at(&os2, 4)?;
    let selection = u16_at(&os2, 62).unwrap_or(0);
    // Embedding (OS/2 fsType): installable (0) or editable (8) only; never restricted, preview &
    // print only, bitmap only, or no subsetting (we only ever embed a subset).
    if !subset_embedding_allowed(fs_type) {
        return None;
    }
    let names = name_records(&name);
    let get = |id: u16| names.iter().find(|(i, _)| *i == id).map(|(_, s)| s.clone());
    let family_name = get(16).or_else(|| get(1))?;
    let postscript = get(6).unwrap_or_default();
    Some(Entry {
        path: path.to_path_buf(),
        index,
        postscript: fold(&postscript),
        family: fold(&family_name),
        bold: weight >= 600 || selection & 0x20 != 0,
        italic: selection & 0x01 != 0 || selection & 0x200 != 0,
        weight: if selection & 0x20 != 0 && weight < 600 { 700 } else { weight.clamp(100, 900) },
        family_name,
    })
}

/// The name table's English records: (name id, text). Windows (UTF-16) records first, then Mac
/// Roman ones read as ASCII.
fn name_records(t: &[u8]) -> Vec<(u16, String)> {
    let mut out = Vec::new();
    let (Some(count), Some(strings)) = (u16_at(t, 2), u16_at(t, 4)) else { return out };
    for i in 0..usize::from(count).min(512) {
        let at = 6 + i * 12;
        let (Some(platform), Some(language), Some(id), Some(len), Some(offset)) =
            (u16_at(t, at), u16_at(t, at + 4), u16_at(t, at + 6), u16_at(t, at + 8), u16_at(t, at + 10))
        else {
            break;
        };
        let english = (platform == 3 && language == 0x0409) || (platform == 1 && language == 0);
        if !english || !matches!(id, 1 | 2 | 6 | 16 | 17) {
            continue;
        }
        let from = usize::from(strings) + usize::from(offset);
        let Some(bytes) = t.get(from..from + usize::from(len)) else { continue };
        let text = if platform == 3 {
            String::from_utf16_lossy(&bytes.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect::<Vec<_>>())
        } else {
            bytes.iter().map(|&b| if b.is_ascii() { b as char } else { '?' }).collect()
        };
        // Windows names win over Mac ones.
        if platform == 3 {
            out.retain(|(i, _)| *i != id);
            out.push((id, text));
        } else if !out.iter().any(|(i, _)| *i == id) {
            out.push((id, text));
        }
    }
    out
}

fn index_file(path: &Path) -> Vec<Entry> {
    let Ok(meta) = std::fs::metadata(path) else { return Vec::new() };
    if meta.len() > MAX_BYTES {
        return Vec::new();
    }
    let Ok(file) = std::fs::File::open(path) else { return Vec::new() };
    let mut r = Reader { file };
    let Some(head) = r.read(0, 12) else { return Vec::new() };
    if head.get(0..4) == Some(b"ttcf") {
        let count = u32_at(&head, 8).unwrap_or(0).min(MAX_FACES);
        let Some(offsets) = r.read(12, 4 * count as usize) else { return Vec::new() };
        (0..count).filter_map(|i| read_face(&mut r, path, u64::from(u32_at(&offsets, i as usize * 4)?), i)).collect()
    } else {
        read_face(&mut r, path, 0, 0).into_iter().collect()
    }
}

/// The installed faces that allow embedding, indexed once.
fn installed() -> &'static [Entry] {
    static INDEX: OnceLock<Vec<Entry>> = OnceLock::new();
    INDEX.get_or_init(|| {
        if std::env::var_os("PDFCRAFT_SYSTEM_FONTS").is_some_and(|v| v == "0") {
            return Vec::new();
        }
        font_files(&system_font_dirs()).iter().flat_map(|p| index_file(p)).collect()
    })
}

/// Loaded font files, so a face used for many edits is read once.
fn load(path: &Path) -> Option<Arc<Vec<u8>>> {
    static CACHE: Mutex<Vec<(PathBuf, Arc<Vec<u8>>)>> = Mutex::new(Vec::new());
    // Every file still held by a face, cached or not: a file the cache let go of while a face has
    // it is the same `Arc` when read again, so faces of one file stay `same_font` (they are
    // compared by pointer) however many other fonts were loaded in between.
    static LIVE: Mutex<Vec<(PathBuf, std::sync::Weak<Vec<u8>>)>> = Mutex::new(Vec::new());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, b)) = cache.iter().find(|(p, _)| p == path) {
        return Some(b.clone());
    }
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    live.retain(|(_, w)| w.strong_count() > 0);
    let held = live.iter().find(|(p, _)| p == path).and_then(|(_, w)| w.upgrade());
    let bytes = match held {
        Some(b) => b,
        None => {
            let meta = std::fs::metadata(path).ok()?;
            if !meta.is_file() || meta.len() > MAX_BYTES {
                return None;
            }
            let b = Arc::new(std::fs::read(path).ok()?);
            live.push((path.to_path_buf(), Arc::downgrade(&b)));
            b
        }
    };
    drop(live);
    // Oldest first out: at most 16 files and MAX_CACHED_BYTES in all.
    while !cache.is_empty() && (cache.len() >= 16 || cache.iter().map(|(_, b)| b.len()).sum::<usize>() + bytes.len() > MAX_CACHED_BYTES) {
        cache.remove(0);
    }
    cache.push((path.to_path_buf(), bytes.clone()));
    Some(bytes)
}

/// The installed face for `base_font` (a PDF `/BaseFont`) in the given style: the face with that
/// PostScript name, else the face of the family nearest in weight and slant ([`nearest_entry`]).
fn installed_face(base_font: &str, want: Want) -> Option<Face> {
    let faces = installed();
    let ps = fold(untagged(base_font));
    let family = base_family(base_font);
    let entry = faces
        .iter()
        .find(|e| !e.postscript.is_empty() && e.postscript == ps)
        .or_else(|| nearest_entry(faces.iter().filter(|e| e.family == family), want))?;
    let bytes = load(&entry.path)?;
    FontRef::from_index(&bytes, entry.index).ok()?;
    Some(Face {
        bytes,
        index: entry.index,
        axes: Vec::new(),
        skew: 0.0,
        exact: true,
        family: entry.family_name.clone(),
        source: Source::Installed,
        fallbacks: Vec::new(),
    })
}

/// The face of a family nearest the wanted style: the smallest weight difference, a wrong slant
/// counting as 250 (a regular italic stands in for a missing light italic, a bold upright for a
/// missing bold italic). Between two weights equally far, the heavier one for a weight above 500
/// and the lighter one below 400, as CSS font matching does.
fn nearest_entry<'a>(entries: impl Iterator<Item = &'a Entry>, want: Want) -> Option<&'a Entry> {
    let wanted = f64::from(want.weight);
    entries.min_by_key(|e| {
        let w = f64::from(e.weight);
        let wrong_way = wanted > 500.0 && w < wanted || wanted < 400.0 && w > wanted;
        ((w - wanted).abs().round() as u32 + if e.italic != want.italic { 250 } else { 0 }) * 2 + u32::from(wrong_way)
    })
}

/// How a look-alike family is stored in the models folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// `<stem>-regular|bold|italic|bolditalic.ttf`.
    Static4,
    /// `<stem>-regular|bold.ttf`; italic is sheared.
    Static2,
    /// `<stem>.ttf` and `<stem>-italic.ttf`, each variable in `wght`.
    VarPair,
    /// `<stem>.ttf`, variable in `wght`; italic is sheared.
    VarUpright,
    /// `<stem>-light|regular|semibold|bold.ttf`, one file per weight; italic is sheared.
    Weights,
}

/// An open font that stands in for others: file stem (`lookalike-<stem>…`), family name, storage.
struct Alike {
    stem: &'static str,
    family: &'static str,
    kind: Kind,
}

const fn alike(stem: &'static str, family: &'static str, kind: Kind) -> Alike {
    Alike { stem, family, kind }
}

/// Every look-alike `cargo xtask models` fetches (`kind = "edit-font"` in ATTRIBUTION.toml).
const ALIKES: &[Alike] = &[
    alike("lookalike-carlito", "Carlito", Kind::Static4),
    alike("lookalike-caladea", "Caladea", Kind::Static4),
    alike("lookalike-arimo", "Arimo", Kind::VarPair),
    alike("lookalike-tinos", "Tinos", Kind::Static4),
    alike("lookalike-cousine", "Cousine", Kind::Static4),
    alike("lookalike-gelasio", "Gelasio", Kind::VarPair),
    alike("lookalike-ebgaramond", "EB Garamond", Kind::VarPair),
    alike("lookalike-librefranklin", "Libre Franklin", Kind::VarPair),
    alike("lookalike-librebaskerville", "Libre Baskerville", Kind::VarPair),
    alike("lookalike-librecaslon", "Libre Caslon Text", Kind::VarPair),
    alike("lookalike-notoserif", "Noto Serif", Kind::VarPair),
    alike("lookalike-notosans", "Noto Sans", Kind::VarPair),
    alike("lookalike-opensans", "Open Sans", Kind::VarPair),
    alike("lookalike-roboto", "Roboto", Kind::VarPair),
    alike("lookalike-cabin", "Cabin", Kind::VarPair),
    alike("lookalike-jost", "Jost", Kind::VarPair),
    alike("lookalike-inconsolata", "Inconsolata", Kind::VarUpright),
    alike("lookalike-firasans", "Fira Sans", Kind::Static4),
    alike("lookalike-lato", "Lato", Kind::Static4),
    alike("lookalike-comicneue", "Comic Neue", Kind::Static4),
    alike("lookalike-naskharabic", "Noto Naskh Arabic", Kind::VarUpright),
    alike("lookalike-sanshebrew", "Noto Sans Hebrew", Kind::VarUpright),
    alike("lookalike-sansdevanagari", "Noto Sans Devanagari", Kind::VarUpright),
    alike("lookalike-sanstamil", "Noto Sans Tamil", Kind::VarUpright),
    alike("lookalike-sansthai", "Noto Sans Thai", Kind::VarUpright),
    alike("lookalike-sansarmenian", "Noto Sans Armenian", Kind::VarUpright),
    alike("lookalike-sansgeorgian", "Noto Sans Georgian", Kind::VarUpright),
    alike("lookalike-nanumgothic", "Nanum Gothic", Kind::Static2),
    alike("lookalike-bizudpgothic", "BIZ UDPGothic", Kind::Static2),
    alike("lookalike-lxgwwenkai", "LXGW WenKai TC", Kind::Static2),
    alike("lookalike-lxgwwenkaigb", "LXGW WenKai", Kind::Static2),
    alike("lookalike-selawik", "Selawik", Kind::Weights),
    alike("lookalike-dejavusans", "DejaVu Sans", Kind::Static4),
    alike("lookalike-dejavusansmono", "DejaVu Sans Mono", Kind::Static4),
    alike("lookalike-dejavuserif", "DejaVu Serif", Kind::Static4),
    alike("lookalike-sansbengali", "Noto Sans Bengali", Kind::VarUpright),
    alike("lookalike-sansgujarati", "Noto Sans Gujarati", Kind::VarUpright),
    alike("lookalike-sansgurmukhi", "Noto Sans Gurmukhi", Kind::VarUpright),
    alike("lookalike-sanstelugu", "Noto Sans Telugu", Kind::VarUpright),
    alike("lookalike-sanskannada", "Noto Sans Kannada", Kind::VarUpright),
    alike("lookalike-sansmalayalam", "Noto Sans Malayalam", Kind::VarUpright),
    alike("lookalike-sanssinhala", "Noto Sans Sinhala", Kind::VarUpright),
    alike("lookalike-sanskhmer", "Noto Sans Khmer", Kind::VarUpright),
    alike("lookalike-sanslao", "Noto Sans Lao", Kind::VarUpright),
    alike("lookalike-sansmyanmar", "Noto Sans Myanmar", Kind::VarUpright),
    alike("lookalike-sansethiopic", "Noto Sans Ethiopic", Kind::VarUpright),
    alike("lookalike-sansmath", "Noto Sans Math", Kind::VarUpright),
    alike("lookalike-sanssymbols", "Noto Sans Symbols", Kind::VarUpright),
    alike("lookalike-sanssymbols2", "Noto Sans Symbols 2", Kind::VarUpright),
    // OFL-1.1 Handwriting Studio faces.
    alike("handwriting-caveat", "Caveat", Kind::VarUpright),
    alike("handwriting-kalam", "Kalam", Kind::Static2),
    alike("handwriting-patrickhand", "Patrick Hand", Kind::VarUpright),
    alike("handwriting-architectsdaughter", "Architects Daughter", Kind::VarUpright),
    alike("handwriting-indieflower", "Indie Flower", Kind::VarUpright),
    alike("handwriting-shadowsintolighttwo", "Shadows Into Light Two", Kind::VarUpright),
];

/// Mathematical symbols: General Punctuation's math marks aside, Letterlike Symbols, Arrows,
/// Mathematical Operators, Miscellaneous Technical, the Miscellaneous Mathematical Symbols, the
/// Supplemental Arrows and Operators, and Mathematical Alphanumeric Symbols.
fn math_char(c: char) -> bool {
    matches!(u32::from(c), 0x2100..=0x23FF | 0x27C0..=0x27EF | 0x27F0..=0x27FF | 0x2900..=0x2AFF | 0x2B00..=0x2BFF | 0x1D400..=0x1D7FF)
}

/// Symbols and pictographs: Enclosed Alphanumerics, Box Drawing to Dingbats (geometric shapes,
/// miscellaneous symbols), Braille, and the pictographs and emoji blocks.
fn symbol_char(c: char) -> bool {
    matches!(u32::from(c), 0x2400..=0x27BF | 0x2800..=0x28FF | 0x1F000..=0x1FBFF)
}

/// The faces for symbols no text face has, best first for `text`: mathematical ones first in
/// Noto Sans Math, dingbats and pictographs first in Noto Sans Symbols 2.
fn symbol_stems(text: &str) -> &'static [&'static str] {
    if text.chars().any(math_char) && !text.chars().any(symbol_char) {
        &["lookalike-sansmath", "lookalike-sanssymbols", "lookalike-sanssymbols2"]
    } else {
        &["lookalike-sanssymbols2", "lookalike-sanssymbols", "lookalike-sansmath"]
    }
}

/// Which look-alike stands in for which `/BaseFont` family: (folded family, with `*` after it for a
/// prefix or before it for a suffix, look-alike, whether it has that font's metrics). The first
/// match wins, so specific names come before the prefixes that would catch them.
const NAMES: &[(&str, &str, bool)] = &[
    // Fixed-pitch.
    ("couriernew", "lookalike-cousine", true),
    ("courier", "lookalike-cousine", true),
    ("liberationmono", "lookalike-cousine", true),
    ("cousine", "lookalike-cousine", true),
    ("nimbusmono*", "lookalike-cousine", true),
    ("consolas*", "lookalike-inconsolata", false),
    ("inconsolata*", "lookalike-inconsolata", true),
    ("courier*", "lookalike-cousine", false),
    ("lucidaconsole*", "lookalike-cousine", false),
    ("lucidasanstypewriter*", "lookalike-cousine", false),
    ("menlo*", "lookalike-cousine", false),
    ("monaco*", "lookalike-cousine", false),
    ("andalemono*", "lookalike-cousine", false),
    ("dejavusansmono*", "lookalike-dejavusansmono", true),
    ("bitstreamverasansmono*", "lookalike-dejavusansmono", true),
    ("sourcecodepro*", "lookalike-cousine", false),
    ("firamono*", "lookalike-cousine", false),
    ("robotomono*", "lookalike-cousine", false),
    ("ocr*", "lookalike-cousine", false),
    ("*mono", "lookalike-cousine", false),
    // Helvetica and Arial families.
    ("arial", "lookalike-arimo", true),
    ("helvetica", "lookalike-arimo", true),
    ("liberationsans", "lookalike-arimo", true),
    ("arimo", "lookalike-arimo", true),
    ("arialnova", "lookalike-arimo", true),
    ("nimbussan*", "lookalike-arimo", true),
    ("arial*", "lookalike-arimo", false),
    ("helvetica*", "lookalike-arimo", false),
    ("univers*", "lookalike-arimo", false),
    ("akzidenz*", "lookalike-arimo", false),
    ("swiss*", "lookalike-arimo", false),
    // Times.
    ("timesnewroman", "lookalike-tinos", true),
    ("times", "lookalike-tinos", true),
    ("timesroman", "lookalike-tinos", true),
    ("liberationserif", "lookalike-tinos", true),
    ("tinos", "lookalike-tinos", true),
    ("nimbusroman*", "lookalike-tinos", true),
    ("timesnewroman*", "lookalike-tinos", false),
    ("times*", "lookalike-tinos", false),
    // Office fonts.
    ("calibri", "lookalike-carlito", true),
    ("carlito", "lookalike-carlito", true),
    ("calibri*", "lookalike-carlito", false),
    ("candara*", "lookalike-carlito", false),
    ("corbel*", "lookalike-carlito", false),
    ("cambria", "lookalike-caladea", true),
    ("caladea", "lookalike-caladea", true),
    ("cambria*", "lookalike-caladea", false),
    ("constantia*", "lookalike-caladea", false),
    ("georgia", "lookalike-gelasio", true),
    ("gelasio", "lookalike-gelasio", true),
    ("georgia*", "lookalike-gelasio", false),
    // Humanist and grotesque sans.
    // Verdana and Tahoma are wider than most sans faces; DejaVu Sans (from Bitstream Vera, which
    // Verdana inspired) is the closest open one. No metric source for them is at hand, so they are
    // not taken as exact: glyphs are fitted to the widths the PDF itself gives.
    ("verdana*", "lookalike-dejavusans", false),
    ("tahoma*", "lookalike-dejavusans", false),
    ("segoeuisymbol*", "lookalike-notosans", false),
    ("segoeuiemoji*", "lookalike-notosans", false),
    ("segoeuihistoric*", "lookalike-notosans", false),
    ("segoeui*", "lookalike-selawik", true),
    ("segoe*", "lookalike-notosans", false),
    ("notosans*", "lookalike-notosans", true),
    ("dejavusanscondensed*", "lookalike-dejavusans", false),
    ("dejavusansextralight*", "lookalike-dejavusans", false),
    ("dejavusans*", "lookalike-dejavusans", true),
    ("bitstreamverasans*", "lookalike-dejavusans", true),
    ("lucidasans*", "lookalike-notosans", false),
    ("lucidagrande*", "lookalike-notosans", false),
    ("geneva*", "lookalike-notosans", false),
    ("sfpro*", "lookalike-notosans", false),
    ("opensans*", "lookalike-opensans", true),
    ("myriad*", "lookalike-opensans", false),
    ("sourcesans*", "lookalike-opensans", false),
    ("optima*", "lookalike-opensans", false),
    ("frutiger*", "lookalike-opensans", false),
    ("avenir*", "lookalike-opensans", false),
    ("ptsans*", "lookalike-opensans", false),
    ("trebuchet*", "lookalike-firasans", false),
    ("firasans*", "lookalike-firasans", true),
    ("roboto*", "lookalike-roboto", true),
    ("droidsans*", "lookalike-roboto", false),
    ("lato*", "lookalike-lato", true),
    ("franklingothic*", "lookalike-librefranklin", false),
    ("frankgothic*", "lookalike-librefranklin", false),
    ("librefranklin*", "lookalike-librefranklin", true),
    ("newsgothic*", "lookalike-librefranklin", false),
    ("gillsans*", "lookalike-cabin", false),
    ("cabin*", "lookalike-cabin", true),
    ("futura*", "lookalike-jost", false),
    ("centurygothic*", "lookalike-jost", false),
    ("avantgarde*", "lookalike-jost", false),
    ("itcavantgarde*", "lookalike-jost", false),
    ("jost*", "lookalike-jost", true),
    ("comicsans*", "lookalike-comicneue", false),
    ("comicneue*", "lookalike-comicneue", true),
    // Handwriting / script faces.
    ("caveat*", "handwriting-caveat", true),
    ("kalam*", "handwriting-kalam", true),
    ("patrickhand*", "handwriting-patrickhand", true),
    ("architectsdaughter*", "handwriting-architectsdaughter", true),
    ("indieflower*", "handwriting-indieflower", true),
    ("shadowsintolight*", "handwriting-shadowsintolighttwo", true),
    ("segoescript*", "handwriting-kalam", false),
    ("segoeprint*", "handwriting-patrickhand", false),
    ("inkfree*", "handwriting-indieflower", false),
    ("bradleyhand*", "handwriting-caveat", false),
    ("lucidahandwriting*", "handwriting-caveat", false),
    ("kristen*", "handwriting-indieflower", false),
    // Serif.
    ("garamond*", "lookalike-ebgaramond", false),
    ("adobegaramond*", "lookalike-ebgaramond", false),
    ("ebgaramond*", "lookalike-ebgaramond", true),
    ("minion*", "lookalike-ebgaramond", false),
    ("sabon*", "lookalike-ebgaramond", false),
    ("baskerville*", "lookalike-librebaskerville", false),
    ("librebaskerville*", "lookalike-librebaskerville", true),
    ("palatino*", "lookalike-librebaskerville", false),
    ("bookantiqua*", "lookalike-librebaskerville", false),
    ("bookman*", "lookalike-librebaskerville", false),
    ("caslon*", "lookalike-librecaslon", false),
    ("adobecaslon*", "lookalike-librecaslon", false),
    ("librecaslon*", "lookalike-librecaslon", true),
    ("notoserif*", "lookalike-notoserif", true),
    ("sourceserif*", "lookalike-notoserif", false),
    ("dejavuserifcondensed*", "lookalike-dejavuserif", false),
    ("dejavuserif*", "lookalike-dejavuserif", true),
    ("bitstreamveraserif*", "lookalike-dejavuserif", true),
    ("droidserif*", "lookalike-notoserif", false),
    ("centuryschoolbook*", "lookalike-notoserif", false),
    ("newcenturyschlbk*", "lookalike-notoserif", false),
    ("century*", "lookalike-notoserif", false),
];

fn matches_pattern(pattern: &str, family: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        family.starts_with(prefix)
    } else if let Some(suffix) = pattern.strip_prefix('*') {
        family.ends_with(suffix)
    } else {
        family == pattern
    }
}

fn alike_by_stem(stem: &str) -> Option<&'static Alike> {
    ALIKES.iter().find(|a| a.stem == stem)
}

/// The look-alike for a `/BaseFont` by its name alone, and whether it has that font's metrics.
fn alike_for_name(base_font: &str) -> Option<(&'static Alike, bool)> {
    let family = base_family(base_font);
    NAMES.iter().find(|(p, ..)| matches_pattern(p, &family)).and_then(|(_, stem, exact)| Some((alike_by_stem(stem)?, *exact)))
}

/// The look-alike family that stands in for `base_font` by its name ("Carlito" for "Calibri-Bold",
/// "Noto Sans" for "Verdana"), `None` for a name this table does not know. No fonts are read.
pub fn look_alike_family(base_font: &str) -> Option<&'static str> {
    alike_for_name(base_font).map(|(a, _)| a.family)
}

/// What kind of face a font is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generic {
    Serif,
    Sans,
    Mono,
}

/// The generic kind of a font: `/Flags` FixedPitch (bit 1) or Serif (bit 2), else hints in the name
/// ("Mono", "Courier", "Roman", "Serif" without "Sans"), else sans-serif.
pub fn generic_kind(base_font: &str, flags: u32) -> Generic {
    let name = fold(untagged(base_font));
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    if flags & 1 != 0 || has(&["mono", "courier", "typewriter", "consol", "teletype"]) {
        Generic::Mono
    } else if flags & 2 != 0
        || (has(&["serif"]) && !has(&["sans"]))
        || has(&["roman", "antiqua", "mincho", "garamond", "didot", "bodoni", "palatino", "minion", "bookman"])
    {
        Generic::Serif
    } else {
        Generic::Sans
    }
}

fn generic_stem(kind: Generic) -> &'static str {
    match kind {
        Generic::Serif => "lookalike-notoserif",
        Generic::Sans => "lookalike-notosans",
        Generic::Mono => "lookalike-cousine",
    }
}

/// Scripts that need a face of their own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    Arabic,
    Hebrew,
    Devanagari,
    Tamil,
    Thai,
    Armenian,
    Georgian,
    Hangul,
    Kana,
    Han,
    Bengali,
    Gurmukhi,
    Gujarati,
    Telugu,
    Kannada,
    Malayalam,
    Sinhala,
    Khmer,
    Lao,
    Myanmar,
    Ethiopic,
}

impl Script {
    fn of(c: char) -> Option<Script> {
        let u = u32::from(c);
        let any = |ranges: &[(u32, u32)]| ranges.iter().any(|&(a, b)| (a..=b).contains(&u));
        Some(if any(&[(0x0600, 0x06FF), (0x0750, 0x077F), (0x08A0, 0x08FF), (0xFB50, 0xFDFF), (0xFE70, 0xFEFF)]) {
            Script::Arabic
        } else if any(&[(0x0590, 0x05FF), (0xFB1D, 0xFB4F)]) {
            Script::Hebrew
        } else if any(&[(0x0900, 0x097F), (0xA8E0, 0xA8FF)]) {
            Script::Devanagari
        } else if any(&[(0x0980, 0x09FF)]) {
            Script::Bengali
        } else if any(&[(0x0A00, 0x0A7F)]) {
            Script::Gurmukhi
        } else if any(&[(0x0A80, 0x0AFF)]) {
            Script::Gujarati
        } else if any(&[(0x0B80, 0x0BFF)]) {
            Script::Tamil
        } else if any(&[(0x0C00, 0x0C7F)]) {
            Script::Telugu
        } else if any(&[(0x0C80, 0x0CFF)]) {
            Script::Kannada
        } else if any(&[(0x0D00, 0x0D7F)]) {
            Script::Malayalam
        } else if any(&[(0x0D80, 0x0DFF), (0x111E0, 0x111FF)]) {
            Script::Sinhala
        } else if any(&[(0x1780, 0x17FF), (0x19E0, 0x19FF)]) {
            Script::Khmer
        } else if any(&[(0x0E80, 0x0EFF)]) {
            Script::Lao
        } else if any(&[(0x1000, 0x109F), (0xA9E0, 0xA9FF), (0xAA60, 0xAA7F)]) {
            Script::Myanmar
        } else if any(&[(0x1200, 0x139F), (0x2D80, 0x2DDF), (0xAB00, 0xAB2F)]) {
            Script::Ethiopic
        } else if any(&[(0x0E00, 0x0E7F)]) {
            Script::Thai
        } else if any(&[(0x0530, 0x058F), (0xFB13, 0xFB17)]) {
            Script::Armenian
        } else if any(&[(0x10A0, 0x10FF), (0x1C90, 0x1CBF), (0x2D00, 0x2D2F)]) {
            Script::Georgian
        } else if any(&[(0x1100, 0x11FF), (0x3130, 0x318F), (0xA960, 0xA97F), (0xAC00, 0xD7FF)]) {
            Script::Hangul
        } else if any(&[(0x3040, 0x30FF), (0x31F0, 0x31FF), (0xFF66, 0xFF9F)]) {
            Script::Kana
        } else if any(&[
            (0x2E80, 0x2FDF),
            (0x3000, 0x303F),
            (0x3400, 0x4DBF),
            (0x4E00, 0x9FFF),
            (0xF900, 0xFAFF),
            (0xFF00, 0xFF65),
            (0xFFE0, 0xFFEE),
            (0x20000, 0x2FA1F),
        ]) {
            Script::Han
        } else {
            return None;
        })
    }

    /// The look-alikes that carry this script, best first. `text` is the text being drawn: Han
    /// characters are drawn in the face of the language they look like (see [`han_variant`]).
    fn stems(self, text: &str) -> &'static [&'static str] {
        match self {
            Script::Han => match han_variant(text) {
                HanVariant::Simplified => &["lookalike-lxgwwenkaigb", "lookalike-bizudpgothic", "lookalike-lxgwwenkai"],
                HanVariant::Traditional => &["lookalike-lxgwwenkai", "lookalike-bizudpgothic", "lookalike-lxgwwenkaigb"],
                HanVariant::Japanese => &["lookalike-bizudpgothic", "lookalike-lxgwwenkai", "lookalike-lxgwwenkaigb"],
                HanVariant::Unknown => &["lookalike-bizudpgothic", "lookalike-lxgwwenkaigb", "lookalike-lxgwwenkai"],
            },
            Script::Bengali => &["lookalike-sansbengali"],
            Script::Gurmukhi => &["lookalike-sansgurmukhi"],
            Script::Gujarati => &["lookalike-sansgujarati"],
            Script::Telugu => &["lookalike-sanstelugu"],
            Script::Kannada => &["lookalike-sanskannada"],
            Script::Malayalam => &["lookalike-sansmalayalam"],
            Script::Sinhala => &["lookalike-sanssinhala"],
            Script::Khmer => &["lookalike-sanskhmer"],
            Script::Lao => &["lookalike-sanslao"],
            Script::Myanmar => &["lookalike-sansmyanmar"],
            Script::Ethiopic => &["lookalike-sansethiopic"],
            Script::Arabic => &["lookalike-naskharabic"],
            Script::Hebrew => &["lookalike-sanshebrew"],
            Script::Devanagari => &["lookalike-sansdevanagari"],
            Script::Tamil => &["lookalike-sanstamil"],
            Script::Thai => &["lookalike-sansthai"],
            Script::Armenian => &["lookalike-sansarmenian"],
            Script::Georgian => &["lookalike-sansgeorgian"],
            Script::Hangul => &["lookalike-nanumgothic"],
            Script::Kana => &["lookalike-bizudpgothic"],
        }
    }
}

/// Which Chinese or Japanese form a text's Han characters look like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HanVariant {
    /// Characters used only in Simplified Chinese, and none used only in Traditional.
    Simplified,
    /// The reverse.
    Traditional,
    /// Kana or Hangul in the text: the kanji are Japanese (or Korean hanja).
    Japanese,
    /// Nothing tells: the characters are shared by all of them.
    Unknown,
}

/// Common characters that Japanese does not use in this form but Simplified Chinese does.
const SIMPLIFIED_ONLY: &str = "们这个为说话对来时长门问间动书见观员气马鸟鱼贝车风飞龙发农产华经开关专东买卖乐亲儿协单让认设该读调谁请谈贵赛转软输还进过运远选邮钱钟铁错键阅队阳阴难际须题颜额饭饮馆驾验鲜鸡齐齿龄";
/// The Traditional counterparts that Japanese does not use in this form.
const TRADITIONAL_ONLY: &str = "們說對來觀氣發產經關專賣樂兒寫單讓轉閱顏驗雞黃齊齒齡";

fn han_variant(text: &str) -> HanVariant {
    let mut simplified = false;
    let mut traditional = false;
    for c in text.chars() {
        match Script::of(c) {
            Some(Script::Kana | Script::Hangul) => return HanVariant::Japanese,
            Some(Script::Han) => {
                simplified |= SIMPLIFIED_ONLY.contains(c);
                traditional |= TRADITIONAL_ONLY.contains(c);
            }
            _ => {}
        }
    }
    match (simplified, traditional) {
        (true, false) => HanVariant::Simplified,
        (false, true) => HanVariant::Traditional,
        _ => HanVariant::Unknown,
    }
}

/// The scripts of `text` that need their own face, in order of first appearance.
pub fn scripts_of(text: &str) -> Vec<Script> {
    let mut out = Vec::new();
    for c in text.chars() {
        if let Some(s) = Script::of(c)
            && !out.contains(&s)
        {
            out.push(s);
        }
    }
    out
}

/// Shear of an italic made by slanting an upright face (12 degrees).
const SLANT: f64 = 0.2126;

/// The directories look-alike fonts are found in: those the OCR models are (`PDFCRAFT_MODELS`,
/// beside the executable in every release layout, the source tree's `assets/models`).
pub fn look_alike_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = std::env::var_os("PDFCRAFT_MODELS") {
        dirs.push(PathBuf::from(d));
    }
    if let Some(exe) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        dirs.extend([exe.join("models"), exe.join("../Resources/models"), exe.join("../share/pdfcraft/models")]);
    }
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/models"));
    dirs
}

/// The style a face is wanted in.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Want {
    bold: bool,
    italic: bool,
    /// Weight for variable faces (100 to 900).
    weight: f32,
}

fn open_alike(a: &Alike, want: Want, mut exact: bool) -> Option<Face> {
    let Want { bold, italic, weight } = want;
    let stem = a.stem;
    let axes = || vec![("wght", weight)];
    let (file, axes, skew) = match a.kind {
        Kind::Static4 => {
            let style = match (bold, italic) {
                (false, false) => "regular",
                (true, false) => "bold",
                (false, true) => "italic",
                (true, true) => "bolditalic",
            };
            (format!("{stem}-{style}.ttf"), Vec::new(), 0.0)
        }
        Kind::Static2 => (format!("{stem}-{}.ttf", if bold { "bold" } else { "regular" }), Vec::new(), if italic { SLANT } else { 0.0 }),
        Kind::VarPair => (format!("{stem}{}.ttf", if italic { "-italic" } else { "" }), axes(), 0.0),
        Kind::VarUpright => (format!("{stem}.ttf"), axes(), if italic { SLANT } else { 0.0 }),
        Kind::Weights => {
            let style = match weight {
                w if w < 350.0 => "light",
                w if w <= 550.0 => "regular",
                w if w <= 650.0 => "semibold",
                _ => "bold",
            };
            // A semibold file stands in for another maker's semibold with other advances, and a
            // sheared italic is not the original's italic: neither is metric-compatible.
            let skew = if italic { SLANT } else { 0.0 };
            exact = exact && style != "semibold" && skew == 0.0;
            (format!("{stem}-{style}.ttf"), Vec::new(), skew)
        }
    };
    let bytes = look_alike_dirs().iter().map(|d| d.join(&file)).find(|p| p.is_file()).and_then(|p| load(&p))?;
    FontRef::from_index(&bytes, 0).ok()?;
    Some(Face { bytes, index: 0, axes, skew, exact, family: a.family.to_string(), source: Source::LookAlike, fallbacks: Vec::new() })
}

/// The look-alikes to try for a font and a text, best first, with whether each has the font's
/// metrics: the one named for the font, then those for the scripts in the text, then the generic
/// face for the font's kind, then Noto Sans and Noto Serif (which cover Latin, Greek and Cyrillic
/// widely). No files are read.
fn plan(base_font: &str, flags: u32, text: &str) -> Vec<(&'static Alike, bool)> {
    let mut out: Vec<(&'static Alike, bool)> = Vec::new();
    let mut push = |stem: &str, exact: bool| {
        if let Some(a) = alike_by_stem(stem)
            && !out.iter().any(|(o, _)| o.stem == stem)
        {
            out.push((a, exact));
        }
    };
    if let Some((a, exact)) = alike_for_name(base_font) {
        push(a.stem, exact);
    }
    for script in scripts_of(text) {
        for stem in script.stems(text) {
            push(stem, false);
        }
    }
    push(generic_stem(generic_kind(base_font, flags)), false);
    for stem in ["lookalike-notosans", "lookalike-notoserif"] {
        push(stem, false);
    }
    // Symbols the text faces lack (∶, ⊕, dingbats, 👍): only reached when no face before has them.
    if text.chars().any(|c| math_char(c) || symbol_char(c) || u32::from(c) >= 0x2000 && !c.is_alphanumeric() && !c.is_whitespace()) {
        for stem in symbol_stems(text) {
            push(stem, false);
        }
    }
    out
}

/// The weight a style word, abbreviation or number in the name gives, if any
/// ([`crate::weight::named_style`]).
#[cfg(test)]
fn weight_from_name(base_font: &str) -> Option<f64> {
    crate::weight::named_style(base_font).weight
}

/// The style a face is wanted in: the weight the name gives ([`crate::weight::named_style`]), else
/// `weight` (a font's resolved weight, [`crate::pdf::Metrics::weight`], or `/FontWeight`; 0 if
/// unknown), else bold for ForceBold; italic from the name, a non-zero italic angle or the Italic
/// flag. `bold` (the nearer of a regular and a bold file) from 550.
fn want_from_descriptor(base_font: &str, weight: f64, italic_angle: f64, flags: u32) -> Want {
    let named = crate::weight::named_style(base_font);
    let weight = if weight.is_finite() { weight } else { 0.0 };
    let w = named.weight.unwrap_or(if weight > 0.0 {
        weight
    } else if flags & 262_144 != 0 {
        700.0
    } else {
        400.0
    });
    let w = w.clamp(100.0, 900.0);
    let italic = named.italic || (italic_angle.is_finite() && italic_angle.abs() > 0.1) || flags & 64 != 0;
    Want { bold: w >= 550.0, italic, weight: w as f32 }
}

/// The installed font, else the first look-alike in [`plan`] that has glyphs for `text`. `stroke`
/// is the stroke thickness of the font's own glyphs ([`crate::weight::program_stroke`]), when its
/// program is embedded: a look-alike without the font's metrics then takes the weight whose
/// strokes are as thick ([`stroke_weight`]).
fn choose(base_font: &str, want: Want, flags: u32, text: &str, stroke: Option<f64>) -> Option<Face> {
    let needs = |f: &Face| text.is_empty() || f.covers(text.chars());
    if let Some(f) = installed_face(base_font, want).filter(|f| needs(f)) {
        return Some(f);
    }
    let named = crate::weight::named_style(base_font).weight;
    plan(base_font, flags, text)
        .into_iter()
        .filter_map(|(a, exact)| {
            let want = match stroke {
                Some(target) if !exact && scripts_of(text).is_empty() => stroke_weight(a, want, target, named),
                _ => want,
            };
            open_alike(a, want, exact)
        })
        .find(|f| needs(f))
}

/// Latin letters and digits a look-alike's strokes are measured on.
const STROKE_REFERENCE: &str = "aeinorstudhHEONRSTD0123";

/// `want` with the weight at which look-alike `a` draws strokes `target` thick (em), within 150 of
/// the weight the font's name gives (`named`), if it gives one: the name says what the designer
/// called the face, the strokes how dark it is next to the look-alike.
fn stroke_weight(a: &Alike, want: Want, target: f64, named: Option<f64>) -> Want {
    let curve = stroke_curve(a, want.italic);
    let Some(w) = crate::weight::weight_for_stroke(&curve, target) else { return want };
    let (low, high) = named.map_or((100.0, 900.0), |n| ((n - 150.0).max(100.0), (n + 150.0).min(900.0)));
    let w = w.clamp(low, high);
    Want { bold: w >= 550.0, italic: want.italic, weight: w as f32 }
}

/// (weight, stroke thickness in em) of look-alike `a`'s instances, lightest first: its `wght`
/// axis every 50 units, or its files. Measured once per family and slant.
fn stroke_curve(a: &Alike, italic: bool) -> Vec<(f64, f64)> {
    type Curves = Vec<(&'static str, bool, Vec<(f64, f64)>)>;
    static CURVES: Mutex<Curves> = Mutex::new(Vec::new());
    if let Some((.., c)) = CURVES.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(stem, i, _)| *stem == a.stem && *i == italic) {
        return c.clone();
    }
    let at = |weight: f64| Want { bold: weight >= 550.0, italic, weight: weight as f32 };
    let measure = |face: &Face| face.stroke(STROKE_REFERENCE);
    let mut curve: Vec<(f64, f64)> = Vec::new();
    match a.kind {
        Kind::VarPair | Kind::VarUpright => {
            if let Some(face) = open_alike(a, at(400.0), false)
                && let Some(font) = face.font()
                && let Some(axis) = font.axes().iter().find(|x| x.tag() == skrifa::Tag::new(b"wght"))
            {
                let (min, max) = (f64::from(axis.min_value()), f64::from(axis.max_value()));
                let mut w = min;
                while w <= max + 0.5 && curve.len() < 20 {
                    if let Some(s) = measure(&face.clone().with_axes(vec![("wght", w as f32)])) {
                        curve.push((w, s));
                    }
                    w += 50.0;
                }
            }
        }
        Kind::Static4 | Kind::Static2 => {
            for w in [400.0, 700.0] {
                if let Some(s) = open_alike(a, at(w), false).as_ref().and_then(measure) {
                    curve.push((w, s));
                }
            }
        }
        Kind::Weights => {
            for w in [300.0, 400.0, 600.0, 700.0] {
                if let Some(s) = open_alike(a, at(w), false).as_ref().and_then(measure) {
                    curve.push((w, s));
                }
            }
        }
    }
    // Strokes thicken with the weight; a curve that doesn't is not used.
    if curve.windows(2).any(|p| p[1].1 < p[0].1) {
        curve.clear();
    }
    let mut cache = CURVES.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() < 128 {
        cache.push((a.stem, italic, curve.clone()));
    }
    curve
}

thread_local! {
    /// A face (or none) that replaces the search on this thread: tests must not depend on the
    /// fonts installed where they run.
    static OVERRIDE: std::cell::RefCell<Option<Option<Face>>> = const { std::cell::RefCell::new(None) };
}

/// Make [`face_for`] and [`face_covering`] on the calling thread answer `face` (or nothing)
/// instead of searching installed and look-alike fonts. For tests.
pub fn override_on_this_thread(face: Option<Face>) {
    OVERRIDE.with(|o| *o.borrow_mut() = Some(face));
}

fn overridden() -> Option<Option<Face>> {
    OVERRIDE.with(|o| o.borrow().clone())
}

impl Face {
    /// This face as a look-alike that is not metric-compatible with the font it replaces (so its
    /// glyphs are fitted to the original's advances). For tests and tools.
    pub fn as_look_alike(mut self) -> Face {
        self.exact = false;
        self.source = Source::LookAlike;
        self
    }

    /// The face's pair kerning (its `GPOS` or `kern` table), when it has any.
    pub fn kerning(&self) -> Option<crate::kerning::PairKerning> {
        crate::kerning::PairKerning::new(self.bytes.clone(), self.index)
    }

    /// This face at the variable-font axis values `axes` (tag, value). For tests and tools.
    pub fn with_axes(mut self, axes: Vec<(&'static str, f32)>) -> Face {
        self.axes = axes;
        self
    }

    /// The thickness of the face's strokes in em ([`crate::weight::stroke_of`]), measured on the
    /// characters of `chars` it has, at its axis values; `None` when it has too few of them.
    pub fn stroke(&self, chars: &str) -> Option<f64> {
        use skrifa::raw::TableProvider as _;
        let font = self.font()?;
        let upem = f64::from(font.head().ok()?.units_per_em());
        let location = self.location(&font);
        let charmap = font.charmap();
        let outlines = font.outline_glyphs();
        let glyphs: Vec<skrifa::GlyphId> = chars.chars().filter_map(|c| charmap.map(c)).take(64).collect();
        let count = u32::try_from(glyphs.len()).ok()?.saturating_add(1);
        crate::weight::stroke_of(upem, count, |i, pen| {
            let Some(gid) = i.checked_sub(1).and_then(|k| glyphs.get(k as usize)) else { return false };
            let settings = DrawSettings::unhinted(Size::unscaled(), LocationRef::from(&location));
            crate::glyf_guard::drawable(&font, *gid) && outlines.get(*gid).is_some_and(|g| g.draw(settings, pen).is_ok())
        })
    }

    /// This face sheared by `skew` (x += y * skew), as for an italic the family has no file for.
    #[cfg(test)]
    pub(crate) fn with_skew(mut self, skew: f64) -> Face {
        self.skew = skew;
        self
    }

    /// The first face of a craft-fonts font (openly licensed, OFL-1.1: a subset of it may go into a
    /// document whatever its `fsType` says), drawn as it is. The font's bytes are copied once.
    pub fn from_craft(font: &crate::CraftFont) -> Option<Face> {
        static CACHE: Mutex<Vec<(usize, Arc<Vec<u8>>)>> = Mutex::new(Vec::new());
        let key = font.bytes.as_ptr() as usize;
        let bytes = {
            let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            match cache.iter().find(|(k, _)| *k == key) {
                Some((_, b)) => b.clone(),
                None => {
                    let b = Arc::new(font.bytes.to_vec());
                    if cache.len() < 16 {
                        cache.push((key, b.clone()));
                    }
                    b
                }
            }
        };
        FontRef::from_index(&bytes, 0).ok()?;
        Some(Face {
            bytes,
            index: 0,
            axes: Vec::new(),
            skew: 0.0,
            exact: true,
            family: font.family.to_string(),
            source: Source::LookAlike,
            fallbacks: Vec::new(),
        })
    }

    /// The first face in the font file at `path`, under `family`. For tests and tools.
    pub fn from_file(path: &Path, family: &str, source: Source) -> Option<Face> {
        let bytes = load(path)?;
        FontRef::from_index(&bytes, 0).ok()?;
        Some(Face { bytes, index: 0, axes: Vec::new(), skew: 0.0, exact: true, family: family.to_string(), source, fallbacks: Vec::new() })
    }
}

/// The family a PDF `/BaseFont` belongs to, as fonts name it ("Times New Roman" for
/// "ABCDEF+TimesNewRomanPS-BoldMT"): the installed family with that PostScript or family name,
/// else the name split at its capitals, without a subset tag, style suffix or `PS`/`MT`.
pub fn family_name(base_font: &str) -> String {
    let ps = fold(untagged(base_font));
    let family = base_family(base_font);
    if std::env::var_os("PDFCRAFT_SYSTEM_FONTS").is_none_or(|v| v != "0")
        && let Some(e) = installed().iter().find(|e| e.postscript == ps).or_else(|| installed().iter().find(|e| e.family == family))
    {
        return e.family_name.clone();
    }
    let name = untagged(base_font);
    let stem = name.split(['-', ',']).next().unwrap_or(name);
    let stem = ["PSMT", "MT", "PS"].iter().find_map(|s| stem.strip_suffix(s).filter(|r| r.len() > 2)).unwrap_or(stem);
    let mut out = String::with_capacity(stem.len() + 4);
    let chars: Vec<char> = stem.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|j| chars.get(j)).copied();
        let next = chars.get(i + 1).copied();
        // A capital starts a word after a lower-case letter, or ends a run of capitals ("PTSans").
        if c.is_uppercase() && prev.is_some_and(|p| p.is_lowercase() || p.is_uppercase() && next.is_some_and(char::is_lowercase)) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Available OFL-1.1 handwriting faces for Handwriting Studio synthesis and style matching:
/// `(family_name, short_description)`.
pub const HANDWRITING_FAMILIES: &[(&str, &str)] = &[
    ("Caveat", "Flowing cursive-print handwriting"),
    ("Kalam", "Natural ballpoint-pen handwriting"),
    ("Patrick Hand", "Neat upright printed handwriting"),
    ("Architects Daughter", "Crisp architectural block print"),
    ("Indie Flower", "Casual open-loop handwriting"),
    ("Shadows Into Light Two", "Slender fine-pen handwriting"),
    ("Dancing Script", "Formal connected script"),
];

/// Return the bundled `Dancing Script` face (always available offline even without `assets/models`).
pub fn dancing_script_face(skew: f64) -> Option<Face> {
    let bytes = Arc::new(crate::script::FONT.to_vec());
    FontRef::from_index(&bytes, 0).ok()?;
    Some(Face {
        bytes,
        index: 0,
        axes: Vec::new(),
        skew: if skew.is_finite() { skew.clamp(-0.6, 0.6) } else { 0.0 },
        exact: true,
        family: "Dancing Script".to_string(),
        source: Source::LookAlike,
        fallbacks: Vec::new(),
    })
}

/// Load a handwriting face by `family` (e.g. `"Caveat"`, `"Kalam"`, `"Patrick Hand"`,
/// `"Architects Daughter"`, `"Indie Flower"`, `"Shadows Into Light Two"`, `"Dancing Script"`),
/// with optional bold weight and custom horizontal slant tangent `skew`.
pub fn handwriting_face(family: &str, bold: bool, skew: f64) -> Option<Face> {
    let clean_skew = if skew.is_finite() { skew.clamp(-0.6, 0.6) } else { 0.0 };
    if family.eq_ignore_ascii_case("Dancing Script") || family.eq_ignore_ascii_case("DancingScript") {
        return dancing_script_face(clean_skew);
    }
    let want = Want { bold, italic: false, weight: if bold { 700.0 } else { 400.0 } };
    let stem = match fold(family).as_str() {
        "caveat" => "handwriting-caveat",
        "kalam" => "handwriting-kalam",
        "patrickhand" => "handwriting-patrickhand",
        "architectsdaughter" => "handwriting-architectsdaughter",
        "indieflower" => "handwriting-indieflower",
        "shadowsintolighttwo" | "shadowsintolight" => "handwriting-shadowsintolighttwo",
        _ => return alike_for_name(family).and_then(|(a, exact)| open_alike(a, want, exact)).or_else(|| dancing_script_face(clean_skew)),
    };
    let mut face = alike_by_stem(stem).and_then(|a| open_alike(a, want, true)).or_else(|| dancing_script_face(clean_skew))?;
    face.skew = clean_skew;
    Some(face)
}

/// Load every available OFL-1.1 handwriting face for automatic style correlation. Always includes
/// at least bundled `Dancing Script`.
pub fn all_handwriting_faces(bold: bool, skew: f64) -> Vec<Face> {
    let mut out = Vec::new();
    for &(family, _) in HANDWRITING_FAMILIES {
        if let Some(f) = handwriting_face(family, bold, skew)
            && !out.iter().any(|existing: &Face| existing.family == f.family)
        {
            out.push(f);
        }
    }
    out
}

/// The best face to draw `base_font`'s missing glyphs in: the font itself if installed (and its
/// licence allows embedding), else its look-alike, else the generic face for its kind (serif, sans,
/// fixed-pitch). `None` only when no look-alike fonts are available at all.
pub fn face_for(base_font: &str, bold: bool, italic: bool) -> Option<Face> {
    if let Some(face) = overridden() {
        return face;
    }
    let want = want_from_descriptor(base_font, if bold { 700.0 } else { 400.0 }, if italic { -12.0 } else { 0.0 }, 0);
    choose(base_font, want, 0, "", None)
}

/// [`face_for`], keeping only a face with glyphs for all of `text`: the installed font, then the
/// look-alike for its name, then faces for the scripts of the text and the generic face for the
/// font's kind.
pub fn face_covering(base_font: &str, bold: bool, italic: bool, text: &str) -> Option<Face> {
    face_for_descriptor(base_font, if bold { 700.0 } else { 400.0 }, if italic { -12.0 } else { 0.0 }, 0, text)
}

/// [`face_covering`] for a font known by its descriptor: `weight` (`/FontWeight`, 400 regular, 700
/// bold; 0 if unknown), `italic_angle` (`/ItalicAngle`) and `flags` (`/Flags`: FixedPitch 1, Serif 2,
/// Italic 64, ForceBold 262144) decide the weight, the slant and the generic fallback when the name
/// (`Bold`, `Italic`, a family this crate knows) does not say.
pub fn face_for_descriptor(base_font: &str, weight: f64, italic_angle: f64, flags: u32, text: &str) -> Option<Face> {
    face_for_descriptor_stroked(base_font, weight, italic_angle, flags, None, text)
}

/// [`face_for_descriptor`] for a font whose own glyphs' stroke thickness (em,
/// [`crate::pdf::Metrics::stroke`]) is known: a look-alike without its metrics takes the weight
/// that draws strokes as thick.
pub fn face_for_descriptor_stroked(base_font: &str, weight: f64, italic_angle: f64, flags: u32, stroke: Option<f64>, text: &str) -> Option<Face> {
    if let Some(face) = overridden() {
        return face.filter(|f| f.covers(text.chars()));
    }
    choose(base_font, want_from_descriptor(base_font, weight, italic_angle, flags), flags, text, stroke)
}

/// A piece of a text that one face draws.
pub type FaceRun = (std::ops::Range<usize>, Face);

/// The text cut into stretches of one script: (byte range, script, or `None` for text that needs
/// no face of its own: Latin, Greek, Cyrillic). Spaces, digits, punctuation and marks go with the
/// stretch before them (a text that starts with them starts with a stretch of its own).
fn script_stretches(text: &str) -> Vec<(std::ops::Range<usize>, Option<Script>)> {
    let mut out: Vec<(std::ops::Range<usize>, Option<Script>)> = Vec::new();
    for (at, c) in text.char_indices() {
        let end = at + c.len_utf8();
        let script = Script::of(c);
        let neutral = script.is_none() && !c.is_alphabetic();
        match out.last_mut() {
            Some((range, current)) if neutral || *current == script => range.end = end,
            _ => out.push((at..end, script)),
        }
    }
    out
}

/// A face for each stretch of `text` that is in one script (`Hello مرحبا 你好 नमस्ते`): the ranges are
/// byte ranges of `text`, in order, and cover all of it except characters no face has (those are
/// left out). Arguments as for [`face_for_descriptor`], which picks each stretch's face on its
/// own, so Latin stays in the face that stands in for the document's font, Arabic gets an Arabic
/// face, and so on. Neighbouring stretches that get the same face are joined (Han beside kana,
/// Latin beside Cyrillic), so a text in one script is one run, the single face
/// [`face_for_descriptor`] gives. A text of more than 4096 characters is not cut.
pub fn faces_for_runs(base_font: &str, weight: f64, italic_angle: f64, flags: u32, text: &str) -> Vec<FaceRun> {
    faces_for_runs_stroked(base_font, weight, italic_angle, flags, None, text)
}

/// [`faces_for_runs`] for a font whose stroke thickness is known ([`face_for_descriptor_stroked`]).
pub fn faces_for_runs_stroked(base_font: &str, weight: f64, italic_angle: f64, flags: u32, stroke: Option<f64>, text: &str) -> Vec<FaceRun> {
    if text.is_empty() {
        return Vec::new();
    }
    let pick = |t: &str| face_for_descriptor_stroked(base_font, weight, italic_angle, flags, stroke, t);
    if text.chars().count() > MAX_RUN_CHARS {
        return pick(text).map(|face| vec![(0..text.len(), face)]).unwrap_or_default();
    }
    let mut runs: Vec<FaceRun> = Vec::new();
    let mut push = |range: std::ops::Range<usize>, face: Face| match runs.last_mut() {
        Some((last, prev)) if last.end == range.start && prev.same_font(&face) => last.end = range.end,
        _ => runs.push((range, face)),
    };
    // The face each script got, to reuse for its later stretches without searching again.
    let mut chosen: Vec<(Option<Script>, Face)> = Vec::new();
    for (range, script) in script_stretches(text) {
        let Some(piece) = text.get(range.clone()) else { continue };
        let known = chosen.iter().find(|(s, f)| *s == script && f.covers(piece.chars())).map(|(_, f)| f.clone());
        if let Some(face) = known.or_else(|| pick(piece)) {
            if !chosen.iter().any(|(s, f)| *s == script && f.same_font(&face)) {
                chosen.push((script, face.clone()));
            }
            push(range, face);
            continue;
        }
        // No face shows the whole stretch: character by character, keeping what can be shown.
        let mut current: Option<Face> = None;
        for (at, c) in piece.char_indices() {
            let from = range.start + at;
            let to = from + c.len_utf8();
            if current.as_ref().is_none_or(|f| !f.covers([c])) {
                current = text.get(from..to).and_then(pick);
            }
            if let Some(face) = &current {
                push(from..to, face.clone());
            }
        }
    }
    runs
}

/// One face that shows all of `text`, even when it mixes scripts: [`face_for_descriptor`]'s, else
/// the face of the stretch that holds the text's first Latin letter or digit (else its first
/// stretch) with the other stretches' faces behind it ([`Face::with_fallbacks`]). `None` when some
/// character has no face at all, as for [`face_for_descriptor`].
pub fn face_for_runs(base_font: &str, weight: f64, italic_angle: f64, flags: u32, text: &str) -> Option<Face> {
    face_for_runs_stroked(base_font, weight, italic_angle, flags, None, text)
}

/// [`face_for_runs`] for a font whose stroke thickness is known ([`face_for_descriptor_stroked`]).
pub fn face_for_runs_stroked(base_font: &str, weight: f64, italic_angle: f64, flags: u32, stroke: Option<f64>, text: &str) -> Option<Face> {
    let runs = faces_for_runs_stroked(base_font, weight, italic_angle, flags, stroke, text);
    let [(first, _), ..] = runs.as_slice() else { return None };
    if runs.len() == 1 && first.len() == text.len() {
        return runs.into_iter().next().map(|(_, f)| f);
    }
    let main = runs.iter().position(|(r, _)| text.get(r.clone()).is_some_and(|t| t.chars().any(|c| c.is_ascii_alphanumeric()))).unwrap_or(0);
    let mut faces: Vec<Face> = runs.into_iter().map(|(_, f)| f).collect();
    if main >= faces.len() {
        return None;
    }
    // `main` is in range (checked above), so `remove` cannot panic.
    let primary = faces.remove(main);
    let face = primary.with_fallbacks(faces);
    face.covers(text.chars()).then_some(face)
}

/// Draws glyphs of a look-alike with the advances the original font gave its characters, so a line
/// keeps its length: a character the original defines a width for takes that width, the others the
/// look-alike's own advance times the typical ratio between the two fonts (the median over the
/// characters both have). A metric-compatible face is drawn as it is.
pub struct Fitter<'a> {
    face: &'a Face,
    widths: std::collections::HashMap<char, f64>,
    ratio: f64,
}

impl<'a> Fitter<'a> {
    /// `samples`: the characters of the original font with their advances in em
    /// ([`crate::pdf::Metrics::advance_samples`]).
    pub fn new(face: &'a Face, samples: &[(char, f64)]) -> Self {
        if face.exact {
            return Fitter { face, widths: std::collections::HashMap::new(), ratio: 1.0 };
        }
        let widths: std::collections::HashMap<char, f64> = samples.iter().copied().filter(|(_, w)| w.is_finite() && *w > 0.0).collect();
        let mut ratios: Vec<f64> =
            widths.iter().filter(|(c, _)| c.is_alphanumeric()).filter_map(|(c, w)| face.advance(*c).filter(|a| *a > 1e-6).map(|a| w / a)).collect();
        ratios.sort_by(f64::total_cmp);
        let ratio = if ratios.len() >= 6 { ratios.get(ratios.len() / 2).copied().unwrap_or(1.0) } else { 1.0 };
        Fitter { face, widths, ratio: if ratio.is_finite() { ratio.clamp(0.5, 2.0) } else { 1.0 } }
    }

    /// The advance `c` is drawn with, in em, or `None` if the face has no glyph for it.
    pub fn advance(&self, c: char) -> Option<f64> {
        let own = self.face.advance(c)?;
        // The ratio between the original and the primary face says nothing about another script's face.
        let ratio = if self.face.is_primary(c) { self.ratio } else { 1.0 };
        Some(if self.face.exact { own } else { self.widths.get(&c).copied().unwrap_or(own * ratio) })
    }

    /// The outline of `c` fitted to [`Fitter::advance`].
    pub fn glyph(&self, c: char) -> Option<GlyphPath> {
        if self.face.exact {
            return self.face.glyph(c);
        }
        self.face.glyph_fitted(c, self.advance(c)?)
    }

    /// How [`Fitter::glyph`] draws `c`.
    pub fn plan(&self, c: char) -> Option<GlyphPlan<'a>> {
        if self.face.exact {
            return self.face.plan(c);
        }
        self.face.plan_fitted(c, self.advance(c)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_font_names_fold_to_their_family() {
        assert_eq!(untagged("ABCDEF+Calibri-Bold"), "Calibri-Bold");
        assert_eq!(untagged("Calibri"), "Calibri");
        assert_eq!(untagged("abcdef+X"), "abcdef+X");
        assert_eq!(base_family("ABCDEF+TimesNewRomanPS-BoldMT"), "timesnewroman");
        assert_eq!(base_family("ArialMT"), "arial");
        assert_eq!(base_family("Calibri,Bold"), "calibri");
        assert_eq!(base_family("CourierNewPSMT"), "couriernew");
        assert_eq!(fold("Times New Roman"), "timesnewroman");
    }

    #[test]
    fn base_font_names_read_as_family_names() {
        // Without the installed index (another machine's fonts must not matter here).
        let split = |b: &str| {
            let name = untagged(b);
            let stem = name.split(['-', ',']).next().unwrap_or(name);
            let stem = ["PSMT", "MT", "PS"].iter().find_map(|s| stem.strip_suffix(s).filter(|r| r.len() > 2)).unwrap_or(stem);
            stem.to_string()
        };
        assert_eq!(split("ABCDEF+TimesNewRomanPS-BoldMT"), "TimesNewRoman");
        assert_eq!(split("ArialMT"), "Arial");
        if std::env::var_os("PDFCRAFT_SYSTEM_FONTS").is_some_and(|v| v == "0") {
            assert_eq!(family_name("ABCDEF+TimesNewRomanPS-BoldMT"), "Times New Roman");
            assert_eq!(family_name("PTSans-Regular"), "PT Sans");
            assert_eq!(family_name("Calibri,Bold"), "Calibri");
        }
    }

    #[test]
    fn name_records_read_windows_and_mac_names() {
        // Two records: Windows family "Ab" (UTF-16), Mac PostScript "Ab-Bold".
        let mut t = vec![0, 0, 0, 2, 0, 30];
        let win = [0u8, b'A', 0, b'b'];
        let mac = b"Ab-Bold";
        t.extend_from_slice(&[0, 3, 0, 1, 0x04, 0x09, 0, 1, 0, 4, 0, 0]);
        t.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 6, 0, 7, 0, 4]);
        t.extend_from_slice(&win);
        t.extend_from_slice(mac);
        assert_eq!(name_records(&t), [(1, "Ab".to_string()), (6, "Ab-Bold".to_string())]);
        // Truncated tables give what they can, without panicking.
        assert!(name_records(&t[..10]).is_empty());
        assert!(name_records(&[]).is_empty());
    }

    /// The bundled Inter face, as if installed: found by PostScript and family name, and drawn.
    #[test]
    fn an_installed_face_is_found_by_name_and_draws_curved_outlines() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        let entries: Vec<Entry> = font_files(std::slice::from_ref(&dir)).iter().flat_map(|p| index_file(p)).collect();
        let inter = entries.iter().find(|e| e.family == "inter").expect("Inter is indexed");
        assert!(!inter.postscript.is_empty());
        let bytes = load(&inter.path).unwrap();
        let face = Face {
            bytes,
            index: inter.index,
            axes: Vec::new(),
            skew: 0.0,
            exact: true,
            family: inter.family_name.clone(),
            source: Source::Installed,
            fallbacks: Vec::new(),
        };
        assert!(face.covers("Hello, ŁÓDŹ".chars()));
        assert!(!face.covers("\u{4e2d}".chars()));
        let o = face.glyph('o').unwrap();
        let ops = String::from_utf8(o.ops.clone()).unwrap();
        assert!(ops.contains(" m\n") && ops.contains(" c\n") && ops.trim_end().ends_with('h'), "{ops}");
        assert!(o.advance > 0.3 && o.advance < 1.0 && o.bbox[2] > o.bbox[0] && o.bbox[3] > 400.0, "{o:?}");
        // A space has an advance and no outline.
        let space = face.glyph(' ').unwrap();
        assert!(space.ops.is_empty() && space.advance > 0.1);
        assert!(face.glyph('\u{4e2d}').is_none());
    }

    #[test]
    fn unreadable_and_truncated_files_are_skipped() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-faces-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("empty.ttf"), b"").unwrap();
        std::fs::write(dir.join("short.ttf"), b"\0\x01\0\0\0\x10").unwrap();
        std::fs::write(dir.join("bad.ttc"), b"ttcf\0\x01\0\0\xff\xff\xff\xff").unwrap();
        let files = font_files(std::slice::from_ref(&dir));
        assert_eq!(files.len(), 3);
        assert!(files.iter().all(|p| index_file(p).is_empty()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- look-alike selection (no fonts are read: these hold on every machine) ----

    #[test]
    fn base_fonts_map_to_the_closest_look_alike() {
        let family = |b: &str| look_alike_family(b);
        for (base, want) in [
            ("ABCDEF+Calibri-Bold", "Carlito"),
            ("Cambria", "Caladea"),
            ("ArialMT", "Arimo"),
            ("Arial-BoldMT", "Arimo"),
            ("Helvetica-Oblique", "Arimo"),
            ("TimesNewRomanPS-BoldItalicMT", "Tinos"),
            ("Times-Roman", "Tinos"),
            ("CourierNewPSMT", "Cousine"),
            ("Verdana", "DejaVu Sans"),
            ("Verdana-Bold", "DejaVu Sans"),
            ("Tahoma", "DejaVu Sans"),
            ("Tahoma-Bold", "DejaVu Sans"),
            ("SegoeUI", "Selawik"),
            ("SegoeUI-Semibold", "Selawik"),
            ("ABCDEF+SegoeUI-Light", "Selawik"),
            ("SegoeUISemibold", "Selawik"),
            ("SegoeUISymbol", "Noto Sans"),
            ("SegoeScript-Bold", "Noto Sans"),
            ("TrebuchetMS", "Fira Sans"),
            ("CenturyGothic", "Jost"),
            ("Futura-Medium", "Jost"),
            ("PalatinoLinotype-Roman", "Libre Baskerville"),
            ("BookAntiqua", "Libre Baskerville"),
            ("Bookman-Demi", "Libre Baskerville"),
            ("CenturySchoolbook", "Noto Serif"),
            ("FranklinGothic-Medium", "Libre Franklin"),
            ("GillSans-Light", "Cabin"),
            ("Optima-Regular", "Open Sans"),
            ("LucidaSans", "Noto Sans"),
            ("LucidaConsole", "Cousine"),
            ("Consolas", "Inconsolata"),
            ("Menlo-Regular", "Cousine"),
            ("Monaco", "Cousine"),
            ("Georgia-Italic", "Gelasio"),
            ("Garamond", "EB Garamond"),
            ("MinionPro-Regular", "EB Garamond"),
            ("Baskerville-Bold", "Libre Baskerville"),
            ("AdobeCaslonPro", "Libre Caslon Text"),
            ("MyriadPro-Regular", "Open Sans"),
            ("SourceSansPro-Regular", "Open Sans"),
            ("Roboto-Medium", "Roboto"),
            ("OpenSans-Bold", "Open Sans"),
            ("Lato-Regular", "Lato"),
            ("NotoSans-Regular", "Noto Sans"),
            ("NotoSerif", "Noto Serif"),
            ("DejaVuSans", "DejaVu Sans"),
            ("DejaVuSans-BoldOblique", "DejaVu Sans"),
            ("DejaVuSansCondensed-Bold", "DejaVu Sans"),
            ("DejaVuSansMono", "DejaVu Sans Mono"),
            ("DejaVuSansMono-Bold", "DejaVu Sans Mono"),
            ("DejaVuSerif-Italic", "DejaVu Serif"),
            ("DejaVuSerifCondensed", "DejaVu Serif"),
            ("BitstreamVeraSans-Roman", "DejaVu Sans"),
            ("BitstreamVeraSansMono-Bold", "DejaVu Sans Mono"),
            ("BitstreamVeraSerif-Roman", "DejaVu Serif"),
            ("LiberationSerif", "Tinos"),
            ("NimbusSanL-Regu", "Arimo"),
            ("ComicSansMS", "Comic Neue"),
        ] {
            assert_eq!(family(base), Some(want), "{base}");
        }
        assert_eq!(family("TotallyUnknownFont"), None);
        assert_eq!(family(""), None);
    }

    #[test]
    fn only_a_font_with_the_originals_metrics_is_taken_as_exact() {
        let exact = |b: &str| alike_for_name(b).map(|(_, e)| e);
        for b in ["Calibri", "Cambria", "Arial-BoldMT", "TimesNewRomanPSMT", "CourierNewPSMT", "Georgia", "LiberationSans"] {
            assert_eq!(exact(b), Some(true), "{b}");
        }
        for b in ["Verdana", "Tahoma", "Garamond", "ArialNarrow", "Consolas"] {
            assert_eq!(exact(b), Some(false), "{b}");
        }
        // Selawik has Segoe UI's advances; DejaVu is Bitstream Vera plus glyphs, with Vera's advances.
        for b in
            ["SegoeUI", "SegoeUI-Bold", "DejaVuSans-Bold", "DejaVuSansMono", "DejaVuSerif", "BitstreamVeraSans-Roman", "BitstreamVeraSansMono-Roman"]
        {
            assert_eq!(exact(b), Some(true), "{b}");
        }
        for b in ["SegoeUISymbol", "SegoeScript", "DejaVuSansCondensed", "DejaVuSerifCondensed-Bold", "DejaVuSansExtraLight"] {
            assert_eq!(exact(b), Some(false), "{b}");
        }
    }

    #[test]
    fn weight_and_slant_come_from_the_name_or_the_descriptor() {
        let w = |b: &str, weight: f64, angle: f64, flags: u32| want_from_descriptor(b, weight, angle, flags);
        let regular = Want { bold: false, italic: false, weight: 400.0 };
        assert_eq!(w("Verdana", 0.0, 0.0, 32), regular);
        assert_eq!(w("Verdana", 400.0, 0.0, 32), regular);
        // The name says bold or italic.
        assert_eq!(w("Verdana-BoldItalic", 0.0, 0.0, 0), Want { bold: true, italic: true, weight: 700.0 });
        // The descriptor does when the name does not.
        assert_eq!(w("ABCDEF+Mystery", 700.0, 0.0, 32), Want { bold: true, italic: false, weight: 700.0 });
        assert_eq!(w("ABCDEF+Mystery", 900.0, 0.0, 32), Want { bold: true, italic: false, weight: 900.0 });
        assert_eq!(w("ABCDEF+Mystery", 0.0, 0.0, 32 | 262_144), Want { bold: true, italic: false, weight: 700.0 });
        assert_eq!(w("ABCDEF+Mystery", 400.0, -11.5, 32), Want { bold: false, italic: true, weight: 400.0 });
        assert_eq!(w("ABCDEF+Mystery", 400.0, 0.0, 32 | 64), Want { bold: false, italic: true, weight: 400.0 });
        // A light weight is kept for variable faces, but is not bold; hostile numbers are not trusted.
        assert_eq!(w("Mystery", 300.0, 0.0, 0), Want { bold: false, italic: false, weight: 300.0 });
        assert_eq!(w("Mystery", f64::NAN, f64::INFINITY, 0), regular);
        assert_eq!(w("Mystery", 1e9, 0.0, 0).weight, 900.0);
    }

    #[test]
    fn unknown_fonts_fall_back_by_descriptor_flags_then_name_hints() {
        assert_eq!(generic_kind("ABCDEF+Mystery", 32), Generic::Sans);
        assert_eq!(generic_kind("ABCDEF+Mystery", 32 | 2), Generic::Serif);
        assert_eq!(generic_kind("ABCDEF+Mystery", 32 | 1), Generic::Mono);
        assert_eq!(generic_kind("Mystery", 0), Generic::Sans);
        // Fixed pitch wins over serif (Courier-like faces set both).
        assert_eq!(generic_kind("Mystery", 1 | 2), Generic::Mono);
        // Without flags the name hints.
        assert_eq!(generic_kind("AcmeTypewriter", 0), Generic::Mono);
        assert_eq!(generic_kind("AcmeSerif-Bold", 0), Generic::Serif);
        assert_eq!(generic_kind("AcmeSansSerif", 0), Generic::Sans);
        assert_eq!(generic_kind("AcmeRoman", 0), Generic::Serif);
        let order = |base: &str, flags: u32, text: &str| plan(base, flags, text).iter().map(|(a, _)| a.family).collect::<Vec<_>>();
        assert_eq!(order("Mystery", 32 | 2, "abc"), ["Noto Serif", "Noto Sans"]);
        assert_eq!(order("Mystery", 32, "abc"), ["Noto Sans", "Noto Serif"]);
        assert_eq!(order("Mystery", 32 | 1, "abc"), ["Cousine", "Noto Sans", "Noto Serif"]);
        assert_eq!(order("Verdana", 32, "abc"), ["DejaVu Sans", "Noto Sans", "Noto Serif"]);
        assert_eq!(order("Garamond", 34, "abc"), ["EB Garamond", "Noto Serif", "Noto Sans"]);
        // Never a repeat, and the exact flag follows the name table only.
        let calibri = plan("Calibri", 32, "x");
        assert_eq!(calibri.iter().map(|(a, e)| (a.family, *e)).collect::<Vec<_>>(), [("Carlito", true), ("Noto Sans", false), ("Noto Serif", false)]);
    }

    #[test]
    fn the_text_script_chooses_a_script_face_before_the_generic_one() {
        let order = |base: &str, flags: u32, text: &str| plan(base, flags, text).iter().map(|(a, _)| a.family).collect::<Vec<_>>();
        assert_eq!(order("Arial", 32, "مرحبا")[..2], ["Arimo", "Noto Naskh Arabic"]);
        assert_eq!(order("Mystery", 32, "שלום")[0], "Noto Sans Hebrew");
        assert_eq!(order("Mystery", 32, "नमस्ते")[0], "Noto Sans Devanagari");
        assert_eq!(order("Mystery", 32, "வணக்கம்")[0], "Noto Sans Tamil");
        assert_eq!(order("Mystery", 32, "สวัสดี")[0], "Noto Sans Thai");
        assert_eq!(order("Mystery", 32, "Բարեւ")[0], "Noto Sans Armenian");
        assert_eq!(order("Mystery", 32, "გამარჯობა")[0], "Noto Sans Georgian");
        assert_eq!(order("Mystery", 32, "안녕")[0], "Nanum Gothic");
        assert_eq!(order("Mystery", 32, "こんにちは")[0], "BIZ UDPGothic");
        assert_eq!(order("Mystery", 32, "你好")[..3], ["BIZ UDPGothic", "LXGW WenKai", "LXGW WenKai TC"]);
        // Characters only Simplified Chinese uses, or only Traditional uses, put their face first.
        assert_eq!(order("Mystery", 32, "这是简体")[..2], ["LXGW WenKai", "BIZ UDPGothic"]);
        assert_eq!(order("Mystery", 32, "們說")[..2], ["LXGW WenKai TC", "BIZ UDPGothic"]);
        // Kana make the kanji Japanese, whatever else is in the text.
        assert_eq!(order("Mystery", 32, "这はひらがな")[..2], ["BIZ UDPGothic", "LXGW WenKai TC"]);
        for (text, family) in [
            ("বাংলা", "Noto Sans Bengali"),
            ("ગુજરાતી", "Noto Sans Gujarati"),
            ("ਪੰਜਾਬੀ", "Noto Sans Gurmukhi"),
            ("తెలుగు", "Noto Sans Telugu"),
            ("ಕನ್ನಡ", "Noto Sans Kannada"),
            ("മലയാളം", "Noto Sans Malayalam"),
            ("සිංහල", "Noto Sans Sinhala"),
            ("ខ្មែរ", "Noto Sans Khmer"),
            ("ລາວ", "Noto Sans Lao"),
            ("မြန်မာ", "Noto Sans Myanmar"),
            ("አማርኛ", "Noto Sans Ethiopic"),
        ] {
            assert_eq!(order("Mystery", 32, text)[0], family, "{text}");
        }
        // Mixed text tries each script's face in order of appearance.
        assert_eq!(order("Mystery", 32, "abc שלום مرحبا")[..2], ["Noto Sans Hebrew", "Noto Naskh Arabic"]);
        assert_eq!(scripts_of("Hello, Привет, Ωmega"), []);
        assert_eq!(scripts_of("a日本語かな한"), [Script::Han, Script::Kana, Script::Hangul]);
    }

    #[test]
    fn the_override_answers_for_the_descriptor_api_too() {
        let inter = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts/Inter-Regular.ttf");
        let face = Face::from_file(&inter, "Inter", Source::Installed).unwrap();
        override_on_this_thread(Some(face));
        assert_eq!(face_for_descriptor("Mystery", 700.0, -12.0, 2, "Hello").map(|f| f.family), Some("Inter".to_string()));
        // The overriding face must still have the glyphs.
        assert!(face_for_descriptor("Mystery", 0.0, 0.0, 0, "\u{4e2d}").is_none());
        override_on_this_thread(None);
        assert!(face_for_descriptor("Mystery", 0.0, 0.0, 0, "Hello").is_none());
    }

    // ---- glyph fitting ----

    /// Inter taken for a look-alike that does not have the original's metrics.
    fn inter_look_alike() -> Face {
        let inter = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts/Inter-Regular.ttf");
        Face::from_file(&inter, "Inter", Source::Installed).unwrap().as_look_alike()
    }

    fn ink_width(g: &GlyphPath) -> f64 {
        g.bbox[2] - g.bbox[0]
    }

    #[test]
    fn a_fitted_glyph_has_the_target_advance_and_a_stretched_outline() {
        let face = inter_look_alike();
        let plain = face.glyph('n').unwrap();
        // 10% wider: the advance is the target and the ink grows by the same ratio.
        let wider = face.glyph_fitted('n', plain.advance * 1.1).unwrap();
        assert!((wider.advance - plain.advance * 1.1).abs() < 1e-9);
        assert!((ink_width(&wider) / ink_width(&plain) - 1.1).abs() < 0.01, "{wider:?} {plain:?}");
        assert!((wider.bbox[0] / plain.bbox[0] - 1.1).abs() < 0.02, "side bearing scales too");
        // Heights are untouched.
        assert!((wider.bbox[3] - plain.bbox[3]).abs() < 0.5 && (wider.bbox[1] - plain.bbox[1]).abs() < 0.5);
        let narrower = face.glyph_fitted('n', plain.advance * 0.9).unwrap();
        assert!((narrower.advance - plain.advance * 0.9).abs() < 1e-9);
        assert!((ink_width(&narrower) / ink_width(&plain) - 0.9).abs() < 0.01);
    }

    #[test]
    fn extreme_targets_squeeze_at_most_a_quarter_and_stay_centred() {
        let face = inter_look_alike();
        let plain = face.glyph('n').unwrap();
        let huge = face.glyph_fitted('n', plain.advance * 3.0).unwrap();
        assert!((huge.advance - plain.advance * 3.0).abs() < 1e-9);
        assert!((ink_width(&huge) / ink_width(&plain) - 1.25).abs() < 0.01, "the letter is not stretched past 1.25");
        // Centred: the left bearing equals the right one.
        let (left, right) = (huge.bbox[0], huge.advance * 1000.0 - huge.bbox[2]);
        let (l, r) = (plain.bbox[0], plain.advance * 1000.0 - plain.bbox[2]);
        // The leftover room is split evenly; the letter's own bearings (scaled) differ as they did.
        assert!((left - right - 1.25 * (l - r)).abs() < 1.5, "{left} vs {right}");
        let tiny = face.glyph_fitted('n', plain.advance * 0.3).unwrap();
        assert!((ink_width(&tiny) / ink_width(&plain) - 0.8).abs() < 0.01);
        assert!((tiny.advance - plain.advance * 0.3).abs() < 1e-9);
    }

    #[test]
    fn fitting_leaves_exact_faces_and_bad_targets_alone() {
        let exact =
            Face::from_file(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts/Inter-Regular.ttf"), "Inter", Source::Installed).unwrap();
        assert!(exact.is_metric_compatible());
        let plain = exact.glyph('n').unwrap();
        assert_eq!(exact.glyph_fitted('n', plain.advance * 1.2), Some(plain.clone()));
        let face = inter_look_alike();
        assert!(!face.is_metric_compatible());
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e9] {
            assert_eq!(face.glyph_fitted('n', bad), Some(plain.clone()), "{bad}");
        }
        // No glyph, no fitted glyph. A space has an advance and no outline, and is fitted too.
        assert!(face.glyph_fitted('\u{4e2d}', 1.0).is_none());
        let space = face.glyph_fitted(' ', 0.4).unwrap();
        assert!(space.ops.is_empty() && (space.advance - 0.4).abs() < 1e-9);
    }

    #[test]
    fn the_fitter_uses_the_originals_widths_and_their_typical_ratio() {
        let face = inter_look_alike();
        let own = |c: char| face.advance(c).unwrap();
        // The original is 12% wider than the look-alike in every letter it defines.
        let samples: Vec<(char, f64)> = "abcdefghi ".chars().map(|c| (c, own(c) * 1.12)).collect();
        let fitter = Fitter::new(&face, &samples);
        assert!((fitter.advance('c').unwrap() - own('c') * 1.12).abs() < 1e-9);
        assert!((fitter.advance(' ').unwrap() - own(' ') * 1.12).abs() < 1e-9);
        // A character the original does not define takes the typical ratio.
        assert!((fitter.advance('z').unwrap() - own('z') * 1.12).abs() < 1e-3);
        let g = fitter.glyph('z').unwrap();
        assert!((g.advance - own('z') * 1.12).abs() < 1e-3);
        assert!(fitter.glyph('\u{4e2d}').is_none());
        // Too few samples: no ratio is guessed. A metric-compatible face is never fitted.
        let few = Fitter::new(&face, &[('a', own('a') * 2.0)]);
        assert!((few.advance('z').unwrap() - own('z')).abs() < 1e-9);
        assert!((few.advance('a').unwrap() - own('a') * 2.0).abs() < 1e-9);
        let exact =
            Face::from_file(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts/Inter-Regular.ttf"), "Inter", Source::Installed).unwrap();
        assert!((Fitter::new(&exact, &samples).advance('c').unwrap() - own('c')).abs() < 1e-9);
        // Hostile widths are ignored.
        let bad = Fitter::new(&face, &[('a', f64::NAN), ('b', -3.0), ('c', 0.0), ('d', f64::INFINITY)]);
        assert!((bad.advance('a').unwrap() - own('a')).abs() < 1e-9);
    }

    #[test]
    fn a_sheared_face_slants_its_outlines_to_the_right() {
        let mut face = inter_look_alike();
        let plain = face.glyph('l').unwrap();
        face.skew = SLANT;
        let slanted = face.glyph('l').unwrap();
        assert!(slanted.bbox[2] > plain.bbox[2] + 100.0, "the top leans right: {slanted:?} vs {plain:?}");
        assert!((slanted.advance - plain.advance).abs() < 1e-9);
    }

    // ---- weights and styles named in the font's name ----

    #[test]
    fn a_weight_word_in_the_name_sets_the_weight_when_the_descriptor_does_not() {
        for (name, want) in [
            ("Roboto-Light", Some(300.0)),
            ("ABCDEF+SegoeUI-Light", Some(300.0)),
            ("SegoeUILight", Some(300.0)),
            ("SegoeUI-Semilight", Some(350.0)),
            ("SegoeUI-Semibold", Some(600.0)),
            ("SegoeUISemibold", Some(600.0)),
            ("Futura-Medium", Some(500.0)),
            ("DejaVuSans-ExtraLight", Some(200.0)),
            ("Foo-Thin", Some(100.0)),
            ("Foo-DemiBold", Some(600.0)),
            // A family name that happens to contain a weight word is not a weight.
            ("Lightning", None),
            ("Thinking-Regular", Some(400.0)),
            ("Mediumish", None),
            ("Arial-BoldMT", Some(700.0)),
            ("Calibri", None),
        ] {
            assert_eq!(weight_from_name(name), want, "{name}");
        }
        let w = |b: &str, weight: f64| want_from_descriptor(b, weight, 0.0, 32);
        assert_eq!(w("SegoeUI-Light", 0.0), Want { bold: false, italic: false, weight: 300.0 });
        assert_eq!(w("SegoeUI-Light", 400.0), Want { bold: false, italic: false, weight: 300.0 });
        // Semibold is bold for the families that have only regular and bold, but keeps its weight.
        assert_eq!(w("SegoeUI-Semibold", 0.0), Want { bold: true, italic: false, weight: 600.0 });
        // The name wins over a descriptor that says otherwise (issue7101: `/FontWeight 400` for a
        // medium face).
        assert_eq!(w("SegoeUI-Light", 700.0), Want { bold: false, italic: false, weight: 300.0 });
        assert_eq!(w("NVSQNN+HelveticaNeue-Medium", 400.0), Want { bold: false, italic: false, weight: 500.0 });
        assert_eq!(w("HelveticaNeueLTStd-BdIt", 400.0), Want { bold: true, italic: true, weight: 700.0 });
        assert_eq!(w("Foo-Bold", 0.0).weight, 700.0);
    }

    #[test]
    fn the_nearest_installed_weight_and_slant_is_taken() {
        let e = |weight: u16, italic: bool| Entry {
            path: PathBuf::new(),
            index: 0,
            postscript: String::new(),
            family: "acme".into(),
            bold: weight >= 600,
            italic,
            weight,
            family_name: "Acme".into(),
        };
        let family = [e(300, false), e(400, false), e(500, false), e(700, false), e(900, false), e(400, true), e(700, true)];
        let pick =
            |weight: f32, italic: bool| nearest_entry(family.iter(), Want { bold: weight >= 550.0, italic, weight }).map(|e| (e.weight, e.italic));
        assert_eq!(pick(500.0, false), Some((500, false)));
        // Semibold between medium and bold: the heavier; book between light and regular: the lighter.
        assert_eq!(pick(600.0, false), Some((700, false)));
        assert_eq!(pick(350.0, false), Some((300, false)));
        assert_eq!(pick(800.0, false), Some((900, false)));
        assert_eq!(pick(700.0, true), Some((700, true)));
        assert_eq!(pick(300.0, true), Some((400, true)));
        assert_eq!(pick(900.0, true), Some((700, true)));
        assert_eq!(nearest_entry(std::iter::empty(), Want { bold: false, italic: false, weight: 400.0 }), None);
    }

    #[test]
    fn a_look_alike_is_opened_at_the_nearest_weight_instance() {
        use skrifa::raw::TableProvider as _;
        if fetched_dir().is_none() {
            return;
        }
        let arimo = alike_by_stem("lookalike-arimo").unwrap();
        // Variable families get the weight on their `wght` axis (issue7101: HelveticaNeue-Medium).
        let want = want_from_descriptor("NVSQNN+HelveticaNeue-Medium", 400.0, 0.0, 32);
        let face = open_alike(arimo, want, false).unwrap();
        assert_eq!(face.axes, vec![("wght", 500.0)]);
        // Static families take the nearer of their regular and bold files.
        let tinos = alike_by_stem("lookalike-tinos").unwrap();
        for (name, file_is_bold) in [("Times-Medium", false), ("Times-Semibold", true), ("Times-Black", true), ("Times-Light", false)] {
            let want = want_from_descriptor(name, 0.0, 0.0, 34);
            let face = open_alike(tinos, want, true).unwrap();
            let font = face.font().unwrap();
            let bold = font.os2().map(|t| t.us_weight_class() >= 600).unwrap_or(false);
            assert_eq!(bold, file_is_bold, "{name}");
        }
        // Families with one file per weight take the nearest file.
        let selawik = alike_by_stem("lookalike-selawik").unwrap();
        for (name, class) in [("SegoeUI-Light", 300), ("SegoeUI", 400), ("SegoeUI-Semibold", 600), ("SegoeUI-Bold", 700), ("SegoeUI-Black", 700)] {
            let face = open_alike(selawik, want_from_descriptor(name, 0.0, 0.0, 32), true).unwrap();
            let got = face.font().unwrap().os2().map(|t| t.us_weight_class()).unwrap_or(0);
            assert!((i32::from(got) - class).abs() <= 50, "{name}: {got}");
        }
    }

    #[test]
    fn a_look_alike_takes_the_weight_whose_strokes_are_as_thick_as_the_fonts() {
        if fetched_dir().is_none() {
            return;
        }
        let arimo = alike_by_stem("lookalike-arimo").unwrap();
        let regular = Want { bold: false, italic: false, weight: 400.0 };
        let at = |w: f32| open_alike(arimo, Want { bold: w >= 550.0, italic: false, weight: w }, false).unwrap().stroke(STROKE_REFERENCE).unwrap();
        // Strokes as thick as Arimo's at 600: 600, whatever the descriptor said (pdf.js issue20513:
        // a heavy headline face whose program calls itself "Book").
        let w = stroke_weight(arimo, regular, at(600.0), None).weight;
        assert!((w - 600.0).abs() <= 25.0, "{w}");
        assert!(at(700.0) > at(400.0) * 1.3, "bold strokes are thicker");
        // A weight the name gives holds within 150.
        assert_eq!(stroke_weight(arimo, regular, at(700.0), Some(400.0)).weight, 550.0);
        // Thinner or thicker than the family goes: its lightest or heaviest instance.
        assert_eq!(stroke_weight(arimo, regular, 0.001, None).weight, 400.0);
        assert_eq!(stroke_weight(arimo, regular, 0.5, None).weight, 700.0);
        // Static families: the nearer file.
        let tinos = alike_by_stem("lookalike-tinos").unwrap();
        let bold_stroke = open_alike(tinos, Want { bold: true, italic: false, weight: 700.0 }, false).unwrap().stroke(STROKE_REFERENCE).unwrap();
        assert!(stroke_weight(tinos, regular, bold_stroke, None).bold);
    }

    // ---- script runs (no font files needed) ----

    #[test]
    fn a_text_is_cut_into_stretches_of_one_script() {
        let text = "Hello مرحبا 你好 नमस्ते";
        let cut: Vec<(&str, Option<Script>)> = script_stretches(text).into_iter().map(|(r, s)| (&text[r], s)).collect();
        assert_eq!(cut, [("Hello ", None), ("مرحبا ", Some(Script::Arabic)), ("你好 ", Some(Script::Han)), ("नमस्ते", Some(Script::Devanagari))]);
        // Digits, punctuation and marks stay with the stretch they follow; Latin after another script starts its own.
        let text = "abc, 123 مرحبا 45. xyz";
        let cut: Vec<&str> = script_stretches(text).into_iter().map(|(r, _)| &text[r]).collect();
        assert_eq!(cut, ["abc, 123 ", "مرحبا 45. ", "xyz"]);
        // Greek and Cyrillic are Latin-like: no face of their own.
        assert_eq!(script_stretches("Привет Ωmega").len(), 1);
        assert_eq!(script_stretches("  12").len(), 1);
        assert!(script_stretches("").is_empty());
        // Ranges tile the text and fall on character boundaries, whatever it holds.
        let text = "a\u{0301}😀日本\u{200f}ひ한\u{10ffff}";
        let cut = script_stretches(text);
        assert_eq!(cut.first().map(|(r, _)| r.start), Some(0));
        assert_eq!(cut.last().map(|(r, _)| r.end), Some(text.len()));
        assert!(cut.windows(2).all(|w| w[0].0.end == w[1].0.start));
        assert!(cut.iter().all(|(r, _)| text.get(r.clone()).is_some()));
    }

    #[test]
    fn han_characters_follow_the_language_they_look_like() {
        assert_eq!(han_variant("这是简体字"), HanVariant::Simplified);
        assert_eq!(han_variant("們說繁體"), HanVariant::Traditional);
        assert_eq!(han_variant("这是ひらがな"), HanVariant::Japanese);
        assert_eq!(han_variant("한국어 这"), HanVariant::Japanese);
        assert_eq!(han_variant("你好"), HanVariant::Unknown);
        assert_eq!(han_variant("这們"), HanVariant::Unknown, "both at once tells nothing");
        assert_eq!(han_variant("Hello"), HanVariant::Unknown);
        // The two lists share no character and every character in them is Han.
        assert!(SIMPLIFIED_ONLY.chars().all(|c| Script::of(c) == Some(Script::Han) && !TRADITIONAL_ONLY.contains(c)));
        assert!(TRADITIONAL_ONLY.chars().all(|c| Script::of(c) == Some(Script::Han)));
    }

    #[test]
    fn the_new_scripts_are_told_apart() {
        for (c, s) in [
            ('ব', Script::Bengali),
            ('ਪ', Script::Gurmukhi),
            ('ગ', Script::Gujarati),
            ('త', Script::Telugu),
            ('ಕ', Script::Kannada),
            ('മ', Script::Malayalam),
            ('ස', Script::Sinhala),
            ('ខ', Script::Khmer),
            ('ລ', Script::Lao),
            ('မ', Script::Myanmar),
            ('አ', Script::Ethiopic),
            ('த', Script::Tamil),
            ('ก', Script::Thai),
            ('ह', Script::Devanagari),
        ] {
            assert_eq!(Script::of(c), Some(s), "{c}");
        }
        // Neighbouring blocks stay apart: Myanmar ends where Georgian begins.
        assert_eq!(Script::of('\u{109F}'), Some(Script::Myanmar));
        assert_eq!(Script::of('\u{10A0}'), Some(Script::Georgian));
        assert_eq!(Script::of('a'), None);
    }

    #[test]
    fn runs_of_a_text_one_face_shows_are_that_one_run() {
        // The override face covers it all: one run for the whole text.
        let inter = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts/Inter-Regular.ttf");
        override_on_this_thread(Some(Face::from_file(&inter, "Inter", Source::Installed).unwrap()));
        let runs = faces_for_runs("Mystery", 400.0, 0.0, 32, "Héllo, wörld");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].0, 0.."Héllo, wörld".len());
        assert!(faces_for_runs("Mystery", 400.0, 0.0, 32, "").is_empty());
        // What the face lacks is left out of the runs: the Han stretch gets none, and the text has no single face.
        let text = "Hello 你好 world";
        let runs = faces_for_runs("Mystery", 400.0, 0.0, 32, text);
        assert_eq!(runs.iter().map(|(r, _)| &text[r.clone()]).collect::<Vec<_>>(), ["Hello ", " world"]);
        assert!(face_for_runs("Mystery", 400.0, 0.0, 32, text).is_none());
        // Nothing at all: no runs.
        override_on_this_thread(None);
        assert!(faces_for_runs("Mystery", 400.0, 0.0, 32, text).is_empty());
        assert!(face_for_runs("Mystery", 400.0, 0.0, 32, text).is_none());
    }

    #[test]
    fn a_face_with_fallbacks_draws_each_character_with_the_face_that_has_it() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        let inter = Face::from_file(&dir.join("Inter-Regular.ttf"), "Inter", Source::Installed).unwrap().as_look_alike();
        let Some(mono) = Face::from_file(&dir.join("JetBrainsMono-Regular.ttf"), "JetBrains Mono", Source::LookAlike) else {
            eprintln!("skipped: the bundled JetBrains Mono is missing");
            return;
        };
        // Two faces that overlap on Latin and differ elsewhere: the box-drawing block is only in the mono one.
        let boxed = '\u{2500}';
        assert!(!inter.covers([boxed]) && mono.covers([boxed]));
        let both = inter.clone().with_fallbacks([mono.clone(), mono.clone(), inter.clone()]);
        assert_eq!(both.family, "Inter, JetBrains Mono", "a repeated face is added once");
        assert!(both.covers("Hello \u{2500}".chars()) && !both.covers("日".chars()));
        // 'H' comes from the primary face, the box from the fallback; advances follow the owner.
        assert_eq!(both.glyph('H'), inter.glyph('H'));
        assert_eq!(both.glyph(boxed), mono.glyph(boxed));
        assert_eq!(both.advance(boxed), mono.advance(boxed));
        assert!(both.is_primary('H') && !both.is_primary(boxed));
        assert!(both.glyph('日').is_none());
        // Fitting: a character of the primary face follows the original's widths, the fallback's keeps its own.
        let own = |c: char| both.advance(c).unwrap();
        let samples: Vec<(char, f64)> = "abcdefghi ".chars().map(|c| (c, own(c) * 1.12)).collect();
        let fitter = Fitter::new(&both, &samples);
        assert!((fitter.advance('z').unwrap() - own('z') * 1.12).abs() < 1e-3);
        assert!((fitter.advance(boxed).unwrap() - own(boxed)).abs() < 1e-9);
        assert!((fitter.glyph(boxed).unwrap().advance - own(boxed)).abs() < 1e-9);
        assert!(!both.is_metric_compatible(), "that stays the primary face's");
        // The cap on fallbacks holds (faces that differ only by their shear count as different).
        let many = inter.clone().with_fallbacks((0..20).map(|i| {
            let mut f = mono.clone();
            f.skew = f64::from(i) * 0.01;
            f
        }));
        assert_eq!(many.fallbacks.len(), MAX_FALLBACKS);
    }

    // ---- script runs with the fetched fonts ----

    /// The models folder, if the look-alike fonts are fetched into it.
    fn fetched_dir() -> Option<PathBuf> {
        let dir = look_alike_dirs().into_iter().find(|d| d.join("lookalike-notosans.ttf").is_file() && d.join("lookalike-naskharabic.ttf").is_file());
        if dir.is_none() {
            eprintln!("skipped: the look-alike fonts are not fetched (cargo xtask models, or set PDFCRAFT_MODELS)");
        }
        dir
    }

    #[test]
    fn mixed_script_text_gets_a_face_for_each_script() {
        if fetched_dir().is_none() {
            return;
        }
        let text = "Hello مرحبا 你好 नमस्ते";
        let runs = faces_for_runs("ABCDEF+Mystery", 400.0, 0.0, 32, text);
        let families: Vec<&str> = runs.iter().map(|(_, f)| f.family.as_str()).collect();
        assert_eq!(families, ["Noto Sans", "Noto Naskh Arabic", "BIZ UDPGothic", "Noto Sans Devanagari"], "{runs:?}");
        // The ranges tile the text, and each face shows its own piece.
        let mut at = 0;
        for (range, face) in &runs {
            assert_eq!(range.start, at);
            at = range.end;
            let piece = text.get(range.clone()).unwrap();
            assert!(face.covers(piece.chars()), "{} lacks glyphs for {piece:?}", face.family);
        }
        assert_eq!(at, text.len());
        assert_eq!(&text[runs[1].0.clone()], "مرحبا ");
        // One face for the whole text: the Latin run's face, with the others behind it.
        let one = face_for_runs("ABCDEF+Mystery", 400.0, 0.0, 32, text).expect("every character has a face");
        assert!(one.covers(text.chars()));
        assert_eq!(one.family, "Noto Sans, Noto Naskh Arabic, BIZ UDPGothic, Noto Sans Devanagari");
        for c in text.chars().filter(|c| !c.is_whitespace()) {
            let g = one.glyph(c).unwrap_or_else(|| panic!("no outline for {c}"));
            assert!(!g.ops.is_empty() && g.advance >= 0.0, "{c}");
        }
        let primary: Vec<bool> = ['H', 'م', '你', 'न'].iter().map(|c| one.is_primary(*c)).collect();
        assert_eq!(primary, [true, false, false, false]);
        // The outlines are the script faces' own.
        assert_eq!(one.glyph('م').unwrap(), runs[1].1.glyph('م').unwrap());
        assert_eq!(one.glyph('你').unwrap(), runs[2].1.glyph('你').unwrap());
    }

    #[test]
    fn a_text_in_one_script_keeps_the_single_face_of_the_old_path() {
        if fetched_dir().is_none() {
            return;
        }
        for (text, family) in
            [("Hello, world", "Noto Sans"), ("مرحبا بالعالم", "Noto Naskh Arabic"), ("你好世界", "BIZ UDPGothic"), ("ਪੰਜਾਬੀ", "Noto Sans Gurmukhi")]
        {
            let runs = faces_for_runs("ABCDEF+Mystery", 400.0, 0.0, 32, text);
            assert_eq!(runs.len(), 1, "{text}");
            assert_eq!(runs[0].0, 0..text.len());
            assert_eq!(runs[0].1.family, family, "{text}");
            let single = face_for_descriptor("ABCDEF+Mystery", 400.0, 0.0, 32, text).unwrap();
            assert_eq!(single.family, family);
            assert_eq!(face_for_runs("ABCDEF+Mystery", 400.0, 0.0, 32, text).unwrap().family, family);
        }
        // Japanese stays in one face: kanji and kana are not split.
        let runs = faces_for_runs("ABCDEF+Mystery", 400.0, 0.0, 32, "漢字とひらがな, カタカナ");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].1.family, "BIZ UDPGothic");
    }

    #[test]
    fn a_file_the_cache_let_go_of_is_the_same_font_for_a_face_that_still_holds_it() {
        // The cache keeps 16 files. Faces of one file are told apart by their bytes' `Arc`, so
        // reading a file again after the cache dropped it must not make a second copy while a face
        // holds the first (runs of one font were split in two when other tests loaded many fonts).
        let dir = std::env::temp_dir().join(format!("pdfcraft-faces-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts/Inter-Regular.ttf");
        let paths: Vec<PathBuf> = (0..20)
            .map(|i| {
                let p = dir.join(format!("copy{i}.ttf"));
                std::fs::copy(&source, &p).unwrap();
                p
            })
            .collect();
        let first = Face::from_file(&paths[0], "Inter", Source::LookAlike).unwrap();
        for p in &paths[1..] {
            Face::from_file(p, "Inter", Source::LookAlike).unwrap();
        }
        let again = Face::from_file(&paths[0], "Inter", Source::LookAlike).unwrap();
        assert!(first.same_font(&again), "one file, one set of bytes while a face holds it");
        let other = Face::from_file(&paths[1], "Inter", Source::LookAlike).unwrap();
        assert!(!first.same_font(&other), "another file is another font");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn characters_no_face_has_are_left_out_of_the_runs() {
        if fetched_dir().is_none() {
            return;
        }
        let text = "ab\u{e000}cd";
        let runs = faces_for_runs("ABCDEF+Mystery", 400.0, 0.0, 32, text);
        assert_eq!(runs.iter().map(|(r, _)| &text[r.clone()]).collect::<Vec<_>>(), ["ab", "cd"]);
        assert!(face_for_runs("ABCDEF+Mystery", 400.0, 0.0, 32, text).is_none());
        // A very long text is not cut (and does not take forever): it just gets no mixed face.
        let long: String = "a".repeat(MAX_RUN_CHARS) + "مرحبا你好";
        assert!(faces_for_runs("ABCDEF+Mystery", 400.0, 0.0, 32, &long).is_empty());
    }

    #[test]
    fn simplified_only_characters_get_the_simplified_face() {
        if fetched_dir().is_none() {
            return;
        }
        let pick = |text: &str| face_for_descriptor("ABCDEF+Mystery", 400.0, 0.0, 32, text).map(|f| f.family);
        // Characters only Simplified Chinese uses: the Japanese face lacks them, the Simplified one has them.
        assert_eq!(pick("们这个为说话").as_deref(), Some("LXGW WenKai"));
        assert_eq!(pick("请进过运远选").as_deref(), Some("LXGW WenKai"));
        // Traditional ones go to the Traditional face.
        assert_eq!(pick("們說對來觀氣").as_deref(), Some("LXGW WenKai TC"));
        // Shared characters keep the Japanese sans face.
        assert_eq!(pick("你好").as_deref(), Some("BIZ UDPGothic"));
        // Simplified text with a Latin word: the Latin run keeps the document's face.
        let text = "Hello 简体汉字";
        let runs = faces_for_runs("ABCDEF+Mystery", 400.0, 0.0, 32, text);
        assert_eq!(runs.iter().map(|(_, f)| f.family.as_str()).collect::<Vec<_>>(), ["Noto Sans", "LXGW WenKai"]);
        // Bold and the Simplified face: a bold file exists.
        let bold = face_for_descriptor("ABCDEF+Mystery-Bold", 700.0, 0.0, 32, "简体汉字").unwrap();
        assert_eq!(bold.family, "LXGW WenKai");
        let regular = face_for_descriptor("ABCDEF+Mystery", 400.0, 0.0, 32, "简体汉字").unwrap();
        assert!(bold.glyph('简').unwrap().ops != regular.glyph('简').unwrap().ops);
    }

    #[test]
    fn selawik_follows_the_weight_and_is_exact_only_where_it_matches_segoe_ui() {
        let Some(_) = look_alike_dirs().into_iter().find(|d| d.join("lookalike-selawik-regular.ttf").is_file()) else {
            eprintln!("skipped: the look-alike fonts are not fetched");
            return;
        };
        let a = alike_by_stem("lookalike-selawik").unwrap();
        let open = |weight: f32, italic: bool| open_alike(a, Want { bold: weight >= 650.0, italic, weight }, true).unwrap();
        let outlines: Vec<_> = [300.0, 400.0, 600.0, 700.0].iter().map(|w| open(*w, false).glyph('a').unwrap().ops).collect();
        for i in 0..outlines.len() {
            for j in i + 1..outlines.len() {
                assert!(outlines[i] != outlines[j], "weights {i} and {j} draw the same 'a'");
            }
        }
        // Semilight (350) is closer to regular; 551 to 650 is semibold; 651 and up is bold.
        assert_eq!(open(350.0, false).glyph('a'), open(400.0, false).glyph('a'));
        assert_eq!(open(349.0, false).glyph('a'), open(300.0, false).glyph('a'));
        assert_eq!(open(650.0, false).glyph('a'), open(600.0, false).glyph('a'));
        assert_eq!(open(651.0, false).glyph('a'), open(700.0, false).glyph('a'));
        assert!(open(400.0, false).is_metric_compatible() && open(300.0, false).is_metric_compatible() && open(700.0, false).is_metric_compatible());
        assert!(!open(600.0, false).is_metric_compatible(), "no Segoe UI Semibold advances to rely on");
        assert!(!open(400.0, true).is_metric_compatible(), "a sheared italic is not Segoe UI Italic");
        let slanted = open(400.0, true).glyph('l').unwrap();
        assert!(slanted.bbox[2] > open(400.0, false).glyph('l').unwrap().bbox[2] + 100.0);
    }

    #[test]
    fn dejavu_covers_what_the_name_table_sends_to_it() {
        let Some(_) = look_alike_dirs().into_iter().find(|d| d.join("lookalike-dejavusans-regular.ttf").is_file()) else {
            eprintln!("skipped: the look-alike fonts are not fetched");
            return;
        };
        for base in ["Verdana", "Tahoma-Bold", "DejaVuSansMono", "BitstreamVeraSerif-Roman"] {
            let (a, exact) = alike_for_name(base).unwrap();
            let face = open_alike(a, Want { bold: base.contains("Bold"), italic: false, weight: 400.0 }, exact).unwrap();
            assert!(face.covers("Hello, Привет, Ωmega, éüñ".chars()), "{base} {}", face.family);
        }
        // Real italic and bold files, not sheared or synthesised.
        let a = alike_by_stem("lookalike-dejavusans").unwrap();
        let italic = open_alike(a, Want { bold: false, italic: true, weight: 400.0 }, true).unwrap();
        assert!(italic.is_metric_compatible(), "DejaVu has an oblique file");
        let upright = open_alike(a, Want { bold: false, italic: false, weight: 400.0 }, true).unwrap();
        assert!(italic.glyph('l').unwrap().bbox[2] > upright.glyph('l').unwrap().bbox[2]);
    }

    // ---- the fetched look-alike files ----

    /// The `file = "lookalike-…"` names of ATTRIBUTION.toml.
    fn attributed_look_alikes() -> Vec<String> {
        let toml = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ATTRIBUTION.toml")).unwrap();
        toml.lines()
            .filter_map(|l| l.strip_prefix("file = \"")?.strip_suffix('"'))
            .filter(|f| f.starts_with("lookalike-"))
            .map(str::to_string)
            .collect()
    }

    /// The files a look-alike family is expected to have.
    fn files_of(a: &Alike) -> Vec<String> {
        let s = a.stem;
        match a.kind {
            Kind::Static4 => ["regular", "bold", "italic", "bolditalic"].iter().map(|x| format!("{s}-{x}.ttf")).collect(),
            Kind::Static2 => ["regular", "bold"].iter().map(|x| format!("{s}-{x}.ttf")).collect(),
            Kind::VarPair => vec![format!("{s}.ttf"), format!("{s}-italic.ttf")],
            Kind::VarUpright => vec![format!("{s}.ttf")],
            Kind::Weights => ["light", "regular", "semibold", "bold"].iter().map(|x| format!("{s}-{x}.ttf")).collect(),
        }
    }

    #[test]
    fn every_look_alike_in_the_code_is_attributed_and_every_attributed_one_is_used() {
        let attributed = attributed_look_alikes();
        let mut expected: Vec<String> = ALIKES.iter().flat_map(files_of).collect();
        for f in &expected {
            assert!(attributed.contains(f), "{f} is not in ATTRIBUTION.toml");
        }
        for f in &attributed {
            assert!(expected.contains(f), "{f} is attributed but no look-alike uses it");
        }
        expected.sort();
        expected.dedup();
        assert_eq!(expected.len(), attributed.len());
        // Every name-table entry points at a look-alike that exists.
        for (_, stem, _) in NAMES {
            assert!(alike_by_stem(stem).is_some(), "{stem}");
        }
    }

    /// A sample of each look-alike's script (Latin ones also cover accents).
    fn sample_of(stem: &str) -> &'static str {
        match stem {
            "lookalike-naskharabic" => "مرحبا بالعالم 123",
            "lookalike-sanshebrew" => "שלום עולם",
            "lookalike-sansdevanagari" => "नमस्ते दुनिया",
            "lookalike-sanstamil" => "வணக்கம் உலகம்",
            "lookalike-sansthai" => "สวัสดีชาวโลก",
            "lookalike-sansarmenian" => "Բարեւ աշխարհ",
            "lookalike-sansgeorgian" => "გამარჯობა მსოფლიო",
            "lookalike-nanumgothic" => "안녕하세요 Hello",
            "lookalike-bizudpgothic" => "こんにちは 漢字 Hello",
            "lookalike-lxgwwenkai" => "你好世界 漢字 Hello",
            "lookalike-lxgwwenkaigb" => "你好世界 简体汉字 们这个为说话 Hello",
            "lookalike-sansbengali" => "বাংলা ভাষা",
            "lookalike-sansgujarati" => "ગુજરાતી ભાષા",
            "lookalike-sansgurmukhi" => "ਪੰਜਾਬੀ ਭਾਸ਼ਾ",
            "lookalike-sanstelugu" => "తెలుగు భాష",
            "lookalike-sanskannada" => "ಕನ್ನಡ ಭಾಷೆ",
            "lookalike-sansmalayalam" => "മലയാളം ഭാഷ",
            "lookalike-sanssinhala" => "සිංහල භාෂාව",
            "lookalike-sanskhmer" => "ភាសាខ្មែរ",
            "lookalike-sanslao" => "ພາສາລາວ",
            "lookalike-sansmyanmar" => "မြန်မာဘာသာ",
            "lookalike-sansethiopic" => "አማርኛ ቋንቋ",
            "lookalike-sansmath" => "∶ ⊕ ← ‖ 𝑝 ∑",
            "lookalike-sanssymbols" => "← •",
            "lookalike-sanssymbols2" => "• ● ✁ ❞ 👍",
            "lookalike-notosans" | "lookalike-notoserif" | "lookalike-opensans" => "Hello, Привет, Ωmega, Zażółć, éüñ, Việt 0123",
            _ => "The quick brown fox jumps over the lazy dog, éüñ 0123456789",
        }
    }

    #[test]
    fn symbols_no_text_face_has_come_from_the_math_and_symbol_faces() {
        let Some(dir) = look_alike_dirs().into_iter().find(|d| d.join("lookalike-sansmath.ttf").is_file()) else {
            eprintln!("skipped: the look-alike fonts are not fetched (cargo xtask models, or set PDFCRAFT_MODELS)");
            return;
        };
        assert!(dir.join("lookalike-sanssymbols2.ttf").is_file());
        // U+2236 RATIO and U+2295 CIRCLED PLUS: in no text look-alike, in Noto Sans Math.
        let math = face_for_descriptor("ABCDEF+UnknownSans", 400.0, 0.0, 0, "\u{2236}\u{2295}").expect("a face for math symbols");
        assert!(math.family == "Noto Sans Math" || math.source == Source::Installed, "{}", math.family);
        // A dingbat and a pictograph: Noto Sans Symbols 2.
        let dingbat = face_for_descriptor("ABCDEF+UnknownSans", 400.0, 0.0, 0, "\u{2701}\u{1F44D}").expect("a face for dingbats");
        assert!(dingbat.family == "Noto Sans Symbols 2" || dingbat.source == Source::Installed, "{}", dingbat.family);
        // Text the text faces show keeps them.
        assert_ne!(face_for_descriptor("ABCDEF+UnknownSans", 400.0, 0.0, 0, "abc").map(|f| f.family), Some("Noto Sans Math".into()));
        // A line mixing them gets one face per stretch, combined.
        let mixed = face_for_runs("ABCDEF+UnknownSans", 400.0, 0.0, 0, "x \u{2236} 3").expect("a combined face");
        assert!(mixed.covers("x \u{2236} 3".chars()));
    }

    #[test]
    fn every_fetched_look_alike_loads_and_covers_its_script() {
        let Some(dir) = look_alike_dirs().into_iter().find(|d| d.join("lookalike-arimo.ttf").is_file()) else {
            eprintln!("skipped: the look-alike fonts are not fetched (cargo xtask models, or set PDFCRAFT_MODELS)");
            return;
        };
        for a in ALIKES {
            let sample = sample_of(a.stem);
            for file in files_of(a) {
                let path = dir.join(&file);
                assert!(path.is_file(), "{file} is missing from {}: run `cargo xtask models`", dir.display());
                let bytes = load(&path).unwrap_or_else(|| panic!("{file} cannot be read"));
                FontRef::from_index(&bytes, 0).unwrap_or_else(|e| panic!("{file} does not parse: {e}"));
            }
            for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
                let want = Want { bold, italic, weight: if bold { 700.0 } else { 400.0 } };
                let face = open_alike(a, want, false).unwrap_or_else(|| panic!("{} {bold} {italic} does not open", a.family));
                assert!(face.covers(sample.chars()), "{} lacks glyphs for {sample:?}", a.family);
                let first = sample.chars().find(|c| !c.is_whitespace()).unwrap();
                let g = face.glyph(first).unwrap_or_else(|| panic!("{} has no outline for {first}", a.family));
                assert!(!g.ops.is_empty() && g.advance > 0.0 && g.advance < 3.0, "{} {g:?}", a.family);
            }
        }
    }

    #[test]
    fn a_variable_look_alike_follows_the_requested_weight_and_a_missing_italic_is_sheared() {
        let Some(_) = look_alike_dirs().into_iter().find(|d| d.join("lookalike-notosans.ttf").is_file()) else {
            eprintln!("skipped: the look-alike fonts are not fetched");
            return;
        };
        let sans = alike_by_stem("lookalike-notosans").unwrap();
        let regular = open_alike(sans, Want { bold: false, italic: false, weight: 400.0 }, false).unwrap();
        let bold = open_alike(sans, Want { bold: true, italic: false, weight: 700.0 }, false).unwrap();
        assert!(bold.advance('n').unwrap() > regular.advance('n').unwrap() + 0.01, "bold is wider");
        assert!(bold.glyph('n').unwrap().ops != regular.glyph('n').unwrap().ops);
        // Hebrew has no italic file: the upright face is sheared.
        let hebrew = alike_by_stem("lookalike-sanshebrew").unwrap();
        let upright = open_alike(hebrew, Want { bold: false, italic: false, weight: 400.0 }, false).unwrap();
        let italic = open_alike(hebrew, Want { bold: false, italic: true, weight: 400.0 }, false).unwrap();
        assert!(italic.glyph('ל').unwrap().bbox[2] > upright.glyph('ל').unwrap().bbox[2]);
    }

    #[test]
    fn unknown_fonts_get_a_matching_face_not_nothing() {
        let Some(_) = look_alike_dirs().into_iter().find(|d| d.join("lookalike-notosans.ttf").is_file()) else {
            eprintln!("skipped: the look-alike fonts are not fetched");
            return;
        };
        let want = Want { bold: false, italic: false, weight: 400.0 };
        let pick = |base: &str, flags: u32, text: &str| {
            plan(base, flags, text).into_iter().filter_map(|(a, e)| open_alike(a, want, e)).find(|f| f.covers(text.chars())).map(|f| f.family)
        };
        assert_eq!(pick("ABCDEF+Mystery", 32 | 2, "Hello é").as_deref(), Some("Noto Serif"));
        assert_eq!(pick("ABCDEF+Mystery", 32, "Hello é").as_deref(), Some("Noto Sans"));
        assert_eq!(pick("ABCDEF+Mystery", 32 | 1, "Hello é").as_deref(), Some("Cousine"));
        assert_eq!(pick("Verdana", 32, "Hello é").as_deref(), Some("DejaVu Sans"));
        // Carlito has Greek and Cyrillic too.
        assert_eq!(pick("Calibri", 32, "Привет Ωmega").as_deref(), Some("Carlito"));
        assert_eq!(pick("Mystery", 32, "مرحبا").as_deref(), Some("Noto Naskh Arabic"));
        assert_eq!(pick("Mystery", 32, "한국어").as_deref(), Some("Nanum Gothic"));
        assert_eq!(pick("Mystery", 32, "日本語 ひらがな").as_deref(), Some("BIZ UDPGothic"));
        assert_eq!(pick("Mystery", 32, "你好").as_deref(), Some("BIZ UDPGothic"));
    }

    #[test]
    fn arabic_letters_join_through_the_face_s_own_shaping_tables() {
        let Some(dir) = fetched_dir() else { return };
        let face = Face::from_file(&dir.join("lookalike-naskharabic.ttf"), "Noto Naskh Arabic", Source::LookAlike).unwrap();
        let isolated = face.glyph('\u{0628}').unwrap();
        let [ini, med, fin] = [(false, true), (true, true), (true, false)].map(|(b, a)| face.joined_glyph("\u{0628}", b, a).unwrap());
        // Each joining form is its own glyph (an initial or medial beh is a short tooth, not the
        // isolated letter's wide bowl), and the unjoined letter is the isolated one.
        for (name, g) in [("initial", &ini), ("medial", &med), ("final", &fin)] {
            assert!(g.ops != isolated.ops, "{name}");
            assert!(g.advance > 0.0, "{name}");
        }
        assert!(med.advance < isolated.advance * 0.8, "{} vs {}", med.advance, isolated.advance);
        // Unjoined, it is the isolated letter (its body and dot may come in another order).
        let alone = face.joined_glyph("\u{0628}", false, false).unwrap();
        assert!((alone.advance - isolated.advance).abs() < 1e-9, "{alone:?}");
        assert!(alone.bbox.iter().zip(isolated.bbox).all(|(a, b)| (a - b).abs() < 0.5), "{alone:?}");
        // Lam-alef: one ligature glyph for the two letters.
        let la = face.joined_glyph("\u{0644}\u{0627}", false, false).unwrap();
        assert!(la.advance > 0.0 && !la.ops.is_empty());
        // Nothing for what the face can't draw, or for nothing.
        assert!(face.joined_glyph("日", false, false).is_none());
        assert!(face.joined_glyph("", true, true).is_none());
    }
}
