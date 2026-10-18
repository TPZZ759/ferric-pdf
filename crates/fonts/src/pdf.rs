//! What content editing and redaction need from a PDF font: how to split a string into character
//! codes, each code's advance width, the glyph height (ascent, descent), and what each code means
//! (Unicode) — and back, which text the font can show. Widths come from the font dictionary
//! (`/Widths`, `/W`, `/DW`, `/MissingWidth`); the standard 14 fonts without widths use
//! approximations. Meanings come from `/ToUnicode`, else the encoding (`/Encoding` base and
//! `/Differences` glyph names, ISO 32000-2 Annex D).

use std::borrow::Cow;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use pdfcraft_cos::{DepCache, Dict, Document, ObjRef, Object};

/// How the bytes of a string map to codes.
#[derive(Clone, Debug, PartialEq)]
enum Codes {
    One,
    Two,
    /// Codespace ranges `(length, low, high)` from an embedded CMap.
    Ranges(Vec<(usize, Vec<u8>, Vec<u8>)>),
}

#[derive(Clone, Debug, PartialEq)]
enum Std14 {
    Helvetica,
    Times,
    Courier,
    Symbolic,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Metrics {
    codes: Codes,
    /// Simple fonts: `/FirstChar` and `/Widths`.
    first: u32,
    widths: Vec<f64>,
    /// Composite fonts: CID → width, and CID ranges with one width.
    cid_widths: HashMap<u32, f64>,
    cid_ranges: Vec<(u32, u32, f64)>,
    /// Code → CID for embedded non-identity CMaps (`cidrange` / `cidchar`).
    cid_map: Vec<(u32, u32, u32)>,
    default: f64,
    std14: Option<Std14>,
    /// A standard font without `/Widths`: each code's advance (em) from the font's metrics, when
    /// its glyph has one (ISO 32000-2 §9.6.2.2).
    std_widths: Vec<Option<f64>>,
    /// Glyph units → text space (0.001, or `/FontMatrix[0]` for Type 3).
    pub scale: f64,
    /// Glyph box in text space per unit of font size.
    pub ascent: f64,
    pub descent: f64,
    pub composite: bool,
    /// Code → Unicode text.
    unicode: Unicode,
    /// `/BaseFont` (or Type 3 descriptor's `/FontName`), and whether it is a subset (`ABCDEF+Name`: other glyphs are missing).
    pub base_font: String,
    pub subset: bool,
    /// Whether the PDF identifies this face as bold or italic. These come from the
    /// font name and, when present, `/FontDescriptor` flags/weight/angle.
    pub bold: bool,
    pub italic: bool,
    /// The descriptor's `/Flags` (0 without one), the weight (`/FontWeight`, else 700 for a bold font
    /// and 400) and the italic angle (`/ItalicAngle`, else -12 for an italic font and 0): what
    /// [`crate::faces::face_for_descriptor`] picks a look-alike by.
    pub flags: u32,
    pub weight: f64,
    pub italic_angle: f64,
    /// The descriptor's `/StemV` (0 without one).
    stem_v: f64,
    /// The font's embedded program, whose strokes' thickness ([`Metrics::stroke`]) is measured
    /// when a look-alike standing in for the font needs it, not when the font is read.
    program: Option<ProgramRef>,
    /// Bytes per code for writing new text (1 for simple fonts, else the codespace length).
    code_len: usize,
    /// Valid single-character explicit mappings, preindexed once for large full CJK fonts.
    explicit_reverse: HashMap<char, u32>,
    /// Whether the font is written vertically (a composite font whose CMap has `/WMode 1`, as
    /// `Identity-V` does, ISO 32000-2 §9.7.4.3): glyphs then advance down the page.
    pub vertical: bool,
    /// Vertical metrics (glyph units): `/DW2` (the vertical origin's y and the advance, default
    /// `[880 -1000]`) and `/W2` per CID (advance, origin x, origin y), singles and ranges.
    dw2: (f64, f64),
    w2: HashMap<u32, (f64, f64, f64)>,
    w2_ranges: Vec<(u32, u32, (f64, f64, f64))>,
    /// A simple subset font's embedded TrueType program: one bit per code whose glyph is in the
    /// program (a subset's `/Widths` often lists every code; its program has only the glyphs the
    /// page used, and new text in the others drew nothing).
    program_codes: Option<[u64; 4]>,
    /// Characters the page was seen drawing with codes the font's own mapping doesn't give for
    /// them (an Arabic letter's contextual form, whose glyph its ToUnicode names as the bare
    /// letter): learned from the page's own words ([`Metrics::learn`]), code bytes in drawing order.
    learned: HashMap<char, Vec<u8>>,
}

/// Fonts whose metrics [`Metrics::shared`] keeps.
const SHARED_CAPACITY: usize = 256;

thread_local! {
    static SHARED: std::cell::RefCell<DepCache<(u64, Dict), Rc<Metrics>>> = const { std::cell::RefCell::new(DepCache::new(SHARED_CAPACITY)) };
}

thread_local! {
    static READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A hash of a dictionary's entries (names, and values to a few levels), to tell fonts apart
/// before comparing them.
fn dict_hash(d: &Dict) -> u64 {
    fn mix(h: u64, bytes: &[u8]) -> u64 {
        bytes.iter().fold(h, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
    }
    fn object(h: u64, o: &Object, depth: u8) -> u64 {
        match o {
            Object::Null => mix(h, b"n"),
            Object::Bool(b) => mix(h, &[b'b', u8::from(*b)]),
            Object::Int(i) => mix(mix(h, b"i"), &i.to_le_bytes()),
            Object::Real(r) => mix(mix(h, b"r"), &r.to_bits().to_le_bytes()),
            Object::String(s) => mix(mix(h, b"s"), &s.bytes),
            Object::Name(n) => mix(mix(h, b"/"), n),
            Object::Ref(r) => mix(mix(h, b"R"), &[r.num.to_le_bytes().as_slice(), &r.generation.to_le_bytes()].concat()),
            Object::Array(a) if depth > 0 => a.iter().fold(mix(h, b"["), |h, x| object(h, x, depth - 1)),
            Object::Dict(d) if depth > 0 => dict(h, d, depth - 1),
            Object::Stream(s) if depth > 0 => dict(h, &s.dict, depth - 1),
            _ => mix(h, b"~"),
        }
    }
    fn dict(h: u64, d: &Dict, depth: u8) -> u64 {
        d.iter().fold(h, |h, (k, v)| object(mix(h, k), v, depth))
    }
    dict(0xcbf2_9ce4_8422_2325, d, 3)
}

fn nums(doc: &Document, o: Option<&Object>) -> Vec<f64> {
    o.map(|o| doc.resolve(o))
        .and_then(|a| a.as_array().map(|a| a.iter().map(|x| doc.resolve(x).as_f64().unwrap_or(0.0)).collect()))
        .unwrap_or_default()
}

fn dict(doc: &Document, o: Option<&Object>) -> Option<Dict> {
    o.and_then(|o| doc.resolve(o).as_dict().cloned())
}

/// A source PDF's sfnt program for an in-memory editor. Never a bundled font or an export
/// fallback. Type 1/Type 3 programs cannot be consumed by an sfnt text renderer.
pub fn embedded_sfnt(doc: &Document, font: &Dict) -> Option<Vec<u8>> {
    use skrifa::{MetadataProvider as _, raw::TableProvider as _};
    let descendant = dict(doc, font.get(b"DescendantFonts").and_then(|o| doc.resolve(o).as_array().and_then(|a| a.first()).cloned()).as_ref());
    let descriptor = dict(doc, descendant.as_ref().unwrap_or(font).get(b"FontDescriptor"))?;
    for key in [b"FontFile2".as_slice(), b"FontFile3".as_slice()] {
        let Some(object) = descriptor.get(key) else { continue };
        let object = doc.resolve(object);
        let Object::Stream(stream) = object.as_ref() else { continue };
        let Ok(mut bytes) = stream.decoded_within(16 << 20) else { continue };
        let Ok(face) = skrifa::FontRef::from_index(&bytes, 0) else { continue };
        if face.metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default()).units_per_em == 0 {
            continue;
        }
        if face.charmap().mappings().next().is_some() {
            return Some(bytes);
        }
        // Some PDF generators keep a Mac format-6 code→glyph cmap. egui accepts Unicode
        // format-4/12 cmaps. Combine the PDF's Unicode meanings with the source glyph IDs;
        // only this in-memory copy gets a new cmap, never the working PDF or a font asset.
        let Ok(cmap) = face.cmap() else { continue };
        let metrics = Metrics::from_dict(doc, font);
        if metrics.composite {
            continue;
        }
        let mut mappings = std::collections::BTreeMap::new();
        for code in 0..=255 {
            let Some(text) = metrics.unicode.text(code) else { continue };
            let Some(ch) = only_char(&text) else { continue };
            let Some(glyph) = cmap.map_codepoint(code).or_else(|| cmap.map_codepoint(code + 0xf000)) else { continue };
            let glyph = glyph.to_u32();
            if glyph > 0 {
                mappings.entry(u32::from(ch)).or_insert(glyph);
            }
        }
        if !mappings.is_empty()
            && append_editor_cmap(&mut bytes, &mappings).is_some()
            && skrifa::FontRef::new(&bytes).is_ok_and(|font| font.charmap().mappings().next().is_some())
        {
            return Some(bytes);
        }
    }
    None
}

/// The weight the font's embedded program states ([`crate::weight::program_weight`]): its
/// `/FontFile`, `/FontFile2` or `/FontFile3`, when it decodes to at most 4 MiB.
fn program_weight(doc: &Document, font: &Dict) -> Option<f64> {
    // Read once per program: what a program states of its weight doesn't change.
    type Cache = Vec<((u32, u16, usize, u64), Option<f64>)>;
    static CACHE: std::sync::Mutex<Cache> = std::sync::Mutex::new(Vec::new());
    let descendant = dict(doc, font.get(b"DescendantFonts").and_then(|o| doc.resolve(o).as_array().and_then(|a| a.first()).cloned()).as_ref());
    let descriptor = dict(doc, descendant.as_ref().unwrap_or(font).get(b"FontDescriptor"))?;
    for key in [b"FontFile2".as_slice(), b"FontFile3".as_slice(), b"FontFile".as_slice()] {
        let Some(object) = descriptor.get(key) else { continue };
        let object = doc.resolve(object);
        let Object::Stream(stream) = object.as_ref() else { continue };
        // A program given directly (not by reference) has no object number: it is read each time.
        let cache_key = descriptor.get(key).and_then(Object::as_ref).map(|r| program_key(r, stream));
        let kept = cache_key.and_then(|k| CACHE.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(c, _)| *c == k).map(|(_, v)| *v));
        let weight = match kept {
            Some(w) => w,
            None => {
                let w = stream.decoded_within(4 << 20).ok().and_then(|bytes| crate::weight::program_weight(&bytes));
                if let Some(k) = cache_key {
                    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
                    if cache.len() >= 512 {
                        cache.remove(0);
                    }
                    cache.push((k, w));
                }
                w
            }
        };
        if weight.is_some() {
            return weight;
        }
    }
    None
}

/// A font program stream as the document holds it: what [`Metrics::stroke`] measures.
#[derive(Clone)]
struct ProgramRef {
    reference: ObjRef,
    object: Arc<Object>,
}

impl PartialEq for ProgramRef {
    fn eq(&self, other: &Self) -> bool {
        self.reference == other.reference && Arc::ptr_eq(&self.object, &other.object)
    }
}

impl std::fmt::Debug for ProgramRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ProgramRef({})", self.reference)
    }
}

/// Identifies a program stream by its object, length and the bytes at its ends: what the caches
/// of facts about programs are keyed by (a rewritten program differs in length or in its ends).
fn program_key(reference: ObjRef, stream: &pdfcraft_cos::Stream) -> (u32, u16, usize, u64) {
    let raw: &[u8] = &stream.raw;
    let mix = |bytes: &[u8], h: u64| bytes.iter().fold(h, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    let head = raw.get(..raw.len().min(512)).unwrap_or_default();
    let tail = raw.get(raw.len().saturating_sub(512)..).unwrap_or_default();
    (reference.num, reference.generation, raw.len(), mix(tail, mix(head, 0xcbf2_9ce4_8422_2325_u64)))
}

/// The program stream of a font (`/FontFile2`, `/FontFile3`, then `/FontFile`), as the first of
/// them the descriptor has.
fn program_ref(doc: &Document, font: &Dict) -> Option<ProgramRef> {
    let descendant = dict(doc, font.get(b"DescendantFonts").and_then(|o| doc.resolve(o).as_array().and_then(|a| a.first()).cloned()).as_ref());
    let descriptor = dict(doc, descendant.as_ref().unwrap_or(font).get(b"FontDescriptor"))?;
    let reference = [b"FontFile2".as_slice(), b"FontFile3".as_slice(), b"FontFile".as_slice()].iter().find_map(|k| descriptor.get(k)?.as_ref())?;
    let object = doc.get(reference);
    matches!(object.as_ref(), Object::Stream(_)).then_some(ProgramRef { reference, object })
}

/// The stroke thickness of an embedded program ([`crate::weight::program_stroke`]), measured once
/// per program (a few hundred kept, by the program stream's object and bytes).
fn program_stroke(program: &ProgramRef) -> Option<f64> {
    type Cache = Vec<((u32, u16, usize, u64), Option<f64>)>;
    static CACHE: std::sync::Mutex<Cache> = std::sync::Mutex::new(Vec::new());
    let Object::Stream(stream) = program.object.as_ref() else { return None };
    let key = program_key(program.reference, stream);
    if let Some((_, v)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| *k == key) {
        return *v;
    }
    let value = stream.decoded_within(4 << 20).ok().and_then(|b| crate::weight::program_stroke(&b));
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 512 {
        cache.remove(0);
    }
    cache.push((key, value));
    value
}

/// Which codes 0–255 of a simple font have a glyph in its embedded TrueType program
/// (`/FontFile2`), looked up as ISO 32000-2 §9.6.5.4 says: through the (3,1) cmap by the code's
/// Unicode meaning for a nonsymbolic font, else through (3,0) (the code, or it plus 0xF000,
/// 0xF100 or 0xF200) and (1,0). A glyph counts when it has an outline, or when it is a space.
/// `None` without such a program (or one that can't be read). Cached per program stream.
fn program_codes(doc: &Document, font: &Dict, m: &Metrics) -> Option<[u64; 4]> {
    use skrifa::raw::TableProvider as _;
    type Cache = Vec<((u32, u16, usize, u64, u64), Option<[u64; 4]>)>;
    static CACHE: std::sync::Mutex<Cache> = std::sync::Mutex::new(Vec::new());
    let descriptor = dict(doc, font.get(b"FontDescriptor"))?;
    let Some(reference) = descriptor.get(b"FontFile2").and_then(Object::as_ref) else {
        return charset_codes(doc, &descriptor, m);
    };
    let object = doc.get(reference);
    let Object::Stream(stream) = object.as_ref() else { return None };
    let head = stream.raw.get(..stream.raw.len().min(512)).unwrap_or_default();
    let fnv = head.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    // The lookup depends on the font's encoding too: key it by the meanings of the codes.
    let meanings = (0..256u32).fold(0xcbf2_9ce4_8422_2325_u64, |h, c| {
        m.unicode.encoding.get(&c).map_or(h, |t| t.bytes().fold(h ^ u64::from(c), |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)))
    });
    let key = (reference.num, reference.generation, stream.raw.len(), fnv, meanings ^ u64::from(m.flags));
    if let Some((_, v)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| *k == key) {
        return *v;
    }
    let value = stream.decoded_within(16 << 20).ok().and_then(|bytes| {
        let f = skrifa::FontRef::from_index(&bytes, 0).ok()?;
        let (loca, glyf) = (f.loca(None).ok()?, f.glyf().ok()?);
        let cmap = f.cmap().ok()?;
        let table = |platform: u16, encoding: u16| {
            cmap.encoding_records()
                .iter()
                .find(|r| r.platform_id() == skrifa::raw::tables::cmap::PlatformId::new(platform) && r.encoding_id() == encoding)
                .and_then(|r| r.subtable(cmap.offset_data()).ok())
        };
        let (unicode, symbol, mac) = (table(3, 1), table(3, 0), table(1, 0));
        let nonsymbolic = m.flags & 4 == 0 || m.flags & 32 != 0;
        let mut bits = [0u64; 4];
        for code in 0..256u32 {
            // The encoding's meaning picks the (3,1) glyph; any meaning (ToUnicode too) says
            // whether an empty glyph is a space.
            let named = m.unicode.encoding.get(&code);
            let text = m.unicode.text(code);
            let by_unicode = || unicode.as_ref().zip(named.and_then(|t| t.chars().next())).and_then(|(t, c)| t.map_codepoint(c));
            let by_symbol =
                || symbol.as_ref().and_then(|t| [code, 0xF000 | code, 0xF100 | code, 0xF200 | code].into_iter().find_map(|c| t.map_codepoint(c)));
            let by_mac = || mac.as_ref().and_then(|t| t.map_codepoint(code));
            let gid = if nonsymbolic { by_unicode().or_else(by_symbol).or_else(by_mac) } else { by_symbol().or_else(by_mac).or_else(by_unicode) };
            let Some(gid) = gid.filter(|g| g.to_u32() != 0) else { continue };
            let blank = text.as_deref().is_some_and(|t| !t.is_empty() && t.chars().all(char::is_whitespace));
            let present = match loca.get_glyf(gid, &glyf) {
                Ok(Some(_)) => true,
                Ok(None) => blank,
                Err(_) => false,
            };
            if present && let Some(word) = bits.get_mut((code / 64) as usize) {
                *word |= 1 << (code % 64);
            }
        }
        Some(bits)
    });
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 512 {
        cache.remove(0);
    }
    cache.push((key, value));
    value
}

/// Which codes 0–255 of a Type 1 subset have a glyph, from its descriptor's `/CharSet` (the glyph
/// names the subset keeps, which pdfTeX and others write): a code counts when a standard name of
/// its character (or `uniXXXX`) is listed. `None` without a `/CharSet`.
fn charset_codes(doc: &Document, descriptor: &Dict, m: &Metrics) -> Option<[u64; 4]> {
    let charset = doc.resolve(descriptor.get(b"CharSet")?);
    let listed = charset.as_string()?;
    let names: HashSet<&[u8]> = listed.bytes.split(|b| *b == b'/' || b.is_ascii_whitespace()).filter(|n| !n.is_empty()).collect();
    if names.is_empty() {
        return None;
    }
    let mut bits = [0u64; 4];
    for code in 0..256u32 {
        let Some(c) = m.unicode.text(code).as_deref().and_then(only_char) else { continue };
        let standard = crate::encodings::NAMES.iter().filter(|(_, u)| *u == u32::from(c)).any(|(n, _)| names.contains(n.as_bytes()));
        if (standard || names.contains(format!("uni{:04X}", u32::from(c)).as_bytes()))
            && let Some(word) = bits.get_mut((code / 64) as usize)
        {
            *word |= 1 << (code % 64);
        }
    }
    Some(bits)
}

/// The font's embedded TrueType or OpenType program as stored (`/FontFile2`, or `/FontFile3` of
/// subtype `/OpenType`), at most 16 MiB; `None` for Type 1 and bare CFF programs.
pub fn embedded_program(doc: &Document, font: &Dict) -> Option<Vec<u8>> {
    let descendant = dict(doc, font.get(b"DescendantFonts").and_then(|o| doc.resolve(o).as_array().and_then(|a| a.first()).cloned()).as_ref());
    let descriptor = dict(doc, descendant.as_ref().unwrap_or(font).get(b"FontDescriptor"))?;
    for key in [b"FontFile2".as_slice(), b"FontFile3".as_slice()] {
        let Some(object) = descriptor.get(key) else { continue };
        let object = doc.resolve(object);
        let Object::Stream(stream) = object.as_ref() else { continue };
        let Ok(bytes) = stream.decoded_within(16 << 20) else { continue };
        if skrifa::FontRef::from_index(&bytes, 0).is_ok() {
            return Some(bytes);
        }
    }
    None
}

/// Replace an existing cmap directory entry with a bounded Unicode format-12 table.
/// Checked ranges prevent damaged sfnt offsets from indexing outside the source program.
fn append_editor_cmap(bytes: &mut Vec<u8>, mappings: &std::collections::BTreeMap<u32, u32>) -> Option<()> {
    if mappings.len() > 65536 {
        return None;
    }
    let count = u16::from_be_bytes(bytes.get(4..6)?.try_into().ok()?) as usize;
    if count > 256 {
        return None;
    }
    let mut entry = None;
    let mut head = None;
    for i in 0..count {
        let at = 12 + i * 16;
        let record = bytes.get(at..at + 16)?;
        if record.get(..4)? == b"cmap" {
            entry = Some(at);
        }
        if record.get(..4)? == b"head" {
            head = Some(u32::from_be_bytes(record.get(8..12)?.try_into().ok()?) as usize);
        }
    }
    let entry = entry?;
    let mut cmap = Vec::with_capacity(28 + mappings.len() * 12);
    cmap.extend_from_slice(&[0, 0, 0, 1, 0, 3, 0, 10, 0, 0, 0, 12, 0, 12, 0, 0]);
    cmap.extend_from_slice(&(16_u32 + u32::try_from(mappings.len()).ok()? * 12).to_be_bytes());
    cmap.extend_from_slice(&0_u32.to_be_bytes());
    cmap.extend_from_slice(&u32::try_from(mappings.len()).ok()?.to_be_bytes());
    for (&ch, &gid) in mappings {
        cmap.extend_from_slice(&ch.to_be_bytes());
        cmap.extend_from_slice(&ch.to_be_bytes());
        cmap.extend_from_slice(&gid.to_be_bytes());
    }
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    let offset = u32::try_from(bytes.len()).ok()?;
    let checksum = |data: &[u8]| {
        data.chunks(4).fold(0_u32, |sum, c| {
            let mut word = [0; 4];
            for (a, b) in word.iter_mut().zip(c) {
                *a = *b;
            }
            sum.wrapping_add(u32::from_be_bytes(word))
        })
    };
    bytes.get_mut(entry + 4..entry + 8)?.copy_from_slice(&checksum(&cmap).to_be_bytes());
    bytes.get_mut(entry + 8..entry + 12)?.copy_from_slice(&offset.to_be_bytes());
    bytes.get_mut(entry + 12..entry + 16)?.copy_from_slice(&u32::try_from(cmap.len()).ok()?.to_be_bytes());
    bytes.extend_from_slice(&cmap);
    if let Some(head) = head {
        bytes.get_mut(head.checked_add(8)?..head.checked_add(12)?)?.fill(0);
        let adjustment = 0xb1b0afba_u32.wrapping_sub(checksum(bytes));
        bytes.get_mut(head + 8..head + 12)?.copy_from_slice(&adjustment.to_be_bytes());
    }
    Some(())
}

fn descriptor_flags(doc: &Document, descriptor: &Dict) -> u32 {
    let value = descriptor.get(b"Flags").and_then(|v| doc.resolve(v).as_f64()).unwrap_or(0.0) as i64;
    u32::try_from(value).unwrap_or(0)
}

/// Most mappings a CMap may add, where each `bfchar` or array-form entry counts one and each sequential
/// range counts two (it covers at least two codes). So a CMap with at most this many codes is kept whole;
/// mappings past the budget are ignored, so a stream of them can't take minutes or gigabytes.
const MAX_CMAP_ENTRIES: usize = 1 << 20;
/// Most codespace or CID ranges kept from a CMap; Adobe's largest published CMaps have a few
/// thousand.
const MAX_CMAP_RANGES: usize = 1 << 16;

/// Code → Unicode of a font. Explicit mappings and sequential ranges are kept as declared, so a range
/// costs one record however many codes it covers; where two overlap, the one declared later wins.
#[derive(Clone, Debug, Default, PartialEq)]
struct Unicode {
    /// Simple fonts: the encoding table and `/Differences`, which ToUnicode overrides.
    encoding: HashMap<u32, String>,
    /// `bfchar` and array-form entries: the text of each code, with the declaration order of its last one.
    explicit: HashMap<u32, (u32, String)>,
    /// Sequential `bfrange` records, in declaration order.
    ranges: Vec<BfRange>,
    /// Which record covers each stretch of codes; see [`cover_index`].
    cover: Vec<(u64, Option<usize>)>,
    /// The latest-declared range covering each code below 65 536, as an index into `ranges` (`u32::MAX` for
    /// none); empty without ranges. See [`owners_below_64k`].
    low: Vec<u32>,
    /// One bit per code below 65 536 that has an explicit entry; empty without any. A miss then skips the
    /// hash lookup. See [`bit_set_below_64k`].
    explicit_low: Vec<u64>,
}

/// A sequential `bfrange`: code `lo + k` (up to `hi`) maps to `units` with its last unit moved on by `k`.
#[derive(Clone, Debug, PartialEq)]
struct BfRange {
    lo: u32,
    hi: u32,
    /// Declaration order, shared with the explicit entries.
    seq: u32,
    units: Box<[u16]>,
}

impl Unicode {
    /// Whether `code` may have an explicit entry; false is certain for codes below 65 536 without one.
    #[inline]
    fn may_be_explicit(&self, code: u32) -> bool {
        code >= 0x1_0000 || self.explicit_low.get(code as usize / 64).is_some_and(|w| (*w >> (code % 64)) & 1 == 1)
    }

    /// The latest-declared range that covers `code`.
    #[inline]
    fn covering(&self, code: u32) -> Option<&BfRange> {
        if code < 0x1_0000 {
            return self.ranges.get(*self.low.get(code as usize)? as usize);
        }
        let step = self.cover.partition_point(|&(start, _)| start <= u64::from(code));
        let &(_, record) = self.cover.get(step.checked_sub(1)?)?;
        self.ranges.get(record?)
    }

    /// The text of `code`: its explicit entry, unless a range declared after it covers the code;
    /// otherwise the covering range, otherwise the encoding.
    #[inline]
    fn text(&self, code: u32) -> Option<Cow<'_, str>> {
        let range = self.covering(code);
        let explicit = if self.may_be_explicit(code) { self.explicit.get(&code) } else { None };
        if let Some((seq, text)) = explicit
            && range.is_none_or(|r| r.seq < *seq)
        {
            return Some(Cow::Borrowed(text.as_str()));
        }
        match range {
            Some(r) => Some(Cow::Owned(r.text_at(code))),
            None => self.encoding.get(&code).map(|t| Cow::Borrowed(t.as_str())),
        }
    }
}

impl BfRange {
    /// The text of `code`, which lies in this range.
    fn text_at(&self, code: u32) -> String {
        // The offset is below 65 536 (the width limit in `parse_to_unicode`), so truncating it is exact.
        let offset = code.saturating_sub(self.lo) as u16;
        let last = self.units.len().saturating_sub(1);
        let units = self.units.iter().enumerate().map(|(i, &u)| if i == last { u.wrapping_add(offset) } else { u });
        char::decode_utf16(units).map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
    }

    /// The lowest code of this range whose own text is `c` and that `valid` accepts. Only a single
    /// unit (a BMP character, or U+FFFD through a surrogate unit) or a surrogate pair can decode to
    /// one character `c`; longer destinations always decode to several.
    fn first_code(&self, c: char, valid: impl Fn(u32) -> bool) -> Option<u32> {
        let width = self.hi.checked_sub(self.lo)?;
        match &*self.units {
            [base] if c == '\u{FFFD}' => {
                // The offsets whose unit is a surrogate or U+FFFD, in order; each decodes to U+FFFD.
                let mut cursor = 0u32;
                loop {
                    let unit = (u32::from(*base) + cursor) & 0xFFFF;
                    let offset = cursor.checked_add(match unit {
                        0..=0xD7FF => 0xD800 - unit,
                        0xD800..=0xDFFF | 0xFFFD => 0,
                        0xE000..=0xFFFC => 0xFFFD - unit,
                        _ => 0x1_0000 - unit + 0xD800,
                    })?;
                    if offset > width {
                        return None;
                    }
                    if let Some(code) = self.lo.checked_add(offset)
                        && valid(code)
                    {
                        return Some(code);
                    }
                    cursor = offset.checked_add(1)?;
                }
            }
            [base] => {
                let offset = u32::from(u16::try_from(u32::from(c)).ok()?.wrapping_sub(*base));
                let code = self.lo.checked_add(offset).filter(|_| offset <= width)?;
                valid(code).then_some(code)
            }
            [lead, last] => {
                let v = u32::from(c).checked_sub(0x1_0000)?;
                if u32::from(*lead) != 0xD800 + (v >> 10) {
                    return None;
                }
                let low = u16::try_from(0xDC00 + (v & 0x3FF)).ok()?;
                let offset = u32::from(low.wrapping_sub(*last));
                let code = self.lo.checked_add(offset).filter(|_| offset <= width)?;
                valid(code).then_some(code)
            }
            _ => None,
        }
    }
}

/// A token of a CMap stream (PostScript syntax, ISO 32000-2 §9.10.3).
#[derive(Debug, PartialEq)]
enum Tok<'a> {
    /// A `<…>` string; `None` when it isn't an even number of hex digits.
    Hex(Option<Vec<u8>>),
    Open,
    Close,
    /// An operator, number or name (with its `/`), a `(…)` string or a `<<`/`>>`.
    Word(&'a [u8]),
}

/// Splits a CMap into tokens without assuming whitespace between them (`<01><0041>` is two
/// strings), skipping `%` comments.
struct Lexer<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn at(&self, i: usize) -> Option<u8> {
        self.data.get(i).copied()
    }
}

fn is_cmap_space(b: u8) -> bool {
    matches!(b, 0 | b'\t' | b'\n' | 0x0c | b'\r' | b' ')
}

fn is_cmap_delimiter(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

impl<'a> Iterator for Lexer<'a> {
    type Item = Tok<'a>;

    fn next(&mut self) -> Option<Tok<'a>> {
        loop {
            let b = self.at(self.pos)?;
            if is_cmap_space(b) {
                self.pos += 1;
            } else if b == b'%' {
                while self.at(self.pos).is_some_and(|c| c != b'\n' && c != b'\r') {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
        let start = self.pos;
        let b = self.at(start)?;
        self.pos += 1;
        match b {
            b'[' => Some(Tok::Open),
            b']' => Some(Tok::Close),
            b'<' | b'>' if self.at(self.pos) == Some(b) => {
                self.pos += 1;
                Some(Tok::Word(self.data.get(start..self.pos)?))
            }
            b'<' => {
                let mut digits = Vec::new();
                let mut valid = true;
                loop {
                    match self.at(self.pos) {
                        // Unterminated: what's left is one bad string.
                        None => return Some(Tok::Hex(None)),
                        Some(b'>') => break,
                        Some(c) if is_cmap_space(c) => {}
                        Some(c) => match (c as char).to_digit(16) {
                            // A hex digit is below 16, so it fits a u8.
                            Some(d) => digits.push(d as u8),
                            None => valid = false,
                        },
                    }
                    self.pos += 1;
                }
                self.pos += 1;
                if !valid || digits.is_empty() || !digits.len().is_multiple_of(2) {
                    return Some(Tok::Hex(None));
                }
                // `chunks` never yields an empty slice, so `p[0]` exists.
                Some(Tok::Hex(Some(digits.chunks(2).map(|p| p[0] << 4 | p.get(1).copied().unwrap_or(0)).collect())))
            }
            b'(' => {
                // Literal strings nest and escape their parentheses; only skipping them matters.
                let mut depth = 1usize;
                while depth > 0 {
                    match self.at(self.pos) {
                        None => break,
                        Some(b'\\') => self.pos += 1,
                        Some(b'(') => depth += 1,
                        Some(b')') => depth -= 1,
                        _ => {}
                    }
                    self.pos += 1;
                }
                Some(Tok::Word(self.data.get(start..self.pos.min(self.data.len()))?))
            }
            _ => {
                // A name keeps its `/`; other delimiters (`)`, `>`, `{`, `}`) stand alone.
                if b == b'/' || !is_cmap_delimiter(b) {
                    while self.at(self.pos).is_some_and(|c| !is_cmap_space(c) && !is_cmap_delimiter(c)) {
                        self.pos += 1;
                    }
                }
                Some(Tok::Word(self.data.get(start..self.pos)?))
            }
        }
    }
}

fn be(b: &[u8]) -> u32 {
    b.iter().fold(0u32, |a, x| (a << 8) | u32::from(*x))
}

pub(crate) fn style_from_name(name: &str) -> (bool, bool) {
    let name = name.to_ascii_lowercase();
    let name = name.split_once('+').map_or(name.as_str(), |(_, n)| n);
    (
        ["bold", "black", "heavy", "semibold", "demi"].iter().any(|s| name.contains(s)),
        ["italic", "oblique", "slanted"].iter().any(|s| name.contains(s)),
    )
}

/// The next entry of a `begin… end…` section: `N` tokens, or `None` at its `end` operator or
/// the end of the stream.
fn entry<'a, const N: usize>(toks: &mut Lexer<'a>, end: &[u8]) -> Option<[Tok<'a>; N]> {
    let mut out = Vec::with_capacity(N);
    for _ in 0..N {
        match toks.next()? {
            Tok::Word(w) if w == end => return None,
            t => out.push(t),
        }
    }
    out.try_into().ok()
}

fn number(t: &Tok) -> Option<u32> {
    match t {
        Tok::Word(w) => std::str::from_utf8(w).ok()?.parse().ok(),
        _ => None,
    }
}

/// Most `/W2` entries read (a range counts once).
const MAX_W2: usize = 65_536;

/// Vertical metrics by CID and by CID range, (advance, origin x, origin y) in glyph units.
type W2 = (HashMap<u32, (f64, f64, f64)>, Vec<(u32, u32, (f64, f64, f64))>);

/// A CID font's `/W2` (ISO 32000-2 §9.7.4.3): `c [w1y v1x v1y …]` and `c1 c2 w1y v1x v1y`.
fn read_w2(doc: &Document, w: &[Object]) -> W2 {
    let (mut singles, mut ranges) = (HashMap::new(), Vec::new());
    let num = |o: Option<&Object>| o.and_then(|o| doc.resolve(o).as_f64()).filter(|v| v.is_finite());
    let cid = |v: f64| (v >= 0.0 && v <= f64::from(u32::MAX)).then_some(v as u32);
    let mut i = 0usize;
    while i < w.len() && singles.len() + ranges.len() < MAX_W2 {
        let Some(c0) = num(w.get(i)).and_then(cid) else { break };
        match w.get(i + 1).map(|o| doc.resolve(o)) {
            Some(a) if a.as_array().is_some() => {
                let list: Vec<f64> = a.as_array().into_iter().flatten().filter_map(|x| doc.resolve(x).as_f64()).collect();
                for (k, [a, b, c]) in list.as_chunks::<3>().0.iter().enumerate().take(MAX_W2) {
                    if let Ok(k) = u32::try_from(k) {
                        singles.insert(c0.saturating_add(k), (*a, *b, *c));
                    }
                }
                i += 2;
            }
            Some(_) => {
                let (Some(c1), Some(a), Some(b), Some(c)) =
                    (num(w.get(i + 1)).and_then(cid), num(w.get(i + 2)), num(w.get(i + 3)), num(w.get(i + 4)))
                else {
                    break;
                };
                ranges.push((c0, c1, (a, b, c)));
                i += 5;
            }
            None => break,
        }
    }
    (singles, ranges)
}

/// Whether a composite font's `/Encoding` writes vertically: a predefined CMap whose name ends in
/// `-V` (`Identity-V`), an embedded one with `/WMode 1` (in its dictionary or its program), or one
/// that uses such a CMap. A few levels of `/UseCMap` at most.
fn vertical_cmap(doc: &Document, encoding: &Object) -> bool {
    let mut next = Some(encoding.clone());
    for _ in 0..8 {
        let Some(o) = next.take() else { return false };
        match &*doc.resolve(&o) {
            Object::Name(n) => return n.ends_with(b"-V"),
            Object::Stream(s) => {
                if let Some(mode) = s.dict.get(b"WMode").and_then(|m| doc.resolve(m).as_int()) {
                    return mode == 1;
                }
                if let Ok(data) = s.decoded_within(8 * 1024 * 1024) {
                    let mut after_wmode = false;
                    for t in Lexer::new(&data) {
                        if let Tok::Word(w) = t {
                            if after_wmode {
                                return w == b"1";
                            }
                            after_wmode = w == b"/WMode";
                        }
                    }
                }
                next = s.dict.get(b"UseCMap").cloned();
            }
            _ => return false,
        }
    }
    false
}

/// Codespace ranges and CID mappings from an embedded CMap stream, at most
/// [`MAX_CMAP_RANGES`] of each (every glyph searches them).
#[allow(clippy::type_complexity)]
fn parse_cmap(data: &[u8]) -> (Vec<(usize, Vec<u8>, Vec<u8>)>, Vec<(u32, u32, u32)>) {
    let (mut spaces, mut cids) = (Vec::new(), Vec::new());
    let mut toks = Lexer::new(data);
    while let Some(t) = toks.next() {
        match t {
            Tok::Word(b"begincodespacerange") => {
                while let Some([lo, hi]) = entry(&mut toks, b"endcodespacerange") {
                    if let (Tok::Hex(Some(lo)), Tok::Hex(Some(hi))) = (lo, hi)
                        && lo.len() == hi.len()
                        && spaces.len() < MAX_CMAP_RANGES
                    {
                        spaces.push((lo.len(), lo, hi));
                    }
                }
            }
            Tok::Word(b"begincidrange") => {
                while let Some([lo, hi, c]) = entry(&mut toks, b"endcidrange") {
                    if let (Tok::Hex(Some(lo)), Tok::Hex(Some(hi)), Some(c)) = (&lo, &hi, number(&c))
                        && cids.len() < MAX_CMAP_RANGES
                    {
                        cids.push((be(lo), be(hi), c));
                    }
                }
            }
            Tok::Word(b"begincidchar") => {
                while let Some([code, c]) = entry(&mut toks, b"endcidchar") {
                    if let (Tok::Hex(Some(code)), Some(c)) = (&code, number(&c))
                        && cids.len() < MAX_CMAP_RANGES
                    {
                        cids.push((be(code), be(code), c));
                    }
                }
            }
            _ => {}
        }
    }
    spaces.sort_by_key(|s| s.0);
    (spaces, cids)
}

impl Metrics {
    /// Metrics for text without a usable font (Helvetica-like).
    pub fn fallback() -> Self {
        Metrics {
            codes: Codes::One,
            first: 0,
            widths: Vec::new(),
            cid_widths: HashMap::new(),
            cid_ranges: Vec::new(),
            cid_map: Vec::new(),
            default: 500.0,
            std14: Some(Std14::Helvetica),
            std_widths: Vec::new(),
            scale: 0.001,
            ascent: 0.9,
            descent: -0.25,
            composite: false,
            unicode: Unicode { encoding: (32..127u8).map(|c| (u32::from(c), char::from(c).to_string())).collect(), ..Unicode::default() },
            base_font: "Helvetica".into(),
            subset: false,
            bold: false,
            italic: false,
            flags: 0,
            weight: 400.0,
            italic_angle: 0.0,
            stem_v: 0.0,
            program: None,
            code_len: 1,
            explicit_reverse: (32..127u8).map(|c| (char::from(c), u32::from(c))).collect(),
            vertical: false,
            dw2: (880.0, -1000.0),
            w2: HashMap::new(),
            w2_ranges: Vec::new(),
            program_codes: None,
            learned: HashMap::new(),
        }
    }

    /// The metrics of the font dictionary `font` of `doc`.
    pub fn from_dict(doc: &Document, font: &Dict) -> Self {
        Self::shared(doc, font).as_ref().clone()
    }

    /// [`Metrics::from_dict`], shared: reading a font (its widths, its code to Unicode map, which
    /// codes its program has) is the same work every time a page's text is looked at, so the
    /// metrics are kept (on this thread) with the objects they were read from, and given again
    /// while the document still has those objects. Editing the font, or what it refers to, reads
    /// it afresh.
    pub fn shared(doc: &Document, font: &Dict) -> Rc<Metrics> {
        let hash = dict_hash(font);
        let kept = SHARED.with(|k| k.try_borrow_mut().ok().and_then(|mut k| k.lookup_with(doc, |(h, d)| *h == hash && d == font)));
        if let Some(m) = kept {
            return m;
        }
        let (m, deps) = pdfcraft_cos::track(doc, || Rc::new(Self::read(doc, font)));
        SHARED.with(|k| {
            if let Ok(mut k) = k.try_borrow_mut() {
                k.insert((hash, font.clone()), deps, m.clone());
            }
        });
        m
    }

    /// Lets go of the metrics kept on this thread by [`Metrics::shared`] (which hold the font
    /// programs they were read from, and so the files those are views of).
    pub fn release_shared() {
        SHARED.with(|k| {
            if let Ok(mut k) = k.try_borrow_mut() {
                *k = DepCache::new(SHARED_CAPACITY);
            }
        });
    }

    /// Remembers that the page draws `c` with `bytes` (codes in drawing order) in this font, where
    /// the font's own mapping says nothing about it; the first sighting stays.
    pub fn learn(&mut self, c: char, bytes: Vec<u8>) {
        if !bytes.is_empty() && self.learned.len() < 4096 {
            self.learned.entry(c).or_insert(bytes);
        }
    }

    /// The codes the page was seen drawing `c` with ([`Metrics::learn`]).
    pub fn learned(&self, c: char) -> Option<&[u8]> {
        self.learned.get(&c).map(Vec::as_slice)
    }

    /// The thickness of the embedded program's strokes in em ([`crate::weight::program_stroke`]),
    /// when the font embeds a program that shows it: a look-alike standing in for the font takes
    /// the weight with strokes as thick. Measured on first asking (once per program).
    pub fn stroke(&self) -> Option<f64> {
        self.program.as_ref().and_then(program_stroke)
    }

    /// How many fonts this thread has read from their dictionaries (not found already read by
    /// [`Metrics::shared`]): for tests and measurements.
    pub fn reads_on_this_thread() -> u64 {
        READS.with(std::cell::Cell::get)
    }

    fn read(doc: &Document, font: &Dict) -> Self {
        READS.with(|r| r.set(r.get().wrapping_add(1)));
        let mut m = Self::read_metrics(doc, font);
        let base = font
            .name(b"BaseFont")
            .map(|name| String::from_utf8_lossy(name).into_owned())
            .or_else(|| {
                (font.name(b"Subtype") == Some(b"Type3"))
                    .then(|| dict(doc, font.get(b"FontDescriptor")))
                    .flatten()
                    .and_then(|d| d.name(b"FontName").map(|name| String::from_utf8_lossy(name).into_owned()))
            })
            .unwrap_or_default();
        m.subset = base.len() > 7 && base.as_bytes()[6] == b'+' && base[..6].bytes().all(|b| b.is_ascii_uppercase());
        // The weight: the name's, else the embedded program's, else the descriptor's
        // (crate::weight); bold from 600.
        let named = crate::weight::named_style(&base);
        m.weight = crate::weight::resolve(&base, m.weight, m.stem_v, m.flags, || program_weight(doc, font));
        m.bold = m.weight >= 600.0;
        m.italic |= named.italic;
        m.program = program_ref(doc, font);
        if m.italic && m.italic_angle.abs() <= 0.1 {
            m.italic_angle = -12.0;
        }
        m.base_font = base;
        m.code_len = match &m.codes {
            Codes::One => 1,
            Codes::Two => 2,
            Codes::Ranges(r) => r.last().map_or(2, |x| x.0),
        };
        m.unicode = unicode_map(doc, font, m.composite);
        if m.subset && !m.composite {
            m.program_codes = program_codes(doc, font, &m);
        }
        let mut reverse = HashMap::new();
        for (&code, text) in m.unicode.explicit.iter().map(|(c, (_, t))| (c, t)).chain(m.unicode.encoding.iter()) {
            if let Some(ch) = only_char(text)
                && m.shows(code, ch)
            {
                keep(&mut reverse, ch, code);
            }
        }
        m.explicit_reverse = reverse;
        m
    }

    fn read_metrics(doc: &Document, font: &Dict) -> Self {
        let mut m = Metrics::fallback();
        m.std14 = None;
        let subtype = font.name(b"Subtype").unwrap_or(b"Type1").to_vec();
        let descriptor;
        if subtype == b"Type0" {
            m.composite = true;
            m.default = 1000.0;
            m.codes = Codes::Two;
            if let Some(e) = font.get(b"Encoding").map(|e| doc.resolve(e))
                && let Object::Stream(s) = &*e
                && let Ok(data) = s.decoded()
            {
                let (spaces, cids) = parse_cmap(&data);
                if !spaces.is_empty() {
                    m.codes = Codes::Ranges(spaces);
                }
                m.cid_map = cids;
            }
            m.vertical = font.get(b"Encoding").is_some_and(|e| vertical_cmap(doc, e));
            let desc = font
                .get(b"DescendantFonts")
                .map(|d| doc.resolve(d))
                .and_then(|a| a.as_array().and_then(|a| a.first().cloned()))
                .and_then(|d| doc.resolve(&d).as_dict().cloned())
                .unwrap_or_default();
            if let Some(dw) = desc.get(b"DW").and_then(|d| doc.resolve(d).as_f64()) {
                m.default = dw;
            }
            if let Some(w) = desc.get(b"W").map(|w| doc.resolve(w)).and_then(|w| w.as_array().cloned()) {
                let mut i = 0;
                while i < w.len() {
                    let Some(c0) = doc.resolve(&w[i]).as_f64().map(|v| v as u32) else { break };
                    match w.get(i + 1).map(|o| doc.resolve(o)) {
                        Some(a) if a.as_array().is_some() => {
                            for (k, x) in a.as_array().into_iter().flatten().enumerate() {
                                if let Some(v) = doc.resolve(x).as_f64() {
                                    m.cid_widths.insert(c0 + k as u32, v);
                                }
                            }
                            i += 2;
                        }
                        Some(c1) => {
                            if let (Some(c1), Some(v)) = (c1.as_f64(), w.get(i + 2).and_then(|x| doc.resolve(x).as_f64())) {
                                m.cid_ranges.push((c0, c1 as u32, v));
                            }
                            i += 3;
                        }
                        None => break,
                    }
                }
            }
            if let Ok([vy, w1]) = <[f64; 2]>::try_from(nums(doc, desc.get(b"DW2")))
                && vy.is_finite()
                && w1.is_finite()
            {
                m.dw2 = (vy, w1);
            }
            if let Some(w) = desc.get(b"W2").map(|w| doc.resolve(w)).and_then(|w| w.as_array().cloned()) {
                (m.w2, m.w2_ranges) = read_w2(doc, &w);
            }
            descriptor = dict(doc, desc.get(b"FontDescriptor"));
        } else {
            m.first = font.get(b"FirstChar").and_then(|f| doc.resolve(f).as_f64()).unwrap_or(0.0).max(0.0) as u32;
            m.widths = nums(doc, font.get(b"Widths"));
            descriptor = dict(doc, font.get(b"FontDescriptor"));
            m.default = descriptor.as_ref().and_then(|d| d.get(b"MissingWidth")).and_then(|w| doc.resolve(w).as_f64()).unwrap_or(0.0);
            if subtype == b"Type3" {
                let fm = nums(doc, font.get(b"FontMatrix"));
                if fm.len() == 6 {
                    m.scale = fm[0];
                    let bbox = nums(doc, font.get(b"FontBBox"));
                    if bbox.len() == 4 && fm[3] != 0.0 {
                        m.ascent = (bbox[3] * fm[3]).max(0.5);
                        m.descent = (bbox[1] * fm[3]).min(-0.1);
                    }
                }
            } else if m.widths.is_empty() {
                let base = String::from_utf8_lossy(font.name(b"BaseFont").unwrap_or(b"")).to_ascii_lowercase();
                m.std14 = Some(if base.contains("courier") {
                    Std14::Courier
                } else if base.contains("times") {
                    Std14::Times
                } else if base.contains("symbol") || base.contains("dingbats") {
                    Std14::Symbolic
                } else {
                    Std14::Helvetica
                });
                m.std_widths = standard_widths(doc, font);
            }
        }
        if let Some(d) = descriptor {
            let flags = descriptor_flags(doc, &d);
            let angle = d.get(b"ItalicAngle").and_then(|v| doc.resolve(v).as_f64()).unwrap_or(0.0);
            let weight = d.get(b"FontWeight").and_then(|v| doc.resolve(v).as_f64()).unwrap_or(0.0);
            // The weight is settled in `from_dict`, where the name is known (crate::weight).
            let stem_v = d.get(b"StemV").and_then(|v| doc.resolve(v).as_f64()).unwrap_or(0.0);
            m.italic |= flags & 64 != 0 || angle.abs() > 0.1;
            m.flags = flags;
            m.italic_angle = if angle.is_finite() { angle } else { 0.0 };
            m.weight = if weight.is_finite() { weight.max(0.0) } else { 0.0 };
            m.stem_v = if stem_v.is_finite() { stem_v } else { 0.0 };
            // Type 3 descriptors may omit these metrics; the glyph-space FontBBox still applies.
            let ascent = d.get(b"Ascent").and_then(|v| doc.resolve(v).as_f64());
            let descent = d.get(b"Descent").and_then(|v| doc.resolve(v).as_f64());
            // Fonts often claim 0; never shrink the glyph box below a sensible minimum.
            if ascent.is_some() || subtype != b"Type3" {
                let a = ascent.unwrap_or(0.0) / 1000.0;
                m.ascent = if a > 0.3 { a.min(1.5) } else { 0.9 };
            }
            if descent.is_some() || subtype != b"Type3" {
                let de = descent.unwrap_or(0.0) / 1000.0;
                m.descent = if de < -0.05 { de.max(-0.6) } else { -0.25 };
            }
        }
        m
    }

    /// Split a string into `(code, byte length)`.
    pub fn codes(&self, s: &[u8]) -> Vec<(u32, usize)> {
        let mut out = Vec::with_capacity(s.len());
        let mut i = 0;
        while i < s.len() {
            let len = match &self.codes {
                Codes::One => 1,
                Codes::Two => 2,
                Codes::Ranges(r) => r
                    .iter()
                    .find(|(len, lo, hi)| s.get(i..i + len).is_some_and(|b| b.iter().zip(lo.iter().zip(hi)).all(|(x, (l, h))| x >= l && x <= h)))
                    .map_or(r.first().map_or(1, |x| x.0), |x| x.0),
            };
            let len = len.min(s.len() - i).max(1);
            out.push((be(&s[i..i + len]), len));
            i += len;
        }
        out
    }

    /// The CID of `code` in a composite font (the code itself in a simple font, or with an
    /// identity CMap).
    pub fn cid_of(&self, code: u32) -> u32 {
        self.cid(code)
    }

    fn cid(&self, code: u32) -> u32 {
        if self.cid_map.is_empty() {
            return code;
        }
        self.cid_map.iter().find(|(lo, hi, _)| code >= *lo && code <= *hi).map_or(0, |(lo, _, c)| c.saturating_add(code - lo))
    }

    /// The advance of `code` in text space per unit of font size.
    pub fn width(&self, code: u32) -> f64 {
        if self.composite {
            let cid = self.cid(code);
            let w = self.cid_widths.get(&cid).copied().or_else(|| self.cid_ranges.iter().find(|(a, b, _)| cid >= *a && cid <= *b).map(|r| r.2));
            return w.unwrap_or(self.default) * self.scale;
        }
        if let Some(w) = code.checked_sub(self.first).and_then(|i| self.widths.get(i as usize)) {
            return w * self.scale;
        }
        if let Some(w) = usize::try_from(code).ok().and_then(|c| self.std_widths.get(c)).copied().flatten() {
            return w;
        }
        match &self.std14 {
            Some(Std14::Courier) => 0.6,
            Some(Std14::Symbolic) => 0.75,
            Some(f) => {
                let c = char::from_u32(code).filter(|c| !c.is_control()).unwrap_or('n');
                let w = crate::helvetica_width(&c.to_string(), 1.0);
                if *f == Std14::Times { w * 0.92 } else { w }
            }
            None => self.default * self.scale,
        }
    }

    /// The advance of `code` in em when the font itself defines one: a positive `/Widths` or `/W`
    /// entry. Codes past the table, or with width 0, are undefined.
    fn defined_width(&self, code: u32) -> Option<f64> {
        let w = if self.composite {
            let cid = self.cid(code);
            self.cid_widths.get(&cid).copied().or_else(|| self.cid_ranges.iter().find(|(a, b, _)| cid >= *a && cid <= *b).map(|r| r.2))?
        } else {
            *code.checked_sub(self.first).and_then(|i| self.widths.get(i as usize))?
        };
        (w.is_finite() && w > 0.0).then_some(w * self.scale)
    }

    /// The characters this font maps from a code with a defined width, with that advance in em
    /// (at most 4096). What a look-alike's advances are fitted to ([`crate::faces::Fitter`]).
    pub fn advance_samples(&self) -> Vec<(char, f64)> {
        let mut out: Vec<(char, f64)> = Vec::new();
        let codes =
            self.unicode.encoding.iter().map(|(c, t)| (*c, t.as_str())).chain(self.unicode.explicit.iter().map(|(c, (_, t))| (*c, t.as_str())));
        for (code, text) in codes {
            if out.len() >= 4096 {
                break;
            }
            if let (Some(c), Some(w)) = (only_char(text), self.defined_width(code))
                && !out.iter().any(|(o, _)| *o == c)
            {
                out.push((c, w));
            }
        }
        out
    }

    /// The `/W2` entry of `code`'s CID, if any: (advance, origin x, origin y) in glyph units.
    fn w2_of(&self, code: u32) -> Option<(f64, f64, f64)> {
        let cid = self.cid(code);
        self.w2.get(&cid).copied().or_else(|| self.w2_ranges.iter().find(|(a, b, _)| cid >= *a && cid <= *b).map(|r| r.2))
    }

    /// A vertical font's advance of `code` down the page, in text space per unit of font size
    /// (positive: `-w1y` of `/W2`, else of `/DW2`, ISO 32000-2 §9.7.4.3).
    pub fn vertical_advance(&self, code: u32) -> f64 {
        -self.w2_of(code).map_or(self.dw2.1, |v| v.0) * self.scale
    }

    /// A vertical font's position vector of `code` (text space per unit of font size): where the
    /// glyph's horizontal origin is from the vertical origin the text position marks, as `(x, y)`
    /// (`-v`; by default half the glyph's width to the left and `/DW2`'s y below).
    pub fn vertical_offset(&self, code: u32) -> (f64, f64) {
        match self.w2_of(code) {
            Some((_, vx, vy)) => (-vx * self.scale, -vy * self.scale),
            None => (-self.width(code) / 2.0, -self.dw2.0 * self.scale),
        }
    }

    /// Word spacing applies to the single-byte code 32 (§9.3.3).
    pub fn is_space(&self, code: u32, len: usize) -> bool {
        code == 32 && len == 1
    }
}

impl Metrics {
    /// The text a string shows (codes without a known meaning are left out).
    pub fn decode(&self, s: &[u8]) -> String {
        self.codes(s).into_iter().filter_map(|(c, _)| self.text_of(c)).collect()
    }

    /// The Unicode text of one code, if known.
    #[inline]
    pub fn text_of(&self, code: u32) -> Option<Cow<'_, str>> {
        self.unicode.text(code)
    }

    /// Whether the font has a glyph for `code` (subset fonts lack the glyphs they don't use).
    fn has_glyph(&self, code: u32) -> bool {
        if self.composite {
            let cid = self.cid(code);
            return self.cid_widths.contains_key(&cid) || self.cid_ranges.iter().any(|(a, b, _)| cid >= *a && cid <= *b) || !self.subset;
        }
        let listed = match code.checked_sub(self.first).and_then(|i| self.widths.get(i as usize)) {
            Some(w) => *w > 0.0 || code == 32,
            None => self.widths.is_empty() && !self.subset,
        };
        // A subset's ToUnicode maps the codes its producer used: a code it leaves out has no
        // glyph in the program as a rule, and new text in it would not read back either.
        let mapped = !self.subset || (self.unicode.explicit.is_empty() && self.unicode.ranges.is_empty()) || {
            self.unicode.covering(code).is_some() || (self.unicode.may_be_explicit(code) && self.unicode.explicit.contains_key(&code))
        };
        let in_program = self.program_codes.is_none_or(|bits| code < 256 && bits[(code / 64) as usize] >> (code % 64) & 1 == 1);
        listed && mapped && in_program
    }

    /// Whether `code` shows exactly `c` and has a glyph for it. A CID font's explicit ToUnicode
    /// entry counts as one: writers map the codes they used, and leave glyphs of the default
    /// width (every ideograph, often) out of `/W`.
    /// So does a short `bfrange` of a CID subset (Chrome maps runs of consecutive used glyphs with
    /// one, and leaves those of the default width out of `/W`).
    fn shows(&self, code: u32, c: char) -> bool {
        self.unicode.text(code).is_some_and(|t| t.chars().eq(std::iter::once(c)))
            && (self.has_glyph(code)
                || self.composite && self.unicode.explicit.contains_key(&code)
                || self.composite && self.subset && self.unicode.ranges.iter().any(|r| r.lo <= code && code <= r.hi && r.hi - r.lo < 256))
    }

    /// The codes whose text is two to four letters (ligatures a producer drew as one glyph, as
    /// Chrome and Word do for "fi", "ff" and "ffl"), with their text, longest first; at most 512.
    pub fn ligatures(&self) -> Vec<(String, Vec<u8>)> {
        let mut out: Vec<(String, Vec<u8>)> = self
            .unicode
            .explicit
            .iter()
            .filter(|(code, (_, t))| {
                let n = t.chars().count();
                (2..=4).contains(&n) && t.chars().all(char::is_alphabetic) && (self.has_glyph(**code) || self.composite)
            })
            .map(|(code, (_, t))| (t.clone(), self.code_bytes(*code)))
            .take(512)
            .collect();
        out.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()).then_with(|| a.cmp(b)));
        out
    }

    /// The bytes that show `text` in this font, or `None` if some character has no code or
    /// no glyph in it (the caller then substitutes another font).
    pub fn encode(&self, text: &str) -> Option<Vec<u8>> {
        // The lowest code showing each wanted character. Explicit entries and the encoding are
        // checked one by one; each range is asked for the wanted characters it can show.
        let wanted: HashSet<char> = text.chars().collect();
        let mut reverse: HashMap<char, u32> = HashMap::new();
        for &ch in &wanted {
            if let Some(&code) = self.explicit_reverse.get(&ch) {
                keep(&mut reverse, ch, code);
            }
        }
        for range in &self.unicode.ranges {
            for &c in &wanted {
                if let Some(code) = range.first_code(c, |m| self.shows(m, c)) {
                    keep(&mut reverse, c, code);
                }
            }
        }
        let mut out = Vec::with_capacity(text.len() * self.code_len);
        for ch in text.chars() {
            let code = *reverse.get(&ch)?;
            out.extend_from_slice(&self.code_bytes(code));
        }
        Some(out)
    }

    /// The bytes of `code` in a string: as long as the codespace range holding it says (an
    /// embedded CMap may mix lengths, as UTF-8 CMaps do), else the font's code length.
    fn code_bytes(&self, code: u32) -> Vec<u8> {
        let be = code.to_be_bytes();
        if let Codes::Ranges(ranges) = &self.codes {
            for (len, lo, hi) in ranges {
                let Some(bytes) = (*len <= 4).then(|| be.get(4 - len..)).flatten() else { continue };
                if (*len == 4 || code >> (8 * len) == 0)
                    && bytes.len() == lo.len()
                    && bytes.iter().zip(lo.iter().zip(hi)).all(|(b, (l, h))| b >= l && b <= h)
                {
                    return bytes.to_vec();
                }
            }
        }
        be.get(4 - self.code_len.clamp(1, 4)..).unwrap_or_default().to_vec()
    }
}

/// The UTF-16 code units of CMap hex bytes.
fn code_units(b: &[u8]) -> Vec<u16> {
    b.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect()
}

/// UTF-16BE (with surrogates) from CMap hex bytes.
fn utf16(b: &[u8]) -> String {
    String::from_utf16_lossy(&code_units(b))
}

/// The character `s` is made of, if it is exactly one.
fn only_char(s: &str) -> Option<char> {
    let mut chars = s.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// Keeps the lowest code found for `c`.
fn keep(reverse: &mut HashMap<char, u32>, c: char, code: u32) {
    reverse.entry(c).and_modify(|r| *r = (*r).min(code)).or_insert(code);
}

/// Spends `cost` of the budget; `false` when less is left.
fn spend(budget: &mut usize, cost: usize) -> bool {
    let Some(left) = budget.checked_sub(cost) else { return false };
    *budget = left;
    true
}

/// Adds an explicit mapping; `false` once the budget is spent.
fn add_explicit(out: &mut Unicode, budget: &mut usize, seq: &mut u32, code: u32, text: String) -> bool {
    if !spend(budget, 1) {
        return false;
    }
    *seq = seq.saturating_add(1);
    out.explicit.insert(code, (*seq, text));
    true
}

/// Adds a sequential range, which covers at least two codes and so costs two; `false` once the budget is spent.
fn add_range(out: &mut Unicode, budget: &mut usize, seq: &mut u32, lo: u32, hi: u32, units: Box<[u16]>) -> bool {
    if !spend(budget, 2) {
        return false;
    }
    *seq = seq.saturating_add(1);
    out.ranges.push(BfRange { lo, hi, seq: *seq, units });
    true
}

/// For each stretch of codes, from its first code on, the latest-declared range covering it (`None`
/// where no range does), sorted by code; a lookup is one binary search over it.
fn cover_index(ranges: &[BfRange]) -> Vec<(u64, Option<usize>)> {
    // Openings (first code, record) and closings (one past the last code), each in code order. The cover
    // can only change at one of their codes, so the sweep visits those codes in order.
    let mut opens: Vec<(u32, u32)> = ranges.iter().enumerate().map(|(i, r)| (r.lo, i as u32)).collect();
    opens.sort_unstable();
    let mut closes: Vec<u64> = ranges.iter().map(|r| u64::from(r.hi) + 1).collect();
    closes.sort_unstable();
    // Records that have opened and not yet closed; the top is the latest declared one.
    let mut open: BinaryHeap<u32> = BinaryHeap::new();
    let mut cover: Vec<(u64, Option<usize>)> = Vec::new();
    let (mut next_open, mut next_close) = (0, 0);
    loop {
        let p = match (opens.get(next_open), closes.get(next_close)) {
            (Some(&(lo, _)), Some(&end)) => u64::from(lo).min(end),
            (Some(&(lo, _)), None) => u64::from(lo),
            (None, Some(&end)) => end,
            (None, None) => break,
        };
        while let Some(&(lo, record)) = opens.get(next_open)
            && u64::from(lo) <= p
        {
            open.push(record);
            next_open += 1;
        }
        while closes.get(next_close).is_some_and(|&end| end <= p) {
            next_close += 1;
        }
        while open.peek().is_some_and(|&top| ranges.get(top as usize).is_none_or(|r| u64::from(r.hi) < p)) {
            open.pop();
        }
        let winner = open.peek().map(|&top| top as usize);
        if cover.last().map(|&(_, w)| w) != Some(winner) {
            cover.push((p, winner));
        }
    }
    cover
}

/// One bit for each code below 65 536 in `codes`; empty when there is none.
/// Sized to the highest such code, so a font with a few low codes costs a few words, not 8 KB.
fn bit_set_below_64k(codes: impl Iterator<Item = u32>) -> Vec<u64> {
    let low: Vec<u32> = codes.filter(|&code| code < 0x1_0000).collect();
    let Some(&max) = low.iter().max() else { return Vec::new() };
    let mut bits = vec![0u64; max as usize / 64 + 1];
    for code in low {
        if let Some(word) = bits.get_mut(code as usize / 64) {
            *word |= 1u64 << (code % 64);
        }
    }
    bits
}

/// The latest-declared range covering each code below 65 536, read off the stretches of `cover`; empty
/// when no range covers such a code. The stretches are disjoint, so this takes at most 65 536 steps
/// however many ranges there are.
///
/// The table ends with the last covered code: a code past it has no covering range, and a font whose
/// ranges cover a few low codes costs that many entries, not a fixed 256 KB.
fn owners_below_64k(cover: &[(u64, Option<usize>)]) -> Vec<u32> {
    let stretch_end = |i: usize| cover.get(i + 1).map_or(0x1_0000, |&(next, _)| next.min(0x1_0000));
    let len = cover
        .iter()
        .enumerate()
        .filter(|&(_, &(start, winner))| winner.is_some() && start < 0x1_0000)
        .map(|(i, _)| stretch_end(i))
        .max()
        .unwrap_or(0);
    let mut owner = vec![u32::MAX; usize::try_from(len).unwrap_or(0)];
    for (i, &(start, winner)) in cover.iter().enumerate() {
        let Some(record) = winner else { continue };
        // Record indices are below MAX_CMAP_ENTRIES, which fits in a u32.
        let record = record as u32;
        for code in start..stretch_end(i) {
            if let Some(slot) = owner.get_mut(code as usize) {
                *slot = record;
            }
        }
    }
    owner
}

/// `bfchar`/`bfrange` entries of a ToUnicode CMap, at most [`MAX_CMAP_ENTRIES`] mappings of them.
fn parse_to_unicode(data: &[u8], out: &mut Unicode) {
    parse_to_unicode_within(data, out, MAX_CMAP_ENTRIES);
}

/// [`parse_to_unicode`] with `budget` explicit entries, so tests can use a small one.
fn parse_to_unicode_within(data: &[u8], out: &mut Unicode, mut budget: usize) {
    let mut seq = 0u32;
    let mut toks = Lexer::new(data);
    'scan: while let Some(t) = toks.next() {
        match t {
            Tok::Word(b"beginbfchar") => {
                while let Some([c, u]) = entry(&mut toks, b"endbfchar") {
                    if let (Tok::Hex(Some(c)), Tok::Hex(Some(u))) = (c, u) {
                        let added = add_explicit(out, &mut budget, &mut seq, be(&c), utf16(&u));
                        if !added {
                            break 'scan;
                        }
                    }
                }
            }
            Tok::Word(b"beginbfrange") => {
                while let Some([lo, hi, dst]) = entry(&mut toks, b"endbfrange") {
                    let (Tok::Hex(Some(lo)), Tok::Hex(Some(hi))) = (lo, hi) else { break };
                    let (lo, hi) = (be(&lo), be(&hi));
                    match dst {
                        // One destination per code, from `lo` up to `hi`.
                        Tok::Open => {
                            let mut code = (hi >= lo).then_some(lo);
                            for t in toks.by_ref() {
                                let Some(c) = code else {
                                    if t == Tok::Close {
                                        break;
                                    }
                                    continue;
                                };
                                match t {
                                    Tok::Close => break,
                                    Tok::Hex(Some(u)) => {
                                        let added = add_explicit(out, &mut budget, &mut seq, c, utf16(&u));
                                        if !added {
                                            break 'scan;
                                        }
                                    }
                                    // A bad entry still stands for its code.
                                    _ => {}
                                }
                                code = c.checked_add(1).filter(|c| *c <= hi);
                            }
                        }
                        Tok::Hex(Some(u)) if hi >= lo && hi - lo < 65536 => {
                            let added = if lo == hi {
                                add_explicit(out, &mut budget, &mut seq, lo, utf16(&u))
                            } else {
                                add_range(out, &mut budget, &mut seq, lo, hi, code_units(&u).into_boxed_slice())
                            };
                            if !added {
                                break 'scan;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out.cover = cover_index(&out.ranges);
    out.low = owners_below_64k(&out.cover);
    out.explicit_low = bit_set_below_64k(out.explicit.keys().copied());
}

/// A glyph name's Unicode (Annex D names, `uniXXXX`, `uXXXX[XX]`, single letters).
pub fn glyph_unicode(name: &str) -> Option<char> {
    if let Ok(i) = crate::encodings::NAMES.binary_search_by(|(n, _)| (*n).cmp(name)) {
        return char::from_u32(crate::encodings::NAMES[i].1);
    }
    let hex = name.strip_prefix("uni").filter(|h| h.len() == 4).or_else(|| name.strip_prefix('u').filter(|h| (4..=6).contains(&h.len())))?;
    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
}

/// The standard font a `/BaseFont` stands for: the font it names, or for another name (a font
/// the PDF didn't embed and gave no widths), the standard font of its kind and style.
pub fn standard_font(base_font: &str) -> Option<hayro_interpret::font::StandardFont> {
    use hayro_interpret::font::StandardFont as S;
    let name = base_font.rsplit('+').next().unwrap_or(base_font);
    if let Some(f) = S::from_postscript_name(name) {
        return Some(f);
    }
    let lower = name.to_ascii_lowercase();
    let (bold, italic) = style_from_name(name);
    let bold = bold || lower.contains("bold") || lower.contains("demi");
    let italic = italic || lower.contains("italic") || lower.contains("oblique");
    Some(if lower.contains("dingbats") {
        S::ZapfDingBats
    } else if lower.contains("symbol") {
        S::Symbol
    } else if lower.contains("courier") || lower.contains("mono") {
        [[S::Courier, S::CourierOblique], [S::CourierBold, S::CourierBoldOblique]][usize::from(bold)][usize::from(italic)]
    } else if lower.contains("times") || !lower.contains("sans") && lower.contains("serif") {
        [[S::TimesRoman, S::TimesItalic], [S::TimesBold, S::TimesBoldItalic]][usize::from(bold)][usize::from(italic)]
    } else {
        [[S::Helvetica, S::HelveticaOblique], [S::HelveticaBold, S::HelveticaBoldOblique]][usize::from(bold)][usize::from(italic)]
    })
}

/// The glyph name a Unicode character has in the Latin character set (Annex D).
fn glyph_name_of(c: char) -> Option<&'static str> {
    crate::encodings::NAMES.iter().find(|(_, u)| *u == u32::from(c)).map(|(n, _)| *n)
}

/// Each code's advance (em) in a standard font without `/Widths`, from the font's metrics and
/// the glyph its encoding names (`/Differences`, the base encoding, else the font's own).
fn standard_widths(doc: &Document, font: &Dict) -> Vec<Option<f64>> {
    let Some(std) = standard_font(&String::from_utf8_lossy(font.name(b"BaseFont").unwrap_or(b""))) else { return Vec::new() };
    let enc = font.get(b"Encoding").map(|e| doc.resolve(e));
    let base_name = match enc.as_deref() {
        Some(Object::Name(n)) => Some(n.clone()),
        Some(Object::Dict(d)) => d.name(b"BaseEncoding").map(<[u8]>::to_vec),
        _ => None,
    };
    let table: Option<&[u32; 256]> = match base_name.as_deref() {
        Some(b"WinAnsiEncoding") => Some(&crate::encodings::WIN_ANSI),
        Some(b"MacRomanEncoding") => Some(&crate::encodings::MAC_ROMAN),
        Some(b"StandardEncoding") => Some(&crate::encodings::STANDARD),
        _ => None,
    };
    let mut names: Vec<Option<String>> = (0u8..=255)
        .map(|code| match table {
            Some(t) => t.get(usize::from(code)).and_then(|u| char::from_u32(*u)).filter(|_| code != 0).and_then(glyph_name_of).map(str::to_owned),
            None => std.builtin_glyph_name(code).map(str::to_owned),
        })
        .collect();
    if let Some(Object::Dict(d)) = enc.as_deref()
        && let Some(diffs) = d.get(b"Differences").map(|x| doc.resolve(x)).and_then(|x| x.as_array().cloned())
    {
        let mut code = 0usize;
        for item in diffs.iter().take(4096) {
            match item {
                Object::Int(n) => code = usize::try_from(*n).unwrap_or(usize::MAX),
                Object::Name(n) => {
                    if let Some(slot) = names.get_mut(code) {
                        *slot = Some(String::from_utf8_lossy(n).into_owned());
                    }
                    code = code.saturating_add(1);
                }
                _ => {}
            }
        }
    }
    names.into_iter().map(|n| n.and_then(|n| std.glyph_width(&n)).map(|w| f64::from(w) / 1000.0)).collect()
}

/// The width of `text` set in the standard font `base_font` (WinAnsi), at `size`: what an edit
/// that writes text in a standard font measures it by.
pub fn standard_text_width(base_font: &str, text: &str, size: f64) -> f64 {
    let Some(std) = standard_font(base_font) else { return crate::helvetica_width(text, size) };
    text.chars()
        .map(|c| {
            let name = if c == ' ' { Some("space") } else { glyph_name_of(c) };
            name.and_then(|n| std.glyph_width(n)).map_or_else(|| crate::helvetica_width(c.encode_utf8(&mut [0; 4]), 1.0), |w| f64::from(w) / 1000.0)
        })
        .sum::<f64>()
        * size
}

/// Code → Unicode for a font: its ToUnicode CMap, else (simple fonts) its encoding.
fn unicode_map(doc: &Document, font: &Dict, composite: bool) -> Unicode {
    let mut out = Unicode::default();
    if !composite {
        let enc = font.get(b"Encoding").map(|e| doc.resolve(e));
        let base_name = match enc.as_deref() {
            Some(Object::Name(n)) => Some(n.clone()),
            Some(Object::Dict(d)) => d.name(b"BaseEncoding").map(<[u8]>::to_vec),
            _ => None,
        };
        let table: &[u32; 256] = match base_name.as_deref() {
            Some(b"WinAnsiEncoding") => &crate::encodings::WIN_ANSI,
            Some(b"MacRomanEncoding") => &crate::encodings::MAC_ROMAN,
            _ => &crate::encodings::STANDARD,
        };
        for (code, u) in table.iter().enumerate() {
            if let Some(c) = char::from_u32(*u).filter(|_| *u != 0) {
                out.encoding.insert(code as u32, c.to_string());
            }
        }
        if let Some(Object::Dict(d)) = enc.as_deref()
            && let Some(diffs) = d.get(b"Differences").map(|x| doc.resolve(x)).and_then(|x| x.as_array().cloned())
        {
            let mut code = 0u32;
            for item in diffs {
                match &item {
                    // Out-of-range codes map nothing a simple font can show.
                    Object::Int(n) => code = u32::try_from((*n).max(0)).unwrap_or(u32::MAX),
                    Object::Name(n) => {
                        match glyph_unicode(&String::from_utf8_lossy(n)) {
                            Some(c) => out.encoding.insert(code, c.to_string()),
                            None => out.encoding.remove(&code),
                        };
                        code = code.saturating_add(1);
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(Object::Stream(s)) = font.get(b"ToUnicode").map(|t| doc.resolve(t)).as_deref()
        && let Ok(data) = s.decoded()
    {
        parse_to_unicode(&data, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use pdfcraft_cos::{Dict, Document, Object, Stream};

    use super::*;

    /// A font whose ranges cover a few low codes keeps tables that size, not a fixed 64k-entry one.
    #[test]
    fn low_code_tables_end_with_the_last_covered_code() {
        // One range over codes 0x20..=0x21, then nothing.
        let cover = [(0x20u64, Some(0usize)), (0x22, None)];
        let owner = super::owners_below_64k(&cover);
        assert_eq!(owner.len(), 0x22);
        assert_eq!((owner[0x1F], owner[0x20], owner[0x21]), (u32::MAX, 0, 0));
        assert!(super::owners_below_64k(&[(0x2_0000, Some(0))]).is_empty(), "no code below 65 536");
        let bits = super::bit_set_below_64k([3u32, 130, 0x2_0000].into_iter());
        assert_eq!(bits.len(), 3);
        assert_eq!((bits[0], bits[2]), (1 << 3, 1 << 2));
        assert!(super::bit_set_below_64k([0x1_0000u32].into_iter()).is_empty());
    }

    fn font(doc: &mut Document, entries: Vec<(&str, Object)>) -> Dict {
        let mut d = Dict::new();
        d.set(b"Type".to_vec(), Object::name("Font"));
        for (k, v) in entries {
            d.set(k.as_bytes().to_vec(), v);
        }
        let _ = doc;
        d
    }

    fn tiny_font(doc: &mut Document, to_unicode: &[u8], widths: [i64; 3]) -> (Dict, pdfcraft_cos::ObjRef, pdfcraft_cos::ObjRef) {
        let map = doc.add(Object::Stream(Stream::flate(Dict::new(), to_unicode)));
        let w = doc.add(Object::Array(widths.iter().map(|w| Object::Int(*w)).collect()));
        let f = font(
            doc,
            vec![
                ("Subtype", Object::name("Type1")),
                ("BaseFont", Object::name("Helvetica")),
                ("FirstChar", Object::Int(65)),
                ("LastChar", Object::Int(67)),
                ("Widths", Object::Ref(w)),
                ("ToUnicode", Object::Ref(map)),
            ],
        );
        (f, map, w)
    }

    /// A font is read once however often it is asked for, and read again when the font, or an
    /// object it was read from, changes. Objects it never read change without cost.
    #[test]
    fn shared_metrics_are_read_once_and_again_when_what_they_read_changes() {
        Metrics::release_shared();
        let mut doc = Document::new_empty();
        let (f, map, widths) = tiny_font(&mut doc, b"1 beginbfchar <41> <0058> endbfchar", [500, 600, 700]);
        let before = Metrics::reads_on_this_thread();
        let a = Metrics::shared(&doc, &f);
        let b = Metrics::shared(&doc, &f);
        assert!(Rc::ptr_eq(&a, &b));
        assert_eq!(Metrics::reads_on_this_thread() - before, 1);
        assert_eq!(a.text_of(65).as_deref(), Some("X"));
        assert_eq!(*a, Metrics::from_dict(&doc, &f), "shared metrics are what a reading gives");
        assert_eq!(Metrics::reads_on_this_thread() - before, 1, "from_dict takes the kept reading");
        // An object the font never read changes (and a new one is added): the same reading.
        doc.add(Object::Int(7));
        let other = doc.add(Object::Int(8));
        doc.set(other, Object::Int(9));
        assert!(Rc::ptr_eq(&a, &Metrics::shared(&doc, &f)));
        // The code to Unicode map changes: read again, and the new map is the one used.
        doc.set(map, Object::Stream(Stream::flate(Dict::new(), b"1 beginbfchar <41> <0059> endbfchar")));
        let c = Metrics::shared(&doc, &f);
        assert!(!Rc::ptr_eq(&a, &c));
        assert_eq!(c.text_of(65).as_deref(), Some("Y"));
        // The widths change.
        assert!((c.width(66) - 0.6).abs() < 1e-9);
        doc.set(widths, Object::Array(vec![Object::Int(500), Object::Int(650), Object::Int(700)]));
        let d = Metrics::shared(&doc, &f);
        assert!((d.width(66) - 0.65).abs() < 1e-9);
        // A different dictionary is a different font; a clone of the document shares the readings.
        let mut other_font = f.clone();
        other_font.set(b"BaseFont".to_vec(), Object::name("Courier"));
        assert_eq!(Metrics::shared(&doc, &other_font).base_font, "Courier");
        assert_eq!(Metrics::shared(&doc, &f).base_font, "Helvetica");
        let reads = Metrics::reads_on_this_thread();
        assert!(Rc::ptr_eq(&d, &Metrics::shared(&doc.clone(), &f)));
        assert_eq!(Metrics::reads_on_this_thread(), reads);
        // Letting go forgets them.
        Metrics::release_shared();
        assert!(!Rc::ptr_eq(&d, &Metrics::shared(&doc, &f)));
    }

    /// A font's strokes are measured on asking, not when the font is read, and are the program's.
    #[test]
    fn a_fonts_stroke_is_the_programs_and_comes_when_asked_for() {
        let bytes = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
        let mut doc = Document::new_empty();
        let program = doc.add(Object::Stream(Stream::flate(Dict::new(), bytes)));
        let mut descriptor = Dict::new();
        descriptor.set(b"FontFile2".to_vec(), Object::Ref(program));
        let f = font(
            &mut doc,
            vec![("Subtype", Object::name("TrueType")), ("BaseFont", Object::name("ABCDEF+Inter")), ("FontDescriptor", Object::Dict(descriptor))],
        );
        let expected = crate::weight::program_stroke(bytes);
        assert!(expected.is_some_and(|s| s > 0.04 && s < 0.2), "{expected:?}");
        assert_eq!(Metrics::from_dict(&doc, &f).stroke(), expected);
        // No program, no stroke.
        assert_eq!(Metrics::fallback().stroke(), None);
        let plain = font(&mut doc, vec![("Subtype", Object::name("Type1")), ("BaseFont", Object::name("Helvetica"))]);
        assert_eq!(Metrics::from_dict(&doc, &plain).stroke(), None);
    }

    /// What a program says of its weight is read once per program, and another program (even at
    /// the same object number, even in the same document) says its own.
    #[test]
    fn a_programs_weight_follows_the_program_not_the_object_number() {
        let regular = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
        let semibold = include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf");
        let with = |bytes: &[u8]| {
            let mut doc = Document::new_empty();
            let program = doc.add(Object::Stream(Stream::flate(Dict::new(), bytes)));
            let mut descriptor = Dict::new();
            descriptor.set(b"FontFile2".to_vec(), Object::Ref(program));
            // A name that says nothing about the weight: the program decides.
            let f = font(
                &mut doc,
                vec![("Subtype", Object::name("TrueType")), ("BaseFont", Object::name("F1")), ("FontDescriptor", Object::Dict(descriptor))],
            );
            (doc, program, f)
        };
        let (a, program_a, font_a) = with(regular);
        let (mut b, program_b, font_b) = with(semibold);
        assert_eq!(program_a, program_b, "the same object number");
        let (wa, wb) = (Metrics::from_dict(&a, &font_a).weight, Metrics::from_dict(&b, &font_b).weight);
        assert_eq!((wa, wb), (400.0, 600.0));
        assert!(!Metrics::from_dict(&a, &font_a).bold && Metrics::from_dict(&b, &font_b).bold);
        // The program of a font in one document is replaced by another.
        b.set(program_b, Object::Stream(Stream::flate(Dict::new(), regular)));
        assert_eq!(Metrics::from_dict(&b, &font_b).weight, 400.0);
    }

    #[test]
    fn embedded_editor_fonts_are_validated_without_installing_or_exporting() {
        use pdfcraft_cos::Stream;
        let mut doc = Document::new_empty();
        let bytes = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
        let program = doc.add(Object::Stream(Stream::flate(Dict::new(), bytes)));
        let mut descriptor = Dict::new();
        descriptor.set(b"FontFile2".to_vec(), Object::Ref(program));
        let simple = font(&mut doc, vec![("FontDescriptor", Object::Dict(descriptor.clone()))]);
        assert_eq!(embedded_sfnt(&doc, &simple).unwrap(), bytes);
        let composite = font(&mut doc, vec![("DescendantFonts", Object::Array(vec![Object::Dict(simple.clone())]))]);
        assert_eq!(embedded_sfnt(&doc, &composite).unwrap(), bytes);
        let broken = doc.add(Object::Stream(Stream::flate(Dict::new(), b"broken font")));
        descriptor.set(b"FontFile2".to_vec(), Object::Ref(broken));
        let broken = font(&mut doc, vec![("FontDescriptor", Object::Dict(descriptor))]);
        assert!(embedded_sfnt(&doc, &broken).is_none());
        assert!(embedded_sfnt(&doc, &Dict::new()).is_none());
    }

    #[test]
    fn mac_subset_cmap_uses_pdf_unicode_without_changing_source_program() {
        use skrifa::{MetadataProvider as _, raw::TableProvider as _};
        let original = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
        let face = skrifa::FontRef::new(original).unwrap();
        let expected = face.charmap().map('Ω').unwrap();
        let mut subset = original.to_vec();
        let count = u16::from_be_bytes(subset[4..6].try_into().unwrap()) as usize;
        let entry = (0..count).map(|i| 12 + i * 16).find(|i| &subset[*i..*i + 4] == b"cmap").unwrap();
        let mut cmap = vec![0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 12];
        cmap.extend_from_slice(&[0, 6, 0, 12, 0, 0, 0, 65, 0, 1]);
        cmap.extend_from_slice(&u16::try_from(expected.to_u32()).unwrap().to_be_bytes());
        let offset = subset.len() as u32;
        subset[entry + 8..entry + 12].copy_from_slice(&offset.to_be_bytes());
        subset[entry + 12..entry + 16].copy_from_slice(&(cmap.len() as u32).to_be_bytes());
        subset.extend_from_slice(&cmap);
        let face = skrifa::FontRef::new(&subset).unwrap();
        assert!(!face.charmap().has_map(), "egui cannot directly use Mac format 6");
        assert_eq!(face.cmap().unwrap().map_codepoint(65_u32), Some(expected));
        let mut doc = Document::new_empty();
        let program = doc.add(Object::Stream(Stream::flate(Dict::new(), &subset)));
        let mut descriptor = Dict::new();
        descriptor.set(b"FontFile2".to_vec(), Object::Ref(program));
        let unicode = doc.add(Object::Stream(Stream::flate(Dict::new(), b"1 beginbfchar <41> <03A9> endbfchar")));
        let source = font(&mut doc, vec![("FontDescriptor", Object::Dict(descriptor)), ("ToUnicode", Object::Ref(unicode))]);
        let editor = embedded_sfnt(&doc, &source).unwrap();
        let face = skrifa::FontRef::new(&editor).unwrap();
        assert_eq!(face.charmap().map('Ω'), Some(expected), "Unicode selects the original glyph");
        let Object::Stream(source) = doc.resolve(&Object::Ref(program)).as_ref().clone() else {
            panic!("source stream");
        };
        assert_eq!(source.decoded().unwrap(), subset, "only an in-memory editor copy is adapted");
        let mut broken = vec![0; 16];
        assert!(append_editor_cmap(&mut broken, &std::collections::BTreeMap::from([(65, 1)])).is_none());
    }

    /// A subset's `/Widths` often lists every code (Word, pdfTeX), but its program has only the
    /// glyphs the page used: new text in another code drew nothing and didn't read back (pdf.js
    /// TAMReview, bug1308536, issue8844). A code counts only when the subset's ToUnicode maps it
    /// (when it has one) and its `/CharSet` (Type 1) lists the glyph.
    #[test]
    fn subset_codes_outside_the_program_are_not_reused() {
        use pdfcraft_cos::Stream;
        let widths = || Object::Array((97..=122).map(|_| Object::Int(500)).collect());
        let entries = |doc: &mut Document, base: &str, extra: Vec<(&'static str, Object)>| {
            let mut e = vec![
                ("Subtype", Object::name("Type1")),
                ("BaseFont", Object::name(base)),
                ("FirstChar", Object::Int(97)),
                ("LastChar", Object::Int(122)),
                ("Widths", widths()),
                ("Encoding", Object::name("WinAnsiEncoding")),
            ];
            e.extend(extra);
            font(doc, e)
        };
        let mut doc = Document::new_empty();
        // A ToUnicode for a and b only.
        let unicode = doc.add(Object::Stream(Stream::flate(Dict::new(), b"2 beginbfchar <61> <0061> <62> <0062> endbfchar")));
        let f = entries(&mut doc, "ABCDEF+Sans", vec![("ToUnicode", Object::Ref(unicode))]);
        let m = Metrics::from_dict(&doc, &f);
        assert!(m.encode("ab").is_some());
        assert!(m.encode("abz").is_none(), "z has a width but no ToUnicode entry");
        // A /CharSet naming a and b.
        let mut descriptor = Dict::new();
        descriptor.set(b"CharSet".to_vec(), Object::String(pdfcraft_cos::PdfString::literal(b"/a/b".to_vec())));
        let f = entries(&mut doc, "ABCDEF+Serif", vec![("FontDescriptor", Object::Dict(descriptor))]);
        let m = Metrics::from_dict(&doc, &f);
        assert!(m.encode("ab").is_some());
        assert!(m.encode("az").is_none(), "z is not in the subset's CharSet");
        // Not a subset: every listed code is trusted, as before.
        let f = entries(&mut doc, "Sans", vec![("ToUnicode", Object::Ref(unicode))]);
        assert!(Metrics::from_dict(&doc, &f).encode("abz").is_some());
    }

    fn metrics_with_flags(flags: Option<Object>) -> Metrics {
        let mut doc = Document::new_empty();
        let mut descriptor = Dict::new();
        if let Some(flags) = flags {
            descriptor.set(b"Flags".to_vec(), flags);
        }
        let font = font(&mut doc, vec![("Subtype", Object::name("TrueType")), ("FontDescriptor", Object::Dict(descriptor))]);
        Metrics::from_dict(&doc, &font)
    }

    #[test]
    fn font_descriptor_flags_stay_within_the_u32_domain() {
        let valid = metrics_with_flags(Some(Object::Int(64 | 262_144)));
        assert!(valid.italic && valid.bold);

        for flags in [Some(Object::Int(-1)), Some(Object::Int(4_294_967_296)), Some(Object::Bool(true)), None] {
            let metrics = metrics_with_flags(flags);
            assert!(!metrics.italic && !metrics.bold);
        }
    }

    #[test]
    fn type3_descriptor_names_the_font_without_changing_its_metrics() {
        let mut doc = Document::new_empty();
        let mut f = font(
            &mut doc,
            vec![
                ("Subtype", Object::name("Type3")),
                (
                    "FontMatrix",
                    Object::Array(vec![Object::Real(0.001), Object::Int(0), Object::Int(0), Object::Real(0.001), Object::Int(0), Object::Int(0)]),
                ),
                ("FontBBox", Object::Array(vec![Object::Int(0), Object::Int(-300), Object::Int(1000), Object::Int(1000)])),
            ],
        );
        let before = Metrics::from_dict(&doc, &f);
        let mut descriptor = Dict::new();
        descriptor.set(b"Type".to_vec(), Object::name("FontDescriptor"));
        descriptor.set(b"FontName".to_vec(), Object::name("ExampleMincho-Regular"));
        descriptor.set(b"Flags".to_vec(), Object::Int(6));
        descriptor.set(b"ItalicAngle".to_vec(), Object::Int(0));
        let reference = doc.add(Object::Dict(descriptor));
        f.set(b"FontDescriptor".to_vec(), Object::Ref(reference));
        let after = Metrics::from_dict(&doc, &f);
        assert_eq!(after.base_font, "ExampleMincho-Regular");
        assert_eq!((after.ascent, after.descent, after.scale), (before.ascent, before.descent, before.scale));
        assert!(!after.bold && !after.italic && !after.subset);
        f.set(b"BaseFont".to_vec(), Object::name("ExplicitName"));
        assert_eq!(Metrics::from_dict(&doc, &f).base_font, "ExplicitName", "an explicit BaseFont takes precedence");
    }

    #[test]
    fn simple_fonts_decode_and_encode_through_their_encoding() {
        let mut doc = Document::new_empty();
        let f = font(
            &mut doc,
            vec![("Subtype", Object::name("Type1")), ("BaseFont", Object::name("Helvetica")), ("Encoding", Object::name("WinAnsiEncoding"))],
        );
        let m = Metrics::from_dict(&doc, &f);
        assert_eq!(m.decode(b"Caf\xe9 \x80 \x93x\x94"), "Café € “x”");
        assert_eq!(m.encode("Café €").as_deref(), Some(&b"Caf\xe9 \x80"[..]));
        assert_eq!(m.encode("Ω"), None, "not in WinAnsi");
        // Differences rename codes by glyph name.
        let mut enc = Dict::new();
        enc.set(b"Differences".to_vec(), Object::Array(vec![Object::Int(65), Object::name("eacute"), Object::name("uni03A9")]));
        let f = font(&mut doc, vec![("Subtype", Object::name("Type1")), ("BaseFont", Object::name("Custom")), ("Encoding", Object::Dict(enc))]);
        let m = Metrics::from_dict(&doc, &f);
        assert_eq!(m.decode(b"AB"), "éΩ");
        assert_eq!(m.encode("Ω").as_deref(), Some(&b"B"[..]));
    }

    #[test]
    fn subset_fonts_only_encode_the_glyphs_they_have() {
        let mut doc = Document::new_empty();
        // Widths for a, b only (97, 98); c (99) is 0.
        let widths = Object::Array(vec![Object::Int(500), Object::Int(520), Object::Int(0)]);
        let f = font(
            &mut doc,
            vec![
                ("Subtype", Object::name("TrueType")),
                ("BaseFont", Object::name("ABCDEF+Arial")),
                ("FirstChar", Object::Int(97)),
                ("Widths", widths),
                ("Encoding", Object::name("WinAnsiEncoding")),
            ],
        );
        let m = Metrics::from_dict(&doc, &f);
        assert!(m.subset);
        assert_eq!(m.encode("ab").as_deref(), Some(&b"ab"[..]));
        assert_eq!(m.encode("abc"), None);
    }

    #[test]
    fn composite_fonts_use_to_unicode() {
        let mut doc = Document::new_empty();
        let cmap = b"/CIDInit /ProcSet findresource begin 1 begincodespacerange <0000> <FFFF> endcodespacerange \
            2 beginbfchar <0003> <0020> <0010> <00E9> endbfchar 1 beginbfrange <0024> <0026> <0041> endbfrange \
            1 beginbfrange <0030> <0031> [<0048> <0069>] endbfrange end";
        let tu = doc.add(Object::Stream(Stream::from_raw(Dict::new(), cmap.to_vec())));
        let mut desc = Dict::new();
        desc.set(b"Subtype".to_vec(), Object::name("CIDFontType2"));
        desc.set(
            b"W".to_vec(),
            Object::Array(vec![
                Object::Int(3),
                Object::Array(vec![Object::Int(250)]),
                Object::Int(16),
                Object::Int(16),
                Object::Int(500),
                Object::Int(36),
                Object::Int(49),
                Object::Int(600),
            ]),
        );
        let f = font(
            &mut doc,
            vec![
                ("Subtype", Object::name("Type0")),
                ("BaseFont", Object::name("QWERTY+Noto")),
                ("Encoding", Object::name("Identity-H")),
                ("DescendantFonts", Object::Array(vec![Object::Dict(desc)])),
                ("ToUnicode", Object::Ref(tu)),
            ],
        );
        let m = Metrics::from_dict(&doc, &f);
        assert_eq!(m.decode(&[0, 0x24, 0, 0x25, 0, 3, 0, 0x30, 0, 0x31, 0, 0x10]), "AB Hié");
        assert_eq!(m.encode("Hi A").as_deref(), Some(&[0, 0x30, 0, 0x31, 0, 3, 0, 0x24][..]));
        assert_eq!(m.encode("Z"), None);
    }

    #[test]
    fn glyph_names() {
        assert_eq!(glyph_unicode("quotedblleft"), Some('“'));
        assert_eq!(glyph_unicode("uni20AC"), Some('€'));
        assert_eq!(glyph_unicode("u1F600"), Some('😀'));
        assert_eq!(glyph_unicode("nonsense"), None);
    }

    fn to_unicode(cmap: &[u8]) -> HashMap<u32, String> {
        let mut u = Unicode::default();
        parse_to_unicode(cmap, &mut u);
        let codes: Vec<u32> = u.explicit.keys().copied().chain(u.ranges.iter().flat_map(|r| r.lo..=r.hi)).collect();
        codes.into_iter().filter_map(|c| u.text(c).map(|t| (c, t.into_owned()))).collect()
    }

    #[test]
    fn cmap_tokens_need_no_space_between_them() {
        // Hex strings, brackets and operators may touch; comments and literal strings are skipped.
        let cmap = b"/CIDSystemInfo << /Registry (Adobe (x) \\) beginbfchar) >> def % beginbfchar <0001> <0058>\n\
            2 beginbfchar<0003><0020><0010><00 E9>endbfchar \
            1 beginbfrange<0024><0026><0041>endbfrange 1 beginbfrange<0030><0031>[<0048><0069>]endbfrange";
        let map = to_unicode(cmap);
        let mut got: Vec<_> = map.iter().map(|(c, u)| (*c, u.as_str())).collect();
        got.sort_unstable();
        assert_eq!(got, [(3, " "), (0x10, "é"), (0x24, "A"), (0x25, "B"), (0x26, "C"), (0x30, "H"), (0x31, "i")]);
        let (spaces, cids) = parse_cmap(b"1 begincodespacerange<00><FF>endcodespacerange 1 begincidrange<20><7E>1 endcidrange");
        assert_eq!(spaces, [(1, vec![0], vec![0xff])]);
        assert_eq!(cids, [(0x20, 0x7e, 1)]);
    }

    #[test]
    fn malformed_cmaps_never_panic() {
        // Non-ASCII bytes inside hex strings once split a UTF-8 character and panicked.
        for cmap in [
            "1 beginbfchar <0é0> <0041> <AéB> <0042> endbfchar".as_bytes(),
            "1 beginbfrange <0é0> <00é> <0041> endbfrange".as_bytes(),
            b"1 beginbfchar <0001> <004",
            b"1 beginbfchar <123> <0041> <0002> <zz> <0003> endbfchar",
            b"1 beginbfrange <FFFF> <0001> [<0041>] endbfrange",
            b"1 beginbfrange <0001> <0002> [<0041> (",
            b"1 beginbfrange <0001>",
            b"\xff\xfe beginbfchar \x80<\xc3\xa9> <0041> endbfchar %",
        ] {
            to_unicode(cmap);
            parse_cmap(cmap);
        }
        // Code counters at the top of the range stop instead of overflowing.
        let map = to_unicode(b"1 beginbfrange <FFFFFFFE> <FFFFFFFF> [<0041> <0042> <0043>] endbfrange");
        assert_eq!(map.len(), 2);
        assert_eq!(map.get(&u32::MAX).map(String::as_str), Some("B"));
        // A malformed array entry keeps its place, so the next one maps the next code.
        let map = to_unicode(b"1 beginbfrange <0001> <0003> [<0041> <zz> <0043>] endbfrange");
        assert_eq!((map.get(&2), map.get(&3).map(String::as_str)), (None, Some("C")));
        let mut m = Metrics::fallback();
        (_, m.cid_map) = parse_cmap(b"1 begincidrange <0000> <FFFF> 4294967295 endcidrange");
        assert_eq!(m.cid(5), u32::MAX);
        let mut doc = Document::new_empty();
        let mut enc = Dict::new();
        enc.set(b"Differences".to_vec(), Object::Array(vec![Object::Int(i64::MAX), Object::name("A"), Object::name("B")]));
        let f = font(&mut doc, vec![("Subtype", Object::name("Type1")), ("Encoding", Object::Dict(enc))]);
        assert_eq!(unicode_map(&doc, &f, false).text(u32::MAX).as_deref(), Some("B"));
    }

    #[test]
    fn sequential_ranges_past_the_entry_cap_still_map() {
        // 17 ranges of 65 536 codes: 1 114 112 codes from 0.4 KB of CMap, more than MAX_CMAP_ENTRIES
        // (the first 16 ranges use up the whole cap). Each range maps its codes upward from 'A', so
        // the last code of the last range, 0x100019, is 'A' + 0x19 = 'Z'.
        let mut cmap = b"17 beginbfrange ".to_vec();
        for k in 0..17u32 {
            cmap.extend(format!("<{:08X}> <{:08X}> <0041> ", k << 16, (k << 16) | 0xffff).bytes());
        }
        cmap.extend(b"endbfrange");
        let mut doc = Document::new_empty();
        let tu = doc.add(Object::Stream(Stream::from_raw(Dict::new(), cmap)));
        let f = font(
            &mut doc,
            vec![
                ("Subtype", Object::name("Type0")),
                ("BaseFont", Object::name("Wide")),
                ("Encoding", Object::name("Identity-H")),
                ("ToUnicode", Object::Ref(tu)),
            ],
        );
        let m = Metrics::from_dict(&doc, &f);
        assert_eq!(m.text_of(0x0010_0019).as_deref(), Some("Z"));
    }

    #[test]
    fn a_cmap_adds_at_most_max_entries() {
        // 200 ranges of 65 536 codes would be 13 million codes from 4 KB of stream: 200 records.
        let mut cmap = b"200 beginbfrange ".to_vec();
        for k in 0..200u32 {
            cmap.extend(format!("<{:08X}> <{:08X}> <0041> ", k << 16, (k << 16) | 0xffff).bytes());
        }
        cmap.extend(b"endbfrange");
        let mut u = Unicode::default();
        parse_to_unicode(&cmap, &mut u);
        assert_eq!((u.ranges.len(), u.explicit.len()), (200, 0));
        // Explicit entries are what the budget counts: 250 of the 300 here are kept.
        let mut many = b"300 beginbfchar ".to_vec();
        for k in 0..300u32 {
            many.extend(format!("<{k:04X}> <{:04X}> ", 0x4E00 + k).bytes());
        }
        many.extend(b"endbfchar");
        let mut u = Unicode::default();
        parse_to_unicode_within(&many, &mut u, 250);
        assert_eq!((u.explicit.len(), u.text(249).is_some(), u.text(250).is_some()), (250, true, false));
        let mut many = b"begincidrange ".to_vec();
        for k in 0..MAX_CMAP_RANGES + 10 {
            many.extend(format!("<{k:08X}> <{k:08X}> 1 ").bytes());
        }
        assert_eq!(parse_cmap(&many).1.len(), MAX_CMAP_RANGES);
    }

    #[test]
    fn a_range_is_one_record_however_many_codes() {
        let mut u = Unicode::default();
        parse_to_unicode(b"1 beginbfrange <0000> <FFFF> <0041> endbfrange", &mut u);
        assert_eq!((u.ranges.len(), u.explicit.len()), (1, 0));
        assert_eq!(u.text(0xFFFF).as_deref(), Some("@"), "0x41 + 0xFFFF wraps to U+0040");
    }

    #[test]
    fn sequential_ranges_count_against_the_budget() {
        // Range k maps codes k and k + 1 and costs two, so a budget of 250 keeps ranges 0 to 124.
        let mut cmap = Vec::new();
        for k in 0..300u32 {
            cmap.extend(format!("1 beginbfrange <{k:08X}> <{:08X}> <0041> endbfrange ", k + 1).bytes());
        }
        let mut u = Unicode::default();
        parse_to_unicode_within(&cmap, &mut u, 250);
        assert_eq!((u.ranges.len(), u.text(125).is_some(), u.text(126).is_none()), (125, true, true));
    }

    #[test]
    fn explicit_and_range_mappings_override_the_encoding() {
        let mut doc = Document::new_empty();
        let cmap = b"1 beginbfchar <41> <0058> endbfchar 1 beginbfrange <42> <43> <0059> endbfrange";
        let tu = doc.add(Object::Stream(Stream::from_raw(Dict::new(), cmap.to_vec())));
        let f = font(
            &mut doc,
            vec![
                ("Subtype", Object::name("Type1")),
                ("BaseFont", Object::name("Custom")),
                ("Encoding", Object::name("WinAnsiEncoding")),
                ("ToUnicode", Object::Ref(tu)),
            ],
        );
        let m = Metrics::from_dict(&doc, &f);
        let shown: Vec<Option<String>> = (0x41..=0x44).map(|c| m.text_of(c).map(|t| t.into_owned())).collect();
        assert_eq!(shown, [Some("X".to_string()), Some("Y".to_string()), Some("Z".to_string()), Some("D".to_string())]);
    }

    /// Deterministic input for the differential test below.
    struct Gen(u64);

    impl Gen {
        fn below(&mut self, n: u32) -> u32 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) % u64::from(n)) as u32
        }

        /// A destination: a unit from a pool of edge cases, a surrogate pair, or a lone high surrogate.
        fn units(&mut self) -> Vec<u16> {
            const POOL: [u16; 12] = [0x41, 0x42, 0xE9, 0x0, 0xFFFD, 0xFFFE, 0xFFFF, 0x100, 0x3042, 0xD800, 0xDC00, 0xDFFF];
            match self.below(6) {
                0 => vec![0xD835, 0xDC00 + self.below(0x400) as u16],
                1 => vec![0xD800, 0x41],
                _ => vec![POOL[self.below(POOL.len() as u32) as usize]],
            }
        }
    }

    fn hex(units: &[u16]) -> String {
        units.iter().map(|u| format!("{u:04X}")).collect()
    }

    #[test]
    fn lookups_match_the_expanded_mappings() {
        // Random ToUnicode CMaps; `expected` is what expanding their entries in order gives.
        let mut g = Gen(0x2545_f491_4f6c_dd1d);
        for _ in 0..300 {
            let mut cmap = String::from("1 begincodespacerange <0000> <FFFF> endcodespacerange ");
            let mut expected: HashMap<u32, String> = HashMap::new();
            for _ in 0..1 + g.below(12) {
                match g.below(3) {
                    0 => {
                        let (code, u) = (g.below(300), g.units());
                        cmap += &format!("1 beginbfchar <{code:04X}> <{}> endbfchar ", hex(&u));
                        expected.insert(code, String::from_utf16_lossy(&u));
                    }
                    1 => {
                        let (lo, width, u) = (g.below(300), g.below(13), g.units());
                        cmap += &format!("1 beginbfrange <{lo:04X}> <{:04X}> <{}> endbfrange ", lo + width, hex(&u));
                        for k in 0..=width {
                            let mut v = u.clone();
                            if let Some(last) = v.last_mut() {
                                *last = last.wrapping_add(k as u16);
                            }
                            expected.insert(lo + k, String::from_utf16_lossy(&v));
                        }
                    }
                    _ => {
                        let (lo, width) = (g.below(300), g.below(5));
                        let dests: Vec<Vec<u16>> = (0..=width).map(|_| g.units()).collect();
                        let list: Vec<String> = dests.iter().map(|d| format!("<{}>", hex(d))).collect();
                        cmap += &format!("1 beginbfrange <{lo:04X}> <{:04X}> [{}] endbfrange ", lo + width, list.join(" "));
                        for (k, d) in dests.iter().enumerate() {
                            expected.insert(lo + k as u32, String::from_utf16_lossy(d));
                        }
                    }
                }
            }
            let mut doc = Document::new_empty();
            let tu = doc.add(Object::Stream(Stream::from_raw(Dict::new(), cmap.clone().into_bytes())));
            let f = font(
                &mut doc,
                vec![
                    ("Subtype", Object::name("Type0")),
                    ("BaseFont", Object::name("Gen")),
                    ("Encoding", Object::name("Identity-H")),
                    ("ToUnicode", Object::Ref(tu)),
                ],
            );
            let m = Metrics::from_dict(&doc, &f);
            for code in 0..=320u32 {
                let got = m.text_of(code).map(|t| t.into_owned());
                assert_eq!(got, expected.get(&code).cloned(), "code {code:#06x} in {cmap}");
            }
            let mut reverse: HashMap<char, u32> = HashMap::new();
            for (&code, text) in &expected {
                if let Some(c) = only_char(text) {
                    keep(&mut reverse, c, code);
                }
            }
            let mut chars: Vec<char> = expected.values().flat_map(|t| t.chars()).chain(['A', '\u{FFFD}', '\u{0}', '\u{1D400}']).collect();
            chars.sort_unstable();
            chars.dedup();
            for c in chars {
                let want = reverse.get(&c).map(|code| code.to_be_bytes()[2..].to_vec());
                assert_eq!(m.encode(&c.to_string()), want, "char {c:?} in {cmap}");
            }
        }
    }

    #[test]
    fn fffd_lookups_skip_overridden_surrogates() {
        // Each record maps every code to itself, so its surrogate offsets decode to U+FFFD. The last
        // record overrides the surrogates with letters, so each lookup walks past them to U+FFFD itself.
        let mut cmap = "1 beginbfrange <0000> <FFFF> <0000> endbfrange ".repeat(300);
        cmap.push_str("1 beginbfrange <D800> <DFFF> <0041> endbfrange");
        let mut doc = Document::new_empty();
        let tu = doc.add(Object::Stream(Stream::from_raw(Dict::new(), cmap.into_bytes())));
        let f = font(
            &mut doc,
            vec![
                ("Subtype", Object::name("Type0")),
                ("BaseFont", Object::name("Gen")),
                ("Encoding", Object::name("Identity-H")),
                ("ToUnicode", Object::Ref(tu)),
            ],
        );
        let m = Metrics::from_dict(&doc, &f);
        assert_eq!(m.encode("\u{FFFD}"), Some(vec![0xFF, 0xFD]));
    }

    #[test]
    fn hostile_ranges_stay_bounded() {
        // A range wider than 65 536 codes is ignored, a reversed one maps nothing, and a maximal
        // one-code range maps just its own code.
        let mut u = Unicode::default();
        let cmap = b"1 beginbfrange <00000000> <FFFFFFFF> <0041> endbfrange \
            1 beginbfrange <0005> <0001> <0041> endbfrange \
            1 beginbfrange <FFFFFFFF> <FFFFFFFF> <FFFF> endbfrange";
        parse_to_unicode(cmap, &mut u);
        assert_eq!((u.ranges.len(), u.text(u32::MAX).as_deref()), (0, Some("\u{FFFF}")));
    }

    #[test]
    fn low_codes_resolve_to_the_covering_range() {
        let mut u = Unicode::default();
        let cmap = b"1 beginbfrange <0005> <0007> <0041> endbfrange 1 beginbfrange <0064> <0065> <0042> endbfrange \
            1 beginbfrange <0000FFFE> <00010001> <0043> endbfrange";
        parse_to_unicode(cmap, &mut u);
        let covered: Vec<u32> = (0..0x70).filter(|&c| u.covering(c).is_some()).collect();
        assert_eq!(covered, [5, 6, 7, 100, 101]);
        assert_eq!((u.covering(0xFFFF).is_some(), u.covering(0x1_0001).is_some(), u.covering(0x1_0002).is_none()), (true, true, true));
    }

    #[test]
    fn standard_fonts_without_widths_measure_with_their_metrics() {
        let doc = Document::new_empty();
        let font = |base: &str, encoding: Option<Object>| {
            let mut d = Dict::new();
            d.set(b"Type".to_vec(), Object::name("Font"));
            d.set(b"Subtype".to_vec(), Object::name("Type1"));
            d.set(b"BaseFont".to_vec(), Object::name(base));
            if let Some(e) = encoding {
                d.set(b"Encoding".to_vec(), e);
            }
            Metrics::from_dict(&doc, &d)
        };
        let helv = font("Helvetica", Some(Object::name("WinAnsiEncoding")));
        // AFM: W 944, i 222, space 278; Helvetica-Bold a 556; Times-Roman a 444; Courier 600.
        assert!((helv.width(u32::from(b'W')) - 0.944).abs() < 1e-9);
        assert!((helv.width(u32::from(b'i')) - 0.222).abs() < 1e-9);
        assert!((helv.width(32) - 0.278).abs() < 1e-9);
        assert!((font("Helvetica-Bold", None).width(u32::from(b'a')) - 0.556).abs() < 1e-9);
        assert!((font("Times-Roman", None).width(u32::from(b'a')) - 0.444).abs() < 1e-9);
        assert!((font("Courier-Oblique", None).width(u32::from(b'W')) - 0.6).abs() < 1e-9);
        // A name the PDF didn't embed takes its kind's standard font; Differences rename codes.
        assert!((font("Arial,Bold", None).width(u32::from(b'a')) - 0.556).abs() < 1e-9);
        let mut diffs = Dict::new();
        diffs.set(b"Differences".to_vec(), Object::Array(vec![Object::Int(65), Object::name("W")]));
        assert!((font("Helvetica", Some(Object::Dict(diffs))).width(65) - 0.944).abs() < 1e-9);
        assert!((standard_text_width("Times-Roman", "aa", 10.0) - 8.88).abs() < 1e-9);
    }

    #[test]
    fn codes_are_written_as_long_as_their_codespace_range() {
        // A UTF-8 CMap's ranges: one byte for ASCII, two for Cyrillic.
        let mut m = Metrics::fallback();
        m.codes = Codes::Ranges(vec![(1, vec![0x00], vec![0x7F]), (2, vec![0xC2, 0x80], vec![0xDF, 0xBF])]);
        m.code_len = 2;
        assert_eq!(m.code_bytes(0x41), vec![0x41]);
        assert_eq!(m.code_bytes(0xD0B0), vec![0xD0, 0xB0]);
        // Round trip through the font's own code splitting.
        let bytes = [m.code_bytes(0x41), m.code_bytes(0xD0B0)].concat();
        assert_eq!(m.codes(&bytes), vec![(0x41, 1), (0xD0B0, 2)]);
    }
}
