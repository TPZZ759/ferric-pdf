//! A font's weight and slant, from what a PDF says about it.
//!
//! When an edit needs a face the document's own font can't stand in for (a missing glyph, a
//! complex script), the face is picked by family and style. The style comes from, best first:
//!
//! 1. the font's name: a weight word (`Thin` … `Light`, `Book`, `Regular`, `Medium`, `Semibold`,
//!    `Demi`, `Bold`, `Heavy`, `Black`), a foundry abbreviation (`Lt`, `Md`, `Sb`, `Bd`, `Hv`, `Blk`,
//!    URW's `Regu`/`Medi`), or a Univers-style number (`HelveticaNeue-65Medium`,
//!    `UniversLTStd-55Roman`: the tens give the weight, an even unit digit an oblique),
//!    [`named_style`];
//! 2. the embedded font program: the OS/2 `usWeightClass` of a TrueType or OpenType program, the
//!    `Weight` string of a CFF or Type 1 program ([`program_weight`]);
//! 3. the descriptor's `/FontWeight`;
//! 4. its `/ForceBold` flag; its `/StemV` only for a font whose name tells nothing (producers write
//!    StemV values from 0 to 800 for regular faces, so it is no more than a hint).
//!
//! A producer that writes `/FontWeight 400` for every face (pdf.js issue7101's
//! `HelveticaNeue-Medium`) is overruled by the name or the program.

/// What a font's name says about its style.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NamedStyle {
    /// Weight from 100 (thin) to 900 (black), when the name gives one.
    pub weight: Option<f64>,
    /// Whether the name says italic or oblique.
    pub italic: bool,
}

/// Words naming a weight, longest first so that `ExtraBold` is not read as `Bold`.
const WORDS: &[(&str, f64)] = &[
    ("extrablack", 900.0),
    ("ultrablack", 900.0),
    ("extrabold", 800.0),
    ("ultrabold", 800.0),
    ("extralight", 200.0),
    ("ultralight", 200.0),
    ("ultrathin", 100.0),
    ("extrathin", 100.0),
    ("semibold", 600.0),
    ("demibold", 600.0),
    ("semilight", 350.0),
    ("hairline", 100.0),
    ("regular", 400.0),
    ("medium", 500.0),
    ("normal", 400.0),
    ("heavy", 800.0),
    ("black", 900.0),
    ("light", 300.0),
    ("roman", 400.0),
    ("thin", 100.0),
    ("book", 350.0),
    ("bold", 700.0),
    ("demi", 600.0),
];

/// Abbreviations foundries use in PostScript names, matched as whole name parts
/// (`HelveticaNeueLTStd-MdIt` is `Md` and `It`).
const ABBREVIATIONS: &[(&str, f64)] = &[
    ("xlt", 200.0),
    ("xlight", 200.0),
    ("lt", 300.0),
    ("lig", 300.0),
    ("ligh", 300.0),
    ("lght", 300.0),
    ("bk", 350.0),
    ("rg", 400.0),
    ("reg", 400.0),
    ("regu", 400.0),
    ("rom", 400.0),
    ("roma", 400.0),
    ("md", 500.0),
    ("med", 500.0),
    ("medi", 500.0),
    ("sb", 600.0),
    ("sbd", 600.0),
    ("sbold", 600.0),
    ("smbd", 600.0),
    ("smbold", 600.0),
    ("db", 600.0),
    ("dm", 600.0),
    ("dmbd", 600.0),
    ("bd", 700.0),
    ("bol", 700.0),
    ("xb", 800.0),
    ("xbd", 800.0),
    ("xbold", 800.0),
    ("eb", 800.0),
    ("exb", 800.0),
    ("exbd", 800.0),
    ("hv", 800.0),
    ("hvy", 800.0),
    ("bl", 900.0),
    ("blk", 900.0),
    ("blck", 900.0),
];

/// Name parts that say italic.
const ITALIC: &[&str] = &["italic", "ital", "it", "obl", "obli", "oblique", "slanted", "inclined", "kursiv"];

/// Lower case without spaces, hyphens, commas or underscores.
fn fold(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, ' ' | '-' | ',' | '_')).flat_map(char::to_lowercase).collect()
}

/// A `/BaseFont` without its subset tag (`ABCDEF+`).
fn untagged(base_font: &str) -> &str {
    match base_font.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()) => rest,
        _ => base_font,
    }
}

/// The parts of a style string: words at capitals and separators, digit runs on their own
/// (`65MdIt` → `65`, `md`, `it`; `BoldItalicMT` → `bold`, `italic`, `mt`).
fn parts(style: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut prev: Option<char> = None;
    for c in style.chars().take(256) {
        if !c.is_alphanumeric() {
            prev = None;
            continue;
        }
        let new_part = match prev {
            None => true,
            Some(p) => {
                p.is_ascii_digit() != c.is_ascii_digit()
                    // A capital after a small letter starts a word ("BoldItalic"); a run of
                    // capitals stays one part ("MT").
                    || c.is_uppercase() && p.is_lowercase()
            }
        };
        if new_part || out.is_empty() {
            out.push(String::new());
        }
        if let Some(last) = out.last_mut() {
            last.extend(c.to_lowercase());
        }
        prev = Some(c);
    }
    out
}

/// How a family numbers its weights (`55 Roman`, `65 Medium`), by the tens digit.
fn numbered_weight(family: &str, tens: u32) -> Option<f64> {
    // Helvetica Neue and Avenir: 25 ultra light … 55 roman, 65 medium, 75 bold, 85 heavy, 95 black.
    let neue: [f64; 8] = [100.0, 200.0, 300.0, 400.0, 500.0, 700.0, 800.0, 900.0];
    // Univers and Frutiger: 45 light, 55 roman, 65 bold, 75 black, 85 extra black.
    let univers: [f64; 8] = [100.0, 200.0, 300.0, 400.0, 700.0, 900.0, 900.0, 900.0];
    let table = if ["helvetica", "helvneue", "avenir"].iter().any(|f| family.contains(f)) {
        neue
    } else if ["univers", "frutiger"].iter().any(|f| family.contains(f)) {
        univers
    } else {
        return None;
    };
    table.get(usize::try_from(tens.checked_sub(2)?).ok()?).copied()
}

/// A weight word at the very end of `name` (no separator before it): `SegoeUISemibold`,
/// `ArialBlack`. Only whole words, never abbreviations, and never the whole name.
fn word_at_end(name: &str) -> Option<f64> {
    WORDS.iter().find(|(w, _)| name.len() > w.len() + 2 && name.ends_with(w)).map(|(_, v)| *v)
}

/// The weight and slant a font's name gives (see the module documentation).
pub fn named_style(base_font: &str) -> NamedStyle {
    let name = untagged(base_font);
    let folded = fold(name);
    let mut italic = ["italic", "oblique", "slanted"].iter().any(|w| folded.contains(w));
    let (family, style) = match name.split_once(['-', ',']) {
        Some((family, style)) => (fold(family), Some(style)),
        None => (folded.clone(), None),
    };
    let mut weight;
    let mut number: Option<(u32, u32)> = None;
    match style {
        Some(style) => {
            let parts = parts(style);
            let joined: String = parts.concat();
            // Compound words first ("ExtraBold"), then abbreviations as whole parts ("Sbold" is
            // not "Bold"), then the other words.
            let word = |compound: bool| WORDS.iter().filter(|(w, _)| (w.len() >= 8) == compound).find(|(w, _)| joined.contains(w)).map(|(_, v)| *v);
            weight =
                word(true).or_else(|| parts.iter().find_map(|p| ABBREVIATIONS.iter().find(|(a, _)| a == p).map(|(_, v)| *v))).or_else(|| word(false));
            italic |= parts.iter().any(|p| ITALIC.contains(&p.as_str()));
            number = parts.iter().find_map(|p| two_digits(p));
        }
        None => {
            // Without a separator only whole words at the end count: strip an italic word, the
            // `MT`/`PS` of Monotype names and a width word, then look for a weight word.
            let mut rest = folded.as_str();
            for suffix in ["psmt", "mt", "ps", "italic", "oblique", "it", "condensed", "narrow"] {
                if rest.len() > suffix.len() + 2
                    && let Some(r) = rest.strip_suffix(suffix)
                {
                    italic |= matches!(suffix, "italic" | "oblique") || suffix == "it" && word_at_end(r).is_some();
                    rest = r;
                }
            }
            weight = word_at_end(rest);
        }
    }
    // A Univers-style number: in the style part, or right after the family ("Frutiger55Roman").
    if number.is_none() {
        number = family_number(&family);
    }
    if let Some((tens, units)) = number
        && let Some(w) = numbered_weight(&family, tens)
    {
        weight = weight.or(Some(w));
        italic |= units % 2 == 0;
    }
    // URW's Nimbus Roman calls its bold "Medium" (`NimbusRomNo9L-Medi`, the Times-Bold clone).
    if family.starts_with("nimbusrom") && weight == Some(500.0) {
        weight = Some(700.0);
    }
    NamedStyle { weight, italic }
}

/// A two-digit part `d u` with `d` from 2 to 9: (tens, units).
fn two_digits(part: &str) -> Option<(u32, u32)> {
    let mut chars = part.chars();
    let (a, b) = (chars.next()?.to_digit(10)?, chars.next()?.to_digit(10)?);
    (chars.next().is_none() && (2..=9).contains(&a)).then_some((a, b))
}

/// The first two-digit number in a folded family name, after its letters ("frutiger55roman").
fn family_number(family: &str) -> Option<(u32, u32)> {
    let start = family.find(|c: char| c.is_ascii_digit())?;
    let digits: String = family.get(start..)?.chars().take_while(char::is_ascii_digit).collect();
    if start == 0 {
        return None;
    }
    two_digits(&digits)
}

/// A weight from a weight name as font programs write it (`Medium`, `Bold`, `SemiBold`).
pub fn weight_of_word(word: &str) -> Option<f64> {
    let f = fold(word);
    WORDS.iter().find(|(w, _)| f.contains(w)).map(|(_, v)| *v).or_else(|| ABBREVIATIONS.iter().find(|(a, _)| *a == f).map(|(_, v)| *v))
}

/// The weight class (100 to 900) an embedded font program states: the OS/2 table's
/// `usWeightClass` of a TrueType or OpenType program, the Top DICT `Weight` of a bare CFF program,
/// or the `/Weight` entry of a Type 1 program's font info. `None` when it states none or something
/// out of range.
pub fn program_weight(program: &[u8]) -> Option<f64> {
    use skrifa::raw::TableProvider as _;
    if let Ok(font) = skrifa::FontRef::from_index(program, 0) {
        let class = f64::from(font.os2().ok()?.us_weight_class());
        // Some old fonts give the class from 1 to 9.
        let class = if (1.0..=9.0).contains(&class) { class * 100.0 } else { class };
        return (1.0..=1000.0).contains(&class).then_some(class.clamp(100.0, 900.0));
    }
    if program.first() == Some(&1) {
        // A bare CFF program (`/FontFile3 /Type1C` or `/CIDFontType0C`): major version 1.
        let cff = skrifa::raw::ps::cff::CffFontRef::new_cff(program, 0, None).ok()?;
        return weight_of_word(cff.metadata()?.weight()?);
    }
    type1_weight(program)
}

/// The `/Weight (Bold)` of a Type 1 program's clear-text part (its first 64 KiB).
fn type1_weight(program: &[u8]) -> Option<f64> {
    let head = program.get(..program.len().min(65_536))?;
    let at = head.windows(8).position(|w| w == b"/Weight ")?;
    let rest = head.get(at + 8..)?;
    let open = rest.iter().take(8).position(|&b| b == b'(')?;
    let rest = rest.get(open + 1..)?;
    let close = rest.iter().take(64).position(|&b| b == b')')?;
    weight_of_word(std::str::from_utf8(rest.get(..close)?).ok()?)
}

/// Area and perimeter of glyph outlines, flattened: what [`stroke_of`] estimates a stroke's
/// thickness from (twice the area over the perimeter: a stroke of width `w` and length `l` has area
/// `w l` and perimeter about `2 l`).
#[derive(Default)]
pub(crate) struct InkPen {
    area: f64,
    perimeter: f64,
    start: (f64, f64),
    at: (f64, f64),
    contour_area: f64,
}

impl InkPen {
    fn segment(&mut self, to: (f64, f64)) {
        let (x0, y0) = self.at;
        self.contour_area += x0 * to.1 - to.0 * y0;
        self.perimeter += (to.0 - x0).hypot(to.1 - y0);
        self.at = to;
    }

    fn close_contour(&mut self) {
        if self.at != self.start {
            self.segment(self.start);
        }
        // Outer contours and holes wind opposite ways: their signed areas add up to the ink.
        self.area += self.contour_area / 2.0;
        self.contour_area = 0.0;
    }

    /// (ink area, perimeter) of everything drawn, in font units.
    pub(crate) fn finish(mut self) -> (f64, f64) {
        self.close_contour();
        (self.area.abs(), self.perimeter)
    }
}

impl skrifa::outline::OutlinePen for InkPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close_contour();
        self.start = (f64::from(x), f64::from(y));
        self.at = self.start;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.segment((f64::from(x), f64::from(y)));
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (x0, y0) = self.at;
        let [cx, cy, x, y] = [cx, cy, x, y].map(f64::from);
        for i in 1..=8 {
            let t = f64::from(i) / 8.0;
            let u = 1.0 - t;
            self.segment((u * u * x0 + 2.0 * u * t * cx + t * t * x, u * u * y0 + 2.0 * u * t * cy + t * t * y));
        }
    }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        let (x0, y0) = self.at;
        let [c0x, c0y, c1x, c1y, x, y] = [c0x, c0y, c1x, c1y, x, y].map(f64::from);
        for i in 1..=8 {
            let t = f64::from(i) / 8.0;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            self.segment((a * x0 + b * c0x + c * c1x + d * x, a * y0 + b * c0y + c * c1y + d * y));
        }
    }
    fn close(&mut self) {
        self.close_contour();
    }
}

/// Glyphs looked at to estimate a program's stroke.
const STROKE_GLYPHS: u32 = 400;
/// Glyphs with ink needed for an estimate.
const STROKE_MIN_GLYPHS: usize = 4;

/// The thickness of a font's strokes in em (about 0.08 for a regular text face, 0.14 for a bold
/// one), from glyph outlines drawn by `draw` (glyph ids from 1 below `glyphs`, font units, `false`
/// for a glyph it can't draw) at `upem` units to the em: twice the ink area over the perimeter,
/// summed over the glyphs with ink. `None` with fewer than [`STROKE_MIN_GLYPHS`] of them.
pub(crate) fn stroke_of(upem: f64, glyphs: u32, mut draw: impl FnMut(u32, &mut InkPen) -> bool) -> Option<f64> {
    if !(upem.is_finite() && upem >= 16.0) {
        return None;
    }
    let (mut area, mut perimeter, mut inked) = (0.0, 0.0, 0usize);
    for gid in 1..glyphs.min(STROKE_GLYPHS) {
        let mut pen = InkPen::default();
        if !draw(gid, &mut pen) {
            continue;
        }
        let (a, p) = pen.finish();
        // Specks (a period's dot) say little about the strokes; broken outlines nothing.
        if !(a.is_finite() && p.is_finite()) || p < upem * 0.5 || a <= 0.0 {
            continue;
        }
        area += a;
        perimeter += p;
        inked += 1;
    }
    (inked >= STROKE_MIN_GLYPHS && perimeter > 0.0).then(|| 2.0 * area / perimeter / upem)
}

/// The stroke thickness ([`stroke_of`]) of an embedded font program: TrueType or OpenType, a bare
/// CFF program, or Type 1.
pub fn program_stroke(program: &[u8]) -> Option<f64> {
    use skrifa::MetadataProvider as _;
    use skrifa::raw::TableProvider as _;
    if let Ok(font) = skrifa::FontRef::from_index(program, 0) {
        let upem = f64::from(font.head().ok()?.units_per_em());
        let outlines = font.outline_glyphs();
        let count = font.maxp().map(|m| u32::from(m.num_glyphs())).unwrap_or(0);
        let settings = || skrifa::outline::DrawSettings::unhinted(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
        return stroke_of(upem, count, |gid, pen| {
            let gid = skrifa::GlyphId::new(gid);
            crate::glyf_guard::drawable(&font, gid) && outlines.get(gid).is_some_and(|g| g.draw(settings(), pen).is_ok())
        });
    }
    if program.first() == Some(&1) {
        let cff = skrifa::raw::ps::cff::CffFontRef::new_cff(program, 0, None).ok()?;
        let upem = f64::from(cff.upem());
        let subfonts: Vec<_> = (0..cff.num_subfonts().min(64)).map(|i| cff.subfont(i, &[]).ok()).collect();
        return stroke_of(upem, cff.num_glyphs(), |gid, pen| {
            let gid = skrifa::GlyphId::new(gid);
            let Some(Some(sub)) = cff.subfont_index(gid).and_then(|i| subfonts.get(usize::from(i))) else { return false };
            cff.draw(sub, gid, &[], None, pen).is_ok()
        });
    }
    let t1 = skrifa::raw::ps::type1::Type1Font::new(program).ok()?;
    let upem = f64::from(t1.upem());
    stroke_of(upem, t1.num_glyphs(), |gid, pen| t1.draw(skrifa::GlyphId::new(gid), None, pen).is_ok())
}

/// The weight whose stroke is `target` on a curve of (weight, stroke) samples in increasing
/// weight, interpolated between them and held at its ends; `None` without two samples.
pub(crate) fn weight_for_stroke(samples: &[(f64, f64)], target: f64) -> Option<f64> {
    let [first, .., last] = samples else { return None };
    if !target.is_finite() {
        return None;
    }
    if target <= first.1 {
        return Some(first.0);
    }
    if target >= last.1 {
        return Some(last.0);
    }
    for pair in samples.windows(2) {
        let [(w0, s0), (w1, s1)] = pair else { continue };
        if (s0.min(*s1)..=s0.max(*s1)).contains(&target) {
            let t = if (s1 - s0).abs() > 1e-9 { (target - s0) / (s1 - s0) } else { 0.0 };
            return Some(w0 + t * (w1 - w0));
        }
    }
    Some(last.0)
}

/// The weight `/StemV` suggests, for a font nothing else describes: regular text faces have
/// stems near 70 to 100 (thousandths of an em), bold ones from about 130. Values outside 30 to
/// 300 are taken for noise.
pub fn stem_weight(stem_v: f64) -> Option<f64> {
    if !(30.0..=300.0).contains(&stem_v) {
        return None;
    }
    Some(if stem_v >= 140.0 {
        700.0
    } else if stem_v <= 50.0 {
        300.0
    } else {
        400.0
    })
}

/// The weight of a font: its name's, else its program's, else the descriptor's `/FontWeight`,
/// else bold for `/ForceBold` (flag 262144), else (for a name that says nothing about its family
/// either) what `/StemV` suggests, else 400. `descriptor_weight` and `stem_v` are 0 when absent;
/// `program` is asked only when needed.
pub fn resolve(base_font: &str, descriptor_weight: f64, stem_v: f64, flags: u32, program: impl FnOnce() -> Option<f64>) -> f64 {
    let finite = |v: f64| if v.is_finite() { v } else { 0.0 };
    let (descriptor_weight, stem_v) = (finite(descriptor_weight), finite(stem_v));
    if let Some(w) = named_style(base_font).weight {
        return w;
    }
    // `/FontWeight 400` is what many producers write for every face: look at the program then.
    if descriptor_weight > 0.0 && descriptor_weight != 400.0 {
        return descriptor_weight.clamp(100.0, 900.0);
    }
    if let Some(w) = program() {
        return w;
    }
    if descriptor_weight > 0.0 {
        return descriptor_weight;
    }
    if flags & 262_144 != 0 {
        return 700.0;
    }
    if opaque(base_font) {
        return stem_weight(stem_v).unwrap_or(400.0);
    }
    400.0
}

/// Whether a name says nothing about its face: `F1`, `TT9t00`, `CIDFont+F1`, `80000001-Identity-H`.
fn opaque(base_font: &str) -> bool {
    let name = untagged(base_font);
    let family = name.split(['-', ',', '+']).next().unwrap_or(name);
    let letters = family.chars().filter(char::is_ascii_alphabetic).count();
    letters < 4 || family.chars().filter(char::is_ascii_digit).count() * 2 >= family.chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_and_slants_are_read_from_a_matrix_of_names() {
        let n = |b: &str| named_style(b);
        for (name, weight, italic) in [
            // Words.
            ("HelveticaNeue-Thin", Some(100.0), false),
            ("HelveticaNeue-UltraLight", Some(200.0), false),
            ("Roboto-Light", Some(300.0), false),
            ("Gotham-Book", Some(350.0), false),
            ("SegoeUI-Semilight", Some(350.0), false),
            ("OpenSans-Regular", Some(400.0), false),
            ("Times-Roman", Some(400.0), false),
            ("NVSQNN+HelveticaNeue-Medium", Some(500.0), false),
            ("MyriadPro-Semibold", Some(600.0), false),
            ("MyriadPro-SemiboldIt", Some(600.0), true),
            ("AvenirNext-DemiBold", Some(600.0), false),
            ("Bookman-Demi", Some(600.0), false),
            ("Arial-BoldMT", Some(700.0), false),
            ("TimesNewRomanPS-BoldItalicMT", Some(700.0), true),
            ("Arial,BoldItalic", Some(700.0), true),
            ("Montserrat-ExtraBold", Some(800.0), false),
            ("Avenir-Heavy", Some(800.0), false),
            ("Arial-Black", Some(900.0), false),
            ("Roboto-BlackItalic", Some(900.0), true),
            ("Lato-Hairline", Some(100.0), false),
            // Abbreviations.
            ("HelveticaNeueLTStd-Lt", Some(300.0), false),
            ("HelveticaNeueLTStd-Bk", Some(350.0), false),
            ("ProximaNova-Rg", Some(400.0), false),
            ("HelveticaNeueLTStd-Md", Some(500.0), false),
            ("HelveticaNeueLTStd-MdIt", Some(500.0), true),
            ("ProximaNova-Sbold", Some(600.0), false),
            ("HelveticaNeueLTStd-Bd", Some(700.0), false),
            ("HelveticaNeueLTStd-BdCn", Some(700.0), false),
            ("HelveticaNeueLTStd-XBd", Some(800.0), false),
            ("HelveticaNeueLTStd-Hv", Some(800.0), false),
            ("HelveticaNeueLTStd-Blk", Some(900.0), false),
            ("NimbusSanL-Regu", Some(400.0), false),
            ("NimbusSanL-ReguItal", Some(400.0), true),
            ("URWChanceryL-MediItal", Some(500.0), true),
            ("TACTGM+NimbusRomNo9L-Medi", Some(700.0), false),
            ("URWBookmanL-Ligh", Some(300.0), false),
            ("URWPalladioL-Roma", Some(400.0), false),
            ("URWGothicL-DemiObli", Some(600.0), true),
            // Univers-style numbers, with or without the word.
            ("HelveticaNeue-65Medium", Some(500.0), false),
            ("HelveticaNeueLTPro-65Md", Some(500.0), false),
            ("HelveticaNeueLTPro-75Bd", Some(700.0), false),
            ("HelveticaNeueLTPro-55Roman", Some(400.0), false),
            ("HelveticaNeueLTPro-45Lt", Some(300.0), false),
            ("HelveticaNeueLTPro-56It", Some(400.0), true),
            ("HelveticaNeueLTPro-66MdIt", Some(500.0), true),
            ("HelveticaNeueLTPro-95Blk", Some(900.0), false),
            ("HelveticaNeueLTPro-65", Some(500.0), false),
            ("UniversLTStd-65", Some(700.0), false),
            ("Univers-55", Some(400.0), false),
            ("Frutiger55Roman", Some(400.0), false),
            ("Frutiger65Bold", Some(700.0), false),
            ("Frutiger75", Some(900.0), false),
            ("Avenir-85Heavy", Some(800.0), false),
            // Names without a separator: whole words at the end only.
            ("SegoeUISemibold", Some(600.0), false),
            ("SegoeUILight", Some(300.0), false),
            ("HelveticaNeueMedium", Some(500.0), false),
            ("ArialBlack", Some(900.0), false),
            ("Arial Black", Some(900.0), false),
            ("ArialBoldItalic", Some(700.0), true),
            ("CalibriLightItalic", Some(300.0), true),
            // Nothing about the weight.
            ("ArialMT", None, false),
            ("Calibri", None, false),
            ("Arial-ItalicMT", None, true),
            ("Lightning", None, false),
            ("Thinking", None, false),
            ("Mediumish", None, false),
            ("Blackadder", None, false),
            ("Helvetica-Narrow", None, false),
            ("Verdana-Italic", None, true),
            ("GQOTFJ+80000001-Identity-H", None, false),
            ("F1", None, false),
            ("", None, false),
        ] {
            assert_eq!(n(name), NamedStyle { weight, italic }, "{name}");
        }
    }

    #[test]
    fn the_name_then_the_program_then_the_descriptor_decide() {
        let none = || None;
        // issue7101: HelveticaNeue-Medium with `/FontWeight 400` is medium.
        assert_eq!(resolve("NVSQNN+HelveticaNeue-Medium", 400.0, 116.0, 32, none), 500.0);
        // The program's weight overrules a `/FontWeight 400` that every face of a file carries.
        assert_eq!(resolve("ABCDEF+Mystery", 400.0, 0.0, 32, || Some(600.0)), 600.0);
        assert_eq!(resolve("ABCDEF+Mystery", 0.0, 0.0, 32, || Some(300.0)), 300.0);
        // A descriptor weight other than 400 is taken as it is, without reading the program.
        assert_eq!(resolve("ABCDEF+Mystery", 700.0, 0.0, 32, || panic!("not read")), 700.0);
        assert_eq!(resolve("ABCDEF+Mystery", 1e9, 0.0, 32, none), 900.0);
        assert_eq!(resolve("ABCDEF+Mystery", 400.0, 0.0, 32, none), 400.0);
        // ForceBold.
        assert_eq!(resolve("ABCDEF+Mystery", 0.0, 0.0, 32 | 262_144, none), 700.0);
        // StemV only for an opaque name, and only within sensible values.
        assert_eq!(resolve("ABCDEF+OpenSans", 0.0, 190.0, 32, none), 400.0);
        assert_eq!(resolve("ArialMT", 0.0, 139.0, 32, none), 400.0);
        assert_eq!(resolve("MFKCOC+TT9t00", 0.0, 157.0, 32, none), 700.0);
        assert_eq!(resolve("CIDFont+F1", 0.0, 790.0, 32, none), 400.0);
        assert_eq!(resolve("F1", f64::NAN, f64::INFINITY, 0, none), 400.0);
    }

    #[test]
    fn program_weights_are_read_from_os2_cff_and_type1() {
        let inter = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts/Inter-Regular.ttf")).unwrap();
        assert_eq!(program_weight(&inter), Some(400.0));
        let type1 = b"%!PS-AdobeFont-1.0: Foo-Medium 001.000\n/FontInfo 9 dict dup begin\n/Weight (Medium) readonly def\nend readonly def\n";
        assert_eq!(program_weight(type1), Some(500.0));
        assert_eq!(program_weight(b"%!PS-AdobeFont-1.0\n/Weight (Bold) def"), Some(700.0));
        // Damaged or unknown programs state nothing, and never panic.
        for bad in [&b""[..], b"\x01", b"\x01\x00\x04\x02garbage", b"/Weight (", b"/Weight (Unknown)", b"\x00\x01\x00\x00\x00\x05"] {
            assert_eq!(program_weight(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn strokes_are_measured_from_outlines_and_mapped_to_weights() {
        // A square ring 100 units thick: area 1000² − 800², perimeter 4·1000 + 4·800.
        fn ring(pen: &mut InkPen) -> bool {
            use skrifa::outline::OutlinePen as _;
            pen.move_to(0.0, 0.0);
            pen.line_to(1000.0, 0.0);
            pen.line_to(1000.0, 1000.0);
            pen.line_to(0.0, 1000.0);
            pen.close();
            pen.move_to(100.0, 100.0);
            pen.line_to(100.0, 900.0);
            pen.line_to(900.0, 900.0);
            pen.line_to(900.0, 100.0);
            pen.close();
            true
        }
        let s = stroke_of(1000.0, 10, |_, pen| ring(pen)).unwrap();
        assert!((s - 2.0 * 360_000.0 / 7200.0 / 1000.0).abs() < 1e-9, "{s}");
        // Too few glyphs, nothing drawn, or a hostile em say nothing.
        assert_eq!(stroke_of(1000.0, 3, |_, pen| ring(pen)), None);
        assert_eq!(stroke_of(f64::NAN, 10, |_, pen| ring(pen)), None);
        assert_eq!(stroke_of(1000.0, 10, |_, _| false), None);
        // Inter (regular): a text face's stroke.
        let inter = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts/Inter-Regular.ttf")).unwrap();
        let s = program_stroke(&inter).unwrap();
        assert!((0.05..0.11).contains(&s), "{s}");
        assert_eq!(program_stroke(b"garbage"), None);
        assert_eq!(program_stroke(b"\x01\x00\x04\x01"), None);
        // The weight for a stroke, interpolated on the curve and held at its ends.
        let curve = [(400.0, 0.08), (700.0, 0.14)];
        assert_eq!(weight_for_stroke(&curve, 0.11), Some(550.0));
        assert_eq!(weight_for_stroke(&curve, 0.2), Some(700.0));
        assert_eq!(weight_for_stroke(&curve, 0.01), Some(400.0));
        assert_eq!(weight_for_stroke(&curve[..1], 0.1), None);
        assert_eq!(weight_for_stroke(&curve, f64::NAN), None);
    }

    #[test]
    fn weight_words_of_programs() {
        assert_eq!(weight_of_word("Medium"), Some(500.0));
        assert_eq!(weight_of_word("SemiBold"), Some(600.0));
        assert_eq!(weight_of_word("Bd"), Some(700.0));
        assert_eq!(weight_of_word("All"), None);
    }
}
