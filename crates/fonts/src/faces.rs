//! Faces to draw edited text in when a PDF's embedded font lacks a glyph (a subset holds only the
//! glyphs the document used): the same font installed on this computer, when its licence allows
//! embedding a subset of it, else an open metric-compatible look-alike (Carlito for Calibri,
//! Arimo for Arial, …) fetched by `cargo xtask models` beside the OCR models.
//!
//! Only the glyphs an edit needs go into the PDF, drawn as outlines (see AGENTS.md §1.4). An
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
    bytes: Arc<Vec<u8>>,
    index: u32,
    /// Variable font axes to set (`wght` for bold), as (tag, value).
    axes: Vec<(&'static str, f32)>,
    /// Horizontal shear for an italic the family has no file for (x += y * skew).
    skew: f64,
    /// Whether the face has the metrics of the font it stands in for (the installed font itself, or
    /// Carlito for Calibri): then no advance needs fitting ([`Face::glyph_fitted`]).
    exact: bool,
    pub family: String,
    pub source: Source,
}

impl std::fmt::Debug for Face {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Face").field("family", &self.family).field("source", &self.source).field("index", &self.index).finish()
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

impl Face {
    fn font(&self) -> Option<FontRef<'_>> {
        FontRef::from_index(&self.bytes, self.index).ok()
    }

    fn location(&self, font: &FontRef) -> Location {
        font.axes().location(self.axes.iter().copied())
    }

    /// Whether the face has a glyph for every one of `chars`.
    pub fn covers(&self, chars: impl IntoIterator<Item = char>) -> bool {
        let Some(font) = self.font() else { return false };
        let map = font.charmap();
        chars.into_iter().all(|c| c.is_whitespace() || map.map(c).is_some())
    }

    /// The outline of `c`, or `None` if the face has no glyph for it (or it is too complex).
    pub fn glyph(&self, c: char) -> Option<GlyphPath> {
        self.glyph_xf(c, 1.0, 0.0)
    }

    /// The advance of `c` in em, if the face has a glyph for it.
    pub fn advance(&self, c: char) -> Option<f64> {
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
        if self.exact || !target_advance_em.is_finite() || target_advance_em <= 0.0 || target_advance_em > 8.0 {
            return self.glyph(c);
        }
        let own = self.advance(c)?;
        if own <= 1e-6 {
            return self.glyph(c);
        }
        let scale = (target_advance_em / own).clamp(0.8, 1.25);
        // Centre what is left over (or taken away) in 1000-unit em.
        let dx = (target_advance_em - own * scale) * 500.0;
        let mut g = self.glyph_xf(c, scale, dx)?;
        g.advance = target_advance_em;
        Some(g)
    }

    /// The outline with x scaled by `sx` and moved by `dx` (1000-unit em), advance unscaled.
    fn glyph_xf(&self, c: char, sx: f64, dx: f64) -> Option<GlyphPath> {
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
        if let Some(glyph) = font.outline_glyphs().get(gid) {
            glyph.draw(DrawSettings::unhinted(Size::unscaled(), loc), &mut pen).ok()?;
        }
        if pen.points > MAX_POINTS {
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
    skew: f64,
    last: [f64; 2],
    bbox: [f64; 4],
    points: usize,
}

impl PdfPen {
    fn new(scale: f64) -> Self {
        PdfPen { out: Vec::new(), scale, sx: 1.0, dx: 0.0, skew: 0.0, last: [0.0; 2], bbox: [f64::MAX, f64::MAX, f64::MIN, f64::MIN], points: 0 }
    }

    fn pt(&mut self, x: f32, y: f32) -> [f64; 2] {
        let (px, py) = (f64::from(x) * self.scale, f64::from(y) * self.scale);
        let p = [px * self.sx + py * self.skew + self.dx, py];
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
    // print only, bitmap only, or no subsetting (we only ever embed a subset, as outlines).
    let embeddable = matches!(fs_type & 0x000F, 0 | 8) && fs_type & 0x0300 == 0;
    if !embeddable {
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
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, b)) = cache.iter().find(|(p, _)| p == path) {
        return Some(b.clone());
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let bytes = Arc::new(std::fs::read(path).ok()?);
    if cache.len() >= 16 {
        cache.remove(0);
    }
    cache.push((path.to_path_buf(), bytes.clone()));
    Some(bytes)
}

/// The installed face for `base_font` (a PDF `/BaseFont`) in the given style: the face with that
/// PostScript name, else one of the family in the closest style.
fn installed_face(base_font: &str, bold: bool, italic: bool) -> Option<Face> {
    let faces = installed();
    let ps = fold(untagged(base_font));
    let family = base_family(base_font);
    let entry = faces.iter().find(|e| !e.postscript.is_empty() && e.postscript == ps).or_else(|| {
        let mut same: Vec<&Entry> = faces.iter().filter(|e| e.family == family).collect();
        same.sort_by_key(|e| (e.bold != bold) as u8 * 2 + (e.italic != italic) as u8);
        same.into_iter().next()
    })?;
    let bytes = load(&entry.path)?;
    FontRef::from_index(&bytes, entry.index).ok()?;
    Some(Face { bytes, index: entry.index, axes: Vec::new(), skew: 0.0, exact: true, family: entry.family_name.clone(), source: Source::Installed })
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
];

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
    ("dejavusansmono*", "lookalike-cousine", false),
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
    ("verdana*", "lookalike-notosans", false),
    ("tahoma*", "lookalike-notosans", false),
    ("segoe*", "lookalike-notosans", false),
    ("notosans*", "lookalike-notosans", true),
    ("dejavusans*", "lookalike-notosans", false),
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
    ("dejavuserif*", "lookalike-notoserif", false),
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
        } else if any(&[(0x0B80, 0x0BFF)]) {
            Script::Tamil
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

    /// The look-alikes that carry this script, best first.
    fn stems(self) -> &'static [&'static str] {
        match self {
            Script::Arabic => &["lookalike-naskharabic"],
            Script::Hebrew => &["lookalike-sanshebrew"],
            Script::Devanagari => &["lookalike-sansdevanagari"],
            Script::Tamil => &["lookalike-sanstamil"],
            Script::Thai => &["lookalike-sansthai"],
            Script::Armenian => &["lookalike-sansarmenian"],
            Script::Georgian => &["lookalike-sansgeorgian"],
            Script::Hangul => &["lookalike-nanumgothic"],
            Script::Kana => &["lookalike-bizudpgothic"],
            Script::Han => &["lookalike-bizudpgothic", "lookalike-lxgwwenkai"],
        }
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

fn open_alike(a: &Alike, want: Want, exact: bool) -> Option<Face> {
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
    };
    let bytes = look_alike_dirs().iter().map(|d| d.join(&file)).find(|p| p.is_file()).and_then(|p| load(&p))?;
    FontRef::from_index(&bytes, 0).ok()?;
    Some(Face { bytes, index: 0, axes, skew, exact, family: a.family.to_string(), source: Source::LookAlike })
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
        for stem in script.stems() {
            push(stem, false);
        }
    }
    push(generic_stem(generic_kind(base_font, flags)), false);
    for stem in ["lookalike-notosans", "lookalike-notoserif"] {
        push(stem, false);
    }
    out
}

/// The font's style, from its name and descriptor: bold from `Bold`/`Black`… in the name, a weight of
/// 600 or more or the ForceBold flag; italic from the name, a non-zero italic angle or the Italic flag.
fn want_from_descriptor(base_font: &str, weight: f64, italic_angle: f64, flags: u32) -> Want {
    let (name_bold, name_italic) = crate::pdf::style_from_name(base_font);
    let weight = if weight.is_finite() { weight } else { 0.0 };
    let bold = name_bold || weight >= 600.0 || flags & 262_144 != 0;
    let italic = name_italic || (italic_angle.is_finite() && italic_angle.abs() > 0.1) || flags & 64 != 0;
    let w = if bold {
        weight.max(700.0)
    } else if weight > 0.0 {
        weight
    } else {
        400.0
    };
    Want { bold, italic, weight: w.clamp(100.0, 900.0) as f32 }
}

/// The installed font, else the first look-alike in [`plan`] that has glyphs for `text`.
fn choose(base_font: &str, want: Want, flags: u32, text: &str) -> Option<Face> {
    let needs = |f: &Face| text.is_empty() || f.covers(text.chars());
    if let Some(f) = installed_face(base_font, want.bold, want.italic).filter(|f| needs(f)) {
        return Some(f);
    }
    plan(base_font, flags, text).into_iter().filter_map(|(a, exact)| open_alike(a, want, exact)).find(|f| needs(f))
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

    /// The first face in the font file at `path`, under `family`. For tests and tools.
    pub fn from_file(path: &Path, family: &str, source: Source) -> Option<Face> {
        let bytes = load(path)?;
        FontRef::from_index(&bytes, 0).ok()?;
        Some(Face { bytes, index: 0, axes: Vec::new(), skew: 0.0, exact: true, family: family.to_string(), source })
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

/// The best face to draw `base_font`'s missing glyphs in: the font itself if installed (and its
/// licence allows embedding), else its look-alike, else the generic face for its kind (serif, sans,
/// fixed-pitch). `None` only when no look-alike fonts are available at all.
pub fn face_for(base_font: &str, bold: bool, italic: bool) -> Option<Face> {
    if let Some(face) = overridden() {
        return face;
    }
    let want = Want { bold, italic, weight: if bold { 700.0 } else { 400.0 } };
    choose(base_font, want, 0, "")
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
    if let Some(face) = overridden() {
        return face.filter(|f| f.covers(text.chars()));
    }
    choose(base_font, want_from_descriptor(base_font, weight, italic_angle, flags), flags, text)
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
        Some(if self.face.exact { own } else { self.widths.get(&c).copied().unwrap_or(own * self.ratio) })
    }

    /// The outline of `c` fitted to [`Fitter::advance`].
    pub fn glyph(&self, c: char) -> Option<GlyphPath> {
        if self.face.exact {
            return self.face.glyph(c);
        }
        self.face.glyph_fitted(c, self.advance(c)?)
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
            ("Verdana", "Noto Sans"),
            ("Verdana-Bold", "Noto Sans"),
            ("Tahoma", "Noto Sans"),
            ("SegoeUI", "Noto Sans"),
            ("SegoeUI-Semibold", "Noto Sans"),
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
            ("DejaVuSans", "Noto Sans"),
            ("DejaVuSansMono", "Cousine"),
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
        assert_eq!(order("Verdana", 32, "abc"), ["Noto Sans", "Noto Serif"]);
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
        assert_eq!(order("Mystery", 32, "你好")[..2], ["BIZ UDPGothic", "LXGW WenKai TC"]);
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
            "lookalike-notosans" | "lookalike-notoserif" | "lookalike-opensans" => "Hello, Привет, Ωmega, Zażółć, éüñ, Việt 0123",
            _ => "The quick brown fox jumps over the lazy dog, éüñ 0123456789",
        }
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
        assert_eq!(pick("Verdana", 32, "Hello é").as_deref(), Some("Noto Sans"));
        // Carlito has Greek and Cyrillic too.
        assert_eq!(pick("Calibri", 32, "Привет Ωmega").as_deref(), Some("Carlito"));
        assert_eq!(pick("Mystery", 32, "مرحبا").as_deref(), Some("Noto Naskh Arabic"));
        assert_eq!(pick("Mystery", 32, "한국어").as_deref(), Some("Nanum Gothic"));
        assert_eq!(pick("Mystery", 32, "日本語 ひらがな").as_deref(), Some("BIZ UDPGothic"));
        assert_eq!(pick("Mystery", 32, "你好").as_deref(), Some("BIZ UDPGothic"));
    }
}
