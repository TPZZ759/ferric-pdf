//! Which face draws the characters an edit's own font lacks.
//!
//! A text in one script gets the single face [`pdfcraft_fonts::faces::face_for_descriptor`] picks. A
//! text that mixes scripts (`Hello مرحبا 你好 नमस्ते`) used to need one face with every glyph, and
//! otherwise fell back to the standard fonts, which cannot show most of it. Now each stretch of
//! one script gets its own face ([`pdfcraft_fonts::faces::faces_for_runs`]) and the faces are
//! combined into one ([`pdfcraft_fonts::faces::Face::with_fallbacks`]), so the font the glyphs go
//! into draws each character with the face of its script, and the line keeps its single fallback
//! font.
//!
//! That font is an embedded TrueType subset of the face ([`embedded_subset`],
//! [`pdfcraft_fonts::subset`]) wherever it can be built, like the fonts Acrobat embeds: hinted where the
//! source is, smaller, selected and copied like other text, and what PDF/A expects. Otherwise (and
//! when `PDFCRAFT_TYPE3_FALLBACK=1`) the glyphs become Type 3 outlines
//! ([`crate::text::outline_type3`]). An installed font whose OS/2 `fsType` forbids embedding a
//! subset is refused either way.
//!
//! One subset is not one font per edit. Edits of one design (the same face, instance and shear)
//! add their characters to the subset an earlier edit embedded, on this page or another, rewriting
//! that font in place with the codes it already has kept as they are
//! ([`pdfcraft_fonts::subset::extend`]), so a document that is edited again and again carries one
//! growing font rather than one per edit. Only a font the current, unsaved revision holds is grown
//! (an incremental save would write the whole of a saved one again); a saved font still serves the
//! characters it has, and the new ones go into a new subset, which later edits of the session grow.
//! A character the subset has at another advance (a
//! look-alike fitted to another original) gets a second code. More characters than one simple font
//! holds (254) go into further simple fonts, because the callers show text one byte a character:
//! the same [`Type3Fallback`] shape names every font and gives each character its font and code.

use std::collections::{HashMap, HashSet};

use pdfcraft_cos::{Dict, Document, ObjRef, Object};
use pdfcraft_fonts::faces::{self, Face, Fitter};
use pdfcraft_fonts::pdf::Metrics;
use pdfcraft_fonts::subset::{self, Embedded, Layout, Style, Subset, SubsetError, SubsetGlyph};

use crate::EditError;
use crate::text::Type3Fallback;

/// Fonts one edit's characters may be spread over (254 characters each).
const MAX_FONTS: usize = 16;
/// Embedded subsets of one design looked at for reuse.
const MAX_CANDIDATES: usize = 8;
/// Pages whose fonts are searched for a subset to extend when the edited page has none.
const MAX_SCANNED_PAGES: usize = 64;
/// How far (em) two advances may differ for a code to count as the same glyph: a thousandth, the
/// precision `/Widths` has.
const ADVANCE_TOLERANCE: f64 = 0.0011;
/// The resource names of the fonts made here start with this.
const PREFIX: &str = "PCEdGlyphs";

/// The face that draws `text` for a line set in `base_font`: `original` is the line's font when it
/// is known (its `/FontDescriptor` weight, italic angle and flags decide the style), else `bold`
/// and `italic` from the name. `None` when some character has no face anywhere.
pub(crate) fn face_for(base_font: &str, original: Option<&Metrics>, bold: bool, italic: bool, text: &str) -> Option<Face> {
    match original {
        Some(m) => faces::face_for_runs_stroked(base_font, m.weight, m.italic_angle, m.flags, m.stroke(), text),
        None => faces::face_for_runs(base_font, if bold { 700.0 } else { 400.0 }, if italic { -12.0 } else { 0.0 }, 0, text),
    }
}

/// Whether Type 3 outlines are forced (`PDFCRAFT_TYPE3_FALLBACK=1`; in tests also
/// [`force_type3_on_this_thread`]).
fn type3_forced() -> bool {
    #[cfg(test)]
    if FORCE_TYPE3.with(std::cell::Cell::get) {
        return true;
    }
    std::env::var_os("PDFCRAFT_TYPE3_FALLBACK").is_some_and(|v| v == "1")
}

#[cfg(test)]
thread_local! {
    static FORCE_TYPE3: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Forces the Type 3 fallback on this thread until the guard drops: the tests of that route.
#[cfg(test)]
pub(crate) fn force_type3_on_this_thread() -> impl Drop {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            FORCE_TYPE3.with(|f| f.set(false));
        }
    }
    FORCE_TYPE3.with(|f| f.set(true));
    Guard
}

/// An embedded subset of the design `key` identifies, found in the document.
struct Candidate {
    embedded: Embedded,
    /// Its resource name in the edited page's fonts, if it has one.
    name: Option<String>,
    /// Whether the font object is new or changed since the file was opened or last saved. Only
    /// such a font is grown: rewriting one the file already holds appends all of it again to an
    /// incremental save, where a new font costs only its own glyphs.
    editable: bool,
}

/// The embedded subsets of design `key` in `fonts_res`, else (when the page has none) on the
/// document's first pages.
fn candidates(doc: &Document, fonts_res: &Dict, key: u64) -> Vec<Candidate> {
    let mut seen: HashSet<ObjRef> = HashSet::new();
    let mut found: Vec<Candidate> = Vec::new();
    let mut look = |name: Option<String>, font: ObjRef, found: &mut Vec<Candidate>| {
        if found.len() >= MAX_CANDIDATES || !seen.insert(font) {
            return;
        }
        if let Some(embedded) = subset::open_embedded(doc, font).filter(|e| e.existing.key() == key) {
            let editable = doc.is_edited(font.num);
            found.push(Candidate { embedded, name, editable });
        }
    };
    for (name, value) in fonts_res.iter() {
        if let (true, Some(font)) = (name.starts_with(PREFIX.as_bytes()), value.as_ref()) {
            look(Some(String::from_utf8_lossy(name).into_owned()), font, &mut found);
        }
    }
    if found.is_empty() {
        for page in pdfcraft_model::pages(doc).iter().take(MAX_SCANNED_PAGES) {
            let Some(resources) = page.dict.get(b"Resources").and_then(|r| doc.dict(r)) else { continue };
            let Some(fonts) = resources.get(b"Font").and_then(|f| doc.dict(f)) else { continue };
            for (name, value) in fonts.iter() {
                if let (true, Some(font)) = (name.starts_with(PREFIX.as_bytes()), value.as_ref()) {
                    look(None, font, &mut found);
                }
            }
        }
    }
    found
}

/// One font the edit adds characters to: an embedded subset grown with new codes, or a new one.
enum Work {
    /// Candidate `candidate` gets `chars` after its codes.
    Extend {
        candidate: usize,
        chars: Vec<char>,
        built: Subset,
    },
    New {
        chars: Vec<char>,
        built: Subset,
    },
}

/// Where a character is drawn.
enum Assigned {
    /// A code candidate `candidate` already has.
    Old { candidate: usize, code: usize },
    /// A code (from 1) in the font of work item `work`.
    New { work: usize, code: usize },
}

/// Why subsets could not be built.
enum Failure {
    /// An installed face's licence forbids embedding (the family).
    Refused(String),
    /// The glyphs can't go into a TrueType program.
    Unbuildable,
}

impl From<SubsetError> for Failure {
    fn from(e: SubsetError) -> Self {
        match e {
            SubsetError::NotPermitted(family) => Failure::Refused(family),
            SubsetError::Unsupported(_) => Failure::Unbuildable,
        }
    }
}

type Arranged = (HashMap<char, Assigned>, Vec<Work>);

/// The fallback font for `text` drawn with `face` as an embedded TrueType subset, in the shape the
/// Type 3 fallback has (fonts, a code per character in order of first appearance, the advances it
/// draws them with), so callers can't tell the two apart. `original` is the font being replaced: a
/// look-alike that is not metric-compatible with it takes its advances (see [`Fitter`]), as the
/// Type 3 glyphs do.
///
/// The characters go into the subset an earlier edit embedded, when the document has one of the
/// same design (see the module docs); only characters it lacks are added.
///
/// `Ok(None)` when no subset can be built (a character the face lacks, too many characters, an
/// outline TrueType can't hold): the caller draws Type 3 outlines instead, and reports what is
/// wrong. An error when an installed face's licence forbids embedding it. Nothing is added to `doc`
/// unless a font is returned.
pub(crate) fn embedded_subset(
    doc: &mut Document,
    fonts_res: &mut Dict,
    face: &Face,
    text: &str,
    original: Option<&Metrics>,
) -> Result<Option<Type3Fallback>, EditError> {
    if type3_forced() {
        return Ok(None);
    }
    let fitter = original.map(|m| Fitter::new(face, &m.advance_samples()));
    let plan = |c: char| fitter.as_ref().map_or_else(|| face.plan(c), |f| f.plan(c));
    let mut chars: Vec<char> = Vec::new();
    for ch in text.chars() {
        if !chars.contains(&ch) {
            if chars.len() >= MAX_FONTS * subset::MAX_CODES {
                return Ok(None);
            }
            chars.push(ch);
        }
    }
    let mut glyphs: HashMap<char, SubsetGlyph> = HashMap::with_capacity(chars.len());
    for &ch in &chars {
        let glyph = match plan(ch).or_else(|| crate::bidi::isolated_letter(ch).and_then(plan)) {
            Some(p) => SubsetGlyph::planned(p),
            // A space the face doesn't map still takes room.
            None if ch.is_whitespace() => SubsetGlyph::empty(0.25),
            None => return Ok(None),
        };
        glyphs.insert(ch, glyph);
    }
    let Some((names, advances, codes)) = embed_chars(doc, fonts_res, &Style::of(face), &chars, &glyphs, subset::MAX_CODES)? else { return Ok(None) };
    let source = match face.source {
        faces::Source::Installed => "installed",
        faces::Source::LookAlike => "look-alike",
    };
    Ok(Some(Type3Fallback { family: face.family.clone(), label: format!("{} ({source})", face.family), names, widths: advances, codes }))
}

/// The fonts, the advance of each character and where each is shown for `chars` drawn as `glyphs` in
/// the design `style`: the document's subset of it grown, else new simple fonts of at most
/// `per_font` characters.
type Embedded3 = (Vec<String>, Vec<(char, f64)>, HashMap<char, (usize, u8)>);

fn embed_chars(
    doc: &mut Document,
    fonts_res: &mut Dict,
    style: &Style,
    chars: &[char],
    glyphs: &HashMap<char, SubsetGlyph>,
    per_font: usize,
) -> Result<Option<Embedded3>, EditError> {
    // `PDFCRAFT_SUBSET_REUSE=0` embeds a new font for every edit (the behaviour before subsets grew).
    let reuse = !std::env::var_os("PDFCRAFT_SUBSET_REUSE").is_some_and(|v| v == "0");
    let found = if reuse { candidates(doc, fonts_res, subset::style_key(style)) } else { Vec::new() };
    // Growing a subset can fail for a reason new fonts don't have; then every character is new.
    let (assignment, work) = match arrange(&found, style, chars, glyphs, per_font) {
        Ok(Some(done)) => done,
        Ok(None) => return Ok(None),
        Err(Failure::Refused(family)) => return Err(refused(&family)),
        Err(Failure::Unbuildable) => match arrange(&[], style, chars, glyphs, per_font) {
            Ok(Some(done)) => done,
            Ok(None) | Err(Failure::Unbuildable) => return Ok(None),
            Err(Failure::Refused(family)) => return Err(refused(&family)),
        },
    };
    // Everything is built; now the document changes. Each font used gets a slot in `names`.
    let mut names: Vec<String> = Vec::new();
    let mut widths_of: Vec<Vec<f64>> = Vec::new();
    let mut work_slot: HashMap<usize, usize> = HashMap::new();
    let mut candidate_slot: HashMap<usize, usize> = HashMap::new();
    for (i, item) in work.iter().enumerate() {
        match item {
            Work::Extend { candidate, chars: added, built } => {
                let Some(c) = found.get(*candidate) else { return Ok(None) };
                let mut texts = c.embedded.texts.clone();
                texts.extend(added.iter().map(|ch| ch.to_string()));
                let widths = subset::update_simple(doc, c.embedded.font, &texts, built)
                    .map_err(|_| EditError::Invalid("an embedded font could not be extended".into()))?;
                let name = c.name.clone().unwrap_or_else(|| name_font(fonts_res, c.embedded.font));
                work_slot.insert(i, names.len());
                candidate_slot.insert(*candidate, names.len());
                names.push(name);
                widths_of.push(widths);
            }
            Work::New { chars: added, built } => {
                let texts: Vec<String> = added.iter().map(|ch| ch.to_string()).collect();
                let Ok((name, widths)) = subset::embed_simple(doc, fonts_res, PREFIX, &texts, built) else { return Ok(None) };
                work_slot.insert(i, names.len());
                names.push(name);
                widths_of.push(widths);
            }
        }
    }
    let mut codes: HashMap<char, (usize, u8)> = HashMap::with_capacity(chars.len());
    let mut advances: Vec<(char, f64)> = Vec::with_capacity(chars.len());
    for &ch in chars {
        let (slot, code) = match assignment.get(&ch) {
            Some(Assigned::Old { candidate, code }) => {
                let Some(c) = found.get(*candidate) else { return Ok(None) };
                // A subset that serves characters but gets none is not rewritten.
                if !candidate_slot.contains_key(candidate) {
                    candidate_slot.insert(*candidate, names.len());
                    names.push(c.name.clone().unwrap_or_else(|| name_font(fonts_res, c.embedded.font)));
                    widths_of.push((1..=c.embedded.existing.codes()).map(|k| c.embedded.existing.advance_em(k).unwrap_or(0.0)).collect());
                }
                (candidate_slot.get(candidate).copied(), *code)
            }
            Some(Assigned::New { work, code }) => (work_slot.get(work).copied(), *code),
            None => return Ok(None),
        };
        let (Some(slot), Ok(code)) = (slot, u8::try_from(code)) else { return Ok(None) };
        let width = widths_of.get(slot).and_then(|w| w.get(usize::from(code).saturating_sub(1))).copied().unwrap_or(0.0);
        codes.insert(ch, (slot, code));
        advances.push((ch, width));
    }
    Ok(Some((names, advances, codes)))
}

/// Side bearing (em) given to a respaced glyph on each side (as `text::proportional`).
const SIDE_BEARING: f64 = 0.05;

/// Shift and advance (em) for a glyph of a Japanese craft-fonts face: those faces draw Cyrillic and
/// Greek full-width and have no proportional metrics for them, so those letters get their ink
/// width plus a side bearing; everything else keeps the face's own advance. The same rule the Type 3
/// glyphs of these faces follow (`text::proportional`).
fn proportional(ch: char, glyph: &pdfcraft_fonts::GlyphOutline) -> (f64, f64) {
    let respace = matches!(ch, '\u{0370}'..='\u{03FF}' | '\u{0400}'..='\u{052F}' | '\u{1F00}'..='\u{1FFF}');
    let ink = glyph.bbox[2] - glyph.bbox[0];
    if !respace || glyph.contours.is_empty() || !(ink > 0.0 && ink < glyph.width) {
        return (0.0, glyph.width);
    }
    (SIDE_BEARING - glyph.bbox[0], ink + 2.0 * SIDE_BEARING)
}

/// The fallback font for text the standard fonts can't show (Japanese, Hebrew, what the Japanese
/// faces carry) drawn with PdfCraft's bundled craft-fonts faces as an embedded TrueType subset,
/// like [`embedded_subset`] does for the document's own face: the same [`Type3Fallback`] shape,
/// subsets grown across edits, 254 characters to a font (`max_glyphs` fewer when asked).
///
/// The faces are the ones the Type 3 route picks: the Japanese faces best matching `serif` and
/// `bold` (the first with every character, else the first), with the Hebrew face leading for text
/// that has Hebrew, each character taken from the first face that has it. `Ok(None)` when a subset
/// can't be built (no craft-fonts in this build, Hebrew points, a character no face has): the
/// caller draws Type 3 glyphs and reports what is wrong.
pub(crate) fn craft_subset(
    doc: &mut Document,
    fonts_res: &mut Dict,
    text: &str,
    serif: bool,
    bold: bool,
    max_glyphs: usize,
) -> Result<Option<Type3Fallback>, EditError> {
    let hebrew = text.chars().any(crate::bidi::is_hebrew);
    if hebrew && text.chars().any(crate::bidi::is_hebrew_mark) {
        return Ok(None);
    }
    let japanese = pdfcraft_fonts::document_japanese_fonts_for_style(serif, bold);
    let fonts: Vec<&pdfcraft_fonts::CraftFont> =
        if hebrew { pdfcraft_fonts::document_hebrew_font(bold).into_iter().chain(japanese).collect() } else { japanese };
    craft_subset_with(doc, fonts_res, &fonts, hebrew, text, max_glyphs)
}

/// [`craft_subset`] with the faces given, best first (the first is the Hebrew one when `hebrew`).
fn craft_subset_with(
    doc: &mut Document,
    fonts_res: &mut Dict,
    fonts: &[&pdfcraft_fonts::CraftFont],
    hebrew: bool,
    text: &str,
    max_glyphs: usize,
) -> Result<Option<Type3Fallback>, EditError> {
    if type3_forced() || fonts.is_empty() {
        return Ok(None);
    }
    let mut chars: Vec<char> = Vec::new();
    for ch in text.chars() {
        if !chars.contains(&ch) {
            if chars.len() >= MAX_FONTS * subset::MAX_CODES {
                return Ok(None);
            }
            chars.push(ch);
        }
    }
    if chars.is_empty() {
        return Ok(None);
    }
    let mut faces: Vec<Face> = Vec::with_capacity(fonts.len());
    for font in fonts {
        let Some(face) = Face::from_craft(font) else { return Ok(None) };
        faces.push(face);
    }
    let has = |font: &pdfcraft_fonts::CraftFont, ch: char| pdfcraft_fonts::japanese_glyph_from(font, ch).is_ok();
    // One face draws the text (the first with every character); Hebrew text takes each character from
    // the first face that has it.
    let single = fonts.iter().position(|f| chars.iter().all(|c| has(f, *c))).unwrap_or(0);
    let order: Vec<usize> = if hebrew { (0..fonts.len()).collect() } else { vec![single] };
    let mut glyphs: HashMap<char, SubsetGlyph> = HashMap::with_capacity(chars.len());
    for &ch in &chars {
        let found = order.iter().find_map(|&i| {
            let outline = pdfcraft_fonts::japanese_glyph_from(fonts.get(i)?, ch).ok()?;
            Some((faces.get(i)?.plan(ch)?, outline))
        });
        let glyph = match found {
            Some((plan, outline)) => {
                let (dx, advance) = proportional(ch, &outline);
                SubsetGlyph::planned(if dx == 0.0 { plan } else { plan.respaced(dx, advance) })
            }
            None if ch.is_whitespace() => SubsetGlyph::empty(0.25),
            None => return Ok(None),
        };
        glyphs.insert(ch, glyph);
    }
    let Some(lead) = faces.get(if hebrew { 0 } else { single }) else { return Ok(None) };
    let Some((names, widths, codes)) = embed_chars(doc, fonts_res, &Style::of(lead), &chars, &glyphs, max_glyphs)? else { return Ok(None) };
    Ok(Some(Type3Fallback { family: lead.family.clone(), label: format!("{} (bundled)", lead.family), names, widths, codes }))
}

fn refused(family: &str) -> EditError {
    EditError::Invalid(format!(
        "{family} is installed here, but its licence (OS/2 fsType) does not allow embedding it in a PDF; install an embeddable version or choose another font"
    ))
}

/// A resource name in `fonts_res` for the font object `font`: the one it has there, else a new one.
fn name_font(fonts_res: &mut Dict, font: ObjRef) -> String {
    if let Some((name, _)) = fonts_res.iter().find(|(_, v)| v.as_ref() == Some(font)) {
        return String::from_utf8_lossy(name).into_owned();
    }
    let mut name = PREFIX.to_string();
    let mut suffix = 0usize;
    while fonts_res.contains(name.as_bytes()) {
        suffix = suffix.saturating_add(1);
        name = format!("{PREFIX}{suffix}");
    }
    fonts_res.set(name.as_bytes().to_vec(), Object::Ref(font));
    name
}

/// Decides, for each character, the code that shows it, and builds the programs that need building.
/// `Ok(None)` when the characters need more fonts than one edit may use.
fn arrange(
    found: &[Candidate],
    style: &Style,
    chars: &[char],
    glyphs: &HashMap<char, SubsetGlyph>,
    per_font: usize,
) -> Result<Option<Arranged>, Failure> {
    let mut assignment: HashMap<char, Assigned> = HashMap::new();
    let mut pending: Vec<char> = Vec::new();
    for &ch in chars {
        let Some(glyph) = glyphs.get(&ch) else { return Ok(None) };
        let text = ch.to_string();
        let old = found.iter().enumerate().find_map(|(ci, c)| {
            (1..=c.embedded.existing.codes()).find_map(|code| {
                let same = c.embedded.texts.get(code - 1) == Some(&text)
                    && c.embedded.existing.advance_em(code).is_some_and(|a| (a - glyph.advance).abs() <= ADVANCE_TOLERANCE);
                same.then_some(Assigned::Old { candidate: ci, code })
            })
        });
        match old {
            Some(a) => {
                assignment.insert(ch, a);
            }
            None => pending.push(ch),
        }
    }
    let mut work: Vec<Work> = Vec::new();
    let mut rest = pending.as_slice();
    for (ci, c) in found.iter().enumerate() {
        let take = if c.editable { c.embedded.existing.room().min(rest.len()) } else { 0 };
        if take == 0 {
            continue;
        }
        let (now, later) = rest.split_at(take);
        rest = later;
        let planned: Vec<SubsetGlyph> = now.iter().filter_map(|ch| glyphs.get(ch).copied()).collect();
        let built = subset::extend(&c.embedded.existing, style, &planned)?;
        for (k, ch) in now.iter().enumerate() {
            assignment.insert(*ch, Assigned::New { work: work.len(), code: c.embedded.existing.codes() + k + 1 });
        }
        work.push(Work::Extend { candidate: ci, chars: now.to_vec(), built });
    }
    for group in rest.chunks(per_font.clamp(1, subset::MAX_CODES)) {
        let planned: Vec<SubsetGlyph> = group.iter().filter_map(|ch| glyphs.get(ch).copied()).collect();
        let built = subset::subset_as(style, Layout::Simple, &planned)?;
        for (k, ch) in group.iter().enumerate() {
            assignment.insert(*ch, Assigned::New { work: work.len(), code: k + 1 });
        }
        work.push(Work::New { chars: group.to_vec(), built });
    }
    // Fonts the edit uses: candidates that serve characters, and new ones.
    let used: HashSet<(bool, usize)> = assignment
        .values()
        .map(|a| match a {
            Assigned::Old { candidate, .. } => (true, *candidate),
            Assigned::New { work, .. } => (false, *work),
        })
        .collect();
    if used.len() > MAX_FONTS {
        return Ok(None);
    }
    Ok(Some((assignment, work)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pdfcraft_cos::{Document, SaveOptions, write_incremental};
    use skrifa::MetadataProvider;

    use crate::text;

    /// A page with one line set in a subset font nothing on a machine has installed, which holds
    /// only `a` and `b`.
    pub(super) fn page() -> Document {
        page_in(
            "<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+Mystery /FirstChar 97 /LastChar 98 /Widths [500 520] /Encoding /WinAnsiEncoding >>",
            &[],
        )
    }

    /// [`page`] with its font (object 5) given, and `more` objects from 6 on.
    fn page_in(font: &str, more: &[&str]) -> Document {
        let content = "BT /F1 12 Tf 72 700 Td (ab) Tj ET";
        let mut objs: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            font.into(),
        ];
        objs.extend(more.iter().map(|o| o.to_string()));
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        Document::open(Arc::new(out)).unwrap()
    }

    fn models_fetched() -> bool {
        let found = pdfcraft_fonts::faces::look_alike_dirs().iter().any(|d| {
            ["lookalike-naskharabic.ttf", "lookalike-bizudpgothic-regular.ttf", "lookalike-sansdevanagari.ttf"].iter().all(|f| d.join(f).is_file())
        });
        if !found {
            eprintln!("skipped: the look-alike fonts are not fetched (cargo xtask models, or set PDFCRAFT_MODELS)");
        }
        found
    }

    #[test]
    fn a_line_of_four_scripts_is_drawn_by_one_embedded_font_with_a_face_per_script() {
        if !models_fetched() {
            return;
        }
        let text_in = "Hello مرحبا 你好 नमस्ते";
        let mut doc = page();
        let edit = text::replace_line(&mut doc, 0, 0, text_in).expect("a mixed-script line can be edited");
        let label = edit.substituted.expect("the missing glyphs come from a fallback");
        for family in ["Noto Sans", "Noto Naskh Arabic", "BIZ UDPGothic", "Noto Sans Devanagari"] {
            assert!(label.contains(family), "{label}");
        }
        assert!(label.ends_with("(look-alike)"), "{label}");
        // One embedded TrueType subset holds every glyph, drawn with real outlines, and each has a width.
        let bytes = write_incremental(&doc, &SaveOptions::default()).expect("saves");
        let doc = Document::open(Arc::new(bytes)).unwrap();
        let fonts = page_fonts(&doc);
        assert!(!fonts.values().any(|d| d.name(b"Subtype") == Some(&b"Type3"[..])), "no Type 3 font");
        let embedded: Vec<_> = fonts.iter().filter(|(k, d)| k.starts_with(b"PCEd") && d.name(b"Subtype") == Some(&b"TrueType"[..])).collect();
        assert_eq!(embedded.len(), 1, "one fallback font for the line");
        let (name, font) = embedded[0];
        assert!(name.starts_with(b"PCEdGlyphs"));
        assert_eq!(pdfcraft_fonts::subset::audit(&doc, font), Vec::<String>::new(), "the PDF/A checks");
        let program = pdfcraft_fonts::pdf::embedded_sfnt(&doc, font).expect("the program is embedded");
        let sfnt = skrifa::FontRef::new(&program).unwrap();
        let outlines = sfnt.outline_glyphs();
        let m = pdfcraft_fonts::pdf::Metrics::from_dict(&doc, font);
        let last = font.get(b"LastChar").and_then(|o| o.as_f64()).unwrap() as u32;
        let mut shown = std::collections::BTreeSet::new();
        for code in 1..=last {
            let c: String = m.text_of(code).unwrap().into_owned();
            assert_eq!(ink(&outlines, code), !c.trim().is_empty(), "{c:?} has an outline");
            // Marks (a virama) take no room; everything else does.
            assert!(m.width(code) > 0.0 || c.chars().all(|c| ('\u{900}'..='\u{97f}').contains(&c)), "{c:?} has a width");
            shown.extend(c.chars());
        }
        // Arabic is shown in its joining forms (presentation forms), the rest as typed.
        let arabic = |c: &char| ('\u{600}'..='\u{6ff}').contains(c);
        assert!(text_in.chars().filter(|c| !c.is_whitespace() && !arabic(c)).all(|c| shown.contains(&c)), "{shown:?}");
        assert_eq!(shown.iter().filter(|c| ('\u{fe70}'..='\u{feff}').contains(*c)).count(), 5, "{shown:?}");
        // Copy and search read the Chinese and the Hindi back.
        let read: String = text::text_lines(&doc, 0).unwrap().iter().map(|l| l.text.clone()).collect::<Vec<_>>().join(" ");
        assert!(read.contains("你好") && read.contains("नमस्ते") && read.contains("Hello"), "{read}");
    }

    /// Counts the points an outline draws.
    struct Count(usize);

    impl skrifa::outline::OutlinePen for Count {
        fn move_to(&mut self, _: f32, _: f32) {
            self.0 += 1;
        }
        fn line_to(&mut self, _: f32, _: f32) {
            self.0 += 1;
        }
        fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {
            self.0 += 2;
        }
        fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {
            self.0 += 3;
        }
        fn close(&mut self) {}
    }

    /// Whether glyph `gid` draws an outline.
    fn ink(outlines: &skrifa::outline::OutlineGlyphCollection, gid: u32) -> bool {
        let mut n = Count(0);
        outlines.get(skrifa::GlyphId::new(gid)).is_some_and(|o| o.draw(skrifa::instance::Size::unscaled(), &mut n).is_ok()) && n.0 > 2
    }

    /// The page's fonts by resource name, resolved.
    fn page_fonts(doc: &Document) -> std::collections::BTreeMap<Vec<u8>, pdfcraft_cos::Dict> {
        let page = &pdfcraft_model::pages(doc)[0];
        let res = doc.resolve(page.dict.get(b"Resources").unwrap());
        let fonts = doc.resolve(res.as_dict().unwrap().get(b"Font").unwrap()).as_dict().unwrap().clone();
        fonts.iter().filter_map(|(k, v)| Some((k.clone(), doc.resolve(v).as_dict()?.clone()))).collect()
    }

    fn inter_bytes() -> Vec<u8> {
        std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts/Inter-Regular.ttf")).unwrap()
    }

    pub(super) fn inter(source: pdfcraft_fonts::faces::Source) -> pdfcraft_fonts::faces::Face {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts/Inter-Regular.ttf");
        pdfcraft_fonts::faces::Face::from_file(&path, "Inter", source).unwrap()
    }

    pub(super) fn read_back(doc: &Document) -> String {
        text::text_lines(doc, 0).unwrap().iter().map(|l| l.text.clone()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_missing_glyph_is_drawn_from_an_embedded_truetype_subset_that_copies_as_text() {
        // Inter stands in as the installed original: "c", "d" and "é" come from it (the subset has
        // only a and b), and the whole replacement is shown in one embedded subset of it.
        pdfcraft_fonts::faces::override_on_this_thread(Some(inter(pdfcraft_fonts::faces::Source::Installed)));
        let mut doc = page();
        let edit = text::replace_line(&mut doc, 0, 0, "abcdé");
        pdfcraft_fonts::faces::override_on_this_thread(None);
        assert_eq!(edit.unwrap().substituted.as_deref(), Some("Inter (installed)"));
        let bytes = write_incremental(&doc, &SaveOptions::default()).expect("saves");
        let doc = Document::open(Arc::new(bytes)).unwrap();
        let fonts = page_fonts(&doc);
        assert!(!fonts.values().any(|d| d.name(b"Subtype") == Some(&b"Type3"[..])), "no Type 3 font");
        let font = fonts.get(&b"PCEdGlyphs"[..]).expect("the fallback font");
        assert_eq!(pdfcraft_fonts::subset::audit(&doc, font), Vec::<String>::new(), "the PDF/A checks");
        assert_eq!(font.name(b"Subtype"), Some(&b"TrueType"[..]));
        let base = String::from_utf8_lossy(font.name(b"BaseFont").unwrap()).into_owned();
        assert!(base.ends_with("+Inter-Regular"), "{base}");
        let descriptor = doc.resolve(font.get(b"FontDescriptor").unwrap()).as_dict().unwrap().clone();
        assert!(descriptor.get(b"FontFile2").is_some());
        // The program holds .notdef, the five codes and é's components, hinted as Inter is.
        let program = pdfcraft_fonts::pdf::embedded_sfnt(&doc, font).unwrap();
        let sfnt = skrifa::FontRef::new(&program).unwrap();
        assert!(sfnt.table_data(skrifa::Tag::new(b"fpgm")).is_some());
        assert!(program.len() < 20_000, "{} bytes", program.len());
        let outlines = sfnt.outline_glyphs();
        assert!((1..=5).all(|g| ink(&outlines, g)));
        // The widths agree with the program, and the text reads back.
        let m = pdfcraft_fonts::pdf::Metrics::from_dict(&doc, font);
        let codes = m.encode("abcdé").unwrap();
        assert_eq!(m.decode(&codes), "abcdé");
        assert_eq!(read_back(&doc), "abcdé");
        // The edited line can be edited again.
        let mut doc = doc;
        pdfcraft_fonts::faces::override_on_this_thread(Some(inter(pdfcraft_fonts::faces::Source::Installed)));
        let again = text::replace_line(&mut doc, 0, 0, "abcdé dé");
        pdfcraft_fonts::faces::override_on_this_thread(None);
        again.unwrap();
        assert_eq!(read_back(&doc), "abcdé dé");
    }

    #[test]
    fn an_installed_font_that_forbids_embedding_is_refused_not_embedded() {
        let bytes = inter_bytes();
        let os2 = {
            let font = skrifa::FontRef::new(&bytes).unwrap();
            font.table_directory.table_records().iter().find(|r| r.tag() == skrifa::Tag::new(b"OS/2")).unwrap().offset() as usize
        };
        for fs_type in [0x0002u16, 0x0004, 0x0100, 0x0200] {
            let mut patched = bytes.clone();
            patched[os2 + 8..os2 + 10].copy_from_slice(&fs_type.to_be_bytes());
            let path = std::env::temp_dir().join(format!("pdfcraft-edit-fstype-{fs_type:04x}-{}.ttf", std::process::id()));
            std::fs::write(&path, &patched).unwrap();
            let face = pdfcraft_fonts::faces::Face::from_file(&path, "Inter", pdfcraft_fonts::faces::Source::Installed).unwrap();
            pdfcraft_fonts::faces::override_on_this_thread(Some(face));
            let mut doc = page();
            let before = doc.object_numbers().len();
            let edit = text::replace_line(&mut doc, 0, 0, "abcd");
            pdfcraft_fonts::faces::override_on_this_thread(None);
            let _ = std::fs::remove_file(&path);
            let err = edit.expect_err("a restricted font is not embedded, as a subset or as outlines");
            assert!(err.to_string().contains("fsType"), "{fs_type:#06x}: {err}");
            assert_eq!(doc.object_numbers().len(), before, "nothing was added");
        }
    }

    #[test]
    fn a_look_alike_with_other_metrics_is_embedded_with_the_originals_advances() {
        // Inter as a look-alike that isn't metric-compatible: the glyphs are drawn (fitted to the
        // original's 500/520 advances for a and b) into a 2000-unit program whose hmtx agrees.
        pdfcraft_fonts::faces::override_on_this_thread(Some(inter(pdfcraft_fonts::faces::Source::Installed).as_look_alike()));
        let mut doc = page();
        let edit = text::replace_line(&mut doc, 0, 0, "abz");
        pdfcraft_fonts::faces::override_on_this_thread(None);
        assert_eq!(edit.unwrap().substituted.as_deref(), Some("Inter (look-alike)"));
        let fonts = page_fonts(&doc);
        let font = fonts.get(&b"PCEdGlyphs"[..]).unwrap();
        let widths: Vec<f64> = font.get(b"Widths").unwrap().as_array().unwrap().iter().filter_map(|w| w.as_f64()).collect();
        assert_eq!(&widths[..2], &[500.0, 520.0]);
        let program = pdfcraft_fonts::pdf::embedded_sfnt(&doc, font).unwrap();
        let sfnt = skrifa::FontRef::new(&program).unwrap();
        let hm = sfnt.glyph_metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
        for (i, w) in widths.iter().enumerate() {
            assert_eq!(f64::from(hm.advance_width(skrifa::GlyphId::new(i as u32 + 1)).unwrap()) / 2.0, *w);
        }
        assert_eq!(read_back(&doc), "abz");
    }

    #[test]
    fn a_missing_glyph_comes_from_the_look_alike_at_the_weight_and_slant_of_the_font() {
        if !models_fetched() {
            return;
        }
        // pdf.js issue7101: a HelveticaNeue-Medium heading whose descriptor says /FontWeight 400
        // got Arimo at its default (regular) instance; abbreviations and slant come from the name.
        for (base, want_name, want_weight, italic) in [
            ("HelveticaNeue-Medium", "Arimo-Medium", 500, false),
            ("HelveticaNeueLTStd-BdIt", "Arimo-BoldItalic", 700, true),
            ("HelveticaNeueLTPro-45Lt", "Arimo-Regular", 400, false),
            ("Helvetica-Bold", "Arimo-Bold", 700, false),
        ] {
            let font = format!(
                "<< /Type /Font /Subtype /TrueType /BaseFont /ABCDEF+{base} /FirstChar 97 /LastChar 98 /Widths [556 556] /Encoding /WinAnsiEncoding /FontDescriptor 6 0 R >>"
            );
            let descriptor = format!(
                "<< /Type /FontDescriptor /FontName /ABCDEF+{base} /Flags 32 /FontWeight 400 /StemV 116 /ItalicAngle 0 /Ascent 714 /Descent -182 /CapHeight 714 /FontBBox [0 -200 1000 900] >>"
            );
            let mut doc = page_in(&font, &[&descriptor]);
            let edit = text::replace_line(&mut doc, 0, 0, "abÅ").unwrap_or_else(|e| panic!("{base}: {e}"));
            assert!(edit.substituted.as_deref().is_some_and(|s| s.contains("Arimo")), "{base}: {:?}", edit.substituted);
            let fonts = page_fonts(&doc);
            let font = fonts.get(&b"PCEdGlyphs"[..]).unwrap();
            let name = String::from_utf8_lossy(font.name(b"BaseFont").unwrap()).into_owned();
            assert!(name.ends_with(&format!("+{want_name}")), "{base}: {name}");
            let descriptor = doc.resolve(font.get(b"FontDescriptor").unwrap()).as_dict().unwrap().clone();
            assert_eq!(descriptor.get(b"FontWeight").and_then(|w| w.as_f64()), Some(f64::from(want_weight)), "{base}");
            let angle = descriptor.get(b"ItalicAngle").and_then(|a| a.as_f64()).unwrap_or(0.0);
            assert_eq!(angle != 0.0, italic, "{base}: {angle}");
            assert_eq!(read_back(&doc), "abÅ", "{base}");
        }
    }

    #[test]
    fn a_line_in_one_script_still_gets_that_script_s_single_face() {
        if !models_fetched() {
            return;
        }
        for (text_in, family) in [("مرحبا", "Noto Naskh Arabic"), ("你好", "BIZ UDPGothic"), ("नमस्ते", "Noto Sans Devanagari")] {
            let mut doc = page();
            let label = text::replace_line(&mut doc, 0, 0, text_in).unwrap().substituted.unwrap();
            assert_eq!(label, format!("{family} (look-alike)"), "{text_in}");
        }
    }

    #[test]
    fn a_character_no_face_has_is_a_clear_error_not_a_panic() {
        if !models_fetched() {
            return;
        }
        let mut doc = page();
        // U+E000 (private use) has a glyph in no face: the line falls back as before.
        let outcome = text::replace_line(&mut doc, 0, 0, "Hello \u{e000} مرحبا");
        if let Ok(edit) = outcome {
            assert!(edit.substituted.is_none_or(|s| !s.contains("Naskh")), "no face can show the whole line");
        }
    }
}

#[cfg(test)]
mod reuse_tests;
