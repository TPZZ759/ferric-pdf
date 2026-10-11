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
        let font = self.font()?;
        let loc = self.location(&font);
        let loc = LocationRef::from(&loc);
        let upem = f64::from(font.metrics(Size::unscaled(), loc).units_per_em.max(1));
        let gid = font.charmap().map(c)?;
        let advance = f64::from(font.glyph_metrics(Size::unscaled(), loc).advance_width(gid)?) / upem;
        let mut pen = PdfPen::new(1000.0 / upem);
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
    last: [f64; 2],
    bbox: [f64; 4],
    points: usize,
}

impl PdfPen {
    fn new(scale: f64) -> Self {
        PdfPen { out: Vec::new(), scale, last: [0.0; 2], bbox: [f64::MAX, f64::MAX, f64::MIN, f64::MIN], points: 0 }
    }

    fn pt(&mut self, x: f32, y: f32) -> [f64; 2] {
        let p = [f64::from(x) * self.scale, f64::from(y) * self.scale];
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
    Some(Face { bytes, index: entry.index, axes: Vec::new(), family: entry.family_name.clone(), source: Source::Installed })
}

/// Open fonts with the metrics of common document fonts: (folded family names they stand in
/// for, look-alike file stem, family name, whether it is one variable file per slant).
const LOOK_ALIKES: &[(&[&str], &str, &str, bool)] = &[
    (&["calibri"], "lookalike-carlito", "Carlito", false),
    (&["cambria"], "lookalike-caladea", "Caladea", false),
    (&["arial", "helvetica", "liberationsans", "arimo", "arialnova"], "lookalike-arimo", "Arimo", true),
    (&["timesnewroman", "times", "liberationserif", "tinos", "timesroman"], "lookalike-tinos", "Tinos", false),
    (&["couriernew", "courier", "liberationmono", "cousine"], "lookalike-cousine", "Cousine", false),
];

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

fn look_alike_face(base_font: &str, bold: bool, italic: bool) -> Option<Face> {
    let family = base_family(base_font);
    let &(_, stem, name, variable) = LOOK_ALIKES.iter().find(|(names, ..)| names.contains(&family.as_str()))?;
    let (file, axes) = if variable {
        (format!("{stem}{}.ttf", if italic { "-italic" } else { "" }), vec![("wght", if bold { 700.0 } else { 400.0 })])
    } else {
        let style = match (bold, italic) {
            (false, false) => "regular",
            (true, false) => "bold",
            (false, true) => "italic",
            (true, true) => "bolditalic",
        };
        (format!("{stem}-{style}.ttf"), Vec::new())
    };
    let bytes = look_alike_dirs().iter().map(|d| d.join(&file)).find(|p| p.is_file()).and_then(|p| load(&p))?;
    FontRef::from_index(&bytes, 0).ok()?;
    Some(Face { bytes, index: 0, axes, family: name.to_string(), source: Source::LookAlike })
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
    /// The first face in the font file at `path`, under `family`. For tests and tools.
    pub fn from_file(path: &Path, family: &str, source: Source) -> Option<Face> {
        let bytes = load(path)?;
        FontRef::from_index(&bytes, 0).ok()?;
        Some(Face { bytes, index: 0, axes: Vec::new(), family: family.to_string(), source })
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
/// licence allows embedding), else its look-alike. `None` when neither is available.
pub fn face_for(base_font: &str, bold: bool, italic: bool) -> Option<Face> {
    if let Some(face) = overridden() {
        return face;
    }
    installed_face(base_font, bold, italic).or_else(|| look_alike_face(base_font, bold, italic))
}

/// [`face_for`], keeping only a face with glyphs for all of `text`: first the installed font, then
/// the look-alike.
pub fn face_covering(base_font: &str, bold: bool, italic: bool, text: &str) -> Option<Face> {
    if let Some(face) = overridden() {
        return face.filter(|f| f.covers(text.chars()));
    }
    [installed_face(base_font, bold, italic), look_alike_face(base_font, bold, italic)].into_iter().flatten().find(|f| f.covers(text.chars()))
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
        let face = Face { bytes, index: inter.index, axes: Vec::new(), family: inter.family_name.clone(), source: Source::Installed };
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
}
