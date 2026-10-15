//! Right-to-left and East Asian text in Edit text (Hebrew, Arabic, CJK): reading what a page draws
//! back as the text a person types, and writing typed text the way a PDF draws it.
//!
//! A content stream draws glyphs left to right, so a producer writes a right-to-left line in
//! *visual* order: `בדיוק` is drawn, and read back from the stream, as `קוידב`. The
//! editor works on *logical* (typing) order instead: [`to_logical`] turns a line read from the
//! page into the order a person types it, and [`to_visual`] turns a line about to be written back
//! into the order it must be drawn in (UAX #9 through `unicode-bidi`).
//!
//! Visual order doesn't always determine one logical order (`abc 12 םולש` is both `abc שלום 12`
//! and `abc 12 שלום`), so [`to_logical`] tries a few readings and keeps the first that draws back
//! exactly as the page did. Lines without right-to-left characters are returned unchanged.
//!
//! Combining marks (Hebrew points, Arabic harakat) stay after their base character in both
//! orders. Brackets drawn in a right-to-left run are mirrored, as UAX #9 L4 mirrors them on
//! display.
//!
//! PDF writers also map each shaped glyph (ToUnicode) to the character its font's cmap gives it: a
//! joined Arabic letter maps to its presentation form (U+FB50–U+FEFF), a CJK ideograph sometimes
//! to a Kangxi radical. Reading undoes that ([`normalize`]); writing without the source face's
//! OpenType tables joins Arabic letters with their presentation forms ([`display`]), which any font
//! with an Arabic cmap can draw. (A paragraph whose complete source face is embedded is shaped
//! with that face instead, by `pdfcraft_fonts::source_shaping`.)

use unicode_bidi::{BidiInfo, Level};
use unicode_normalization::UnicodeNormalization;

/// Arabic letters and their presentation forms: (letter, isolated, final, initial, medial); 0 = none.
/// Generated from the Unicode Character Database (compatibility decompositions of U+FB50–U+FEFF).
const FORMS: &[(u32, u32, u32, u32, u32)] = &[
    (0x0621, 0xFE80, 0x0000, 0x0000, 0x0000),
    (0x0622, 0xFE81, 0xFE82, 0x0000, 0x0000),
    (0x0623, 0xFE83, 0xFE84, 0x0000, 0x0000),
    (0x0624, 0xFE85, 0xFE86, 0x0000, 0x0000),
    (0x0625, 0xFE87, 0xFE88, 0x0000, 0x0000),
    (0x0626, 0xFE89, 0xFE8A, 0xFE8B, 0xFE8C),
    (0x0627, 0xFE8D, 0xFE8E, 0x0000, 0x0000),
    (0x0628, 0xFE8F, 0xFE90, 0xFE91, 0xFE92),
    (0x0629, 0xFE93, 0xFE94, 0x0000, 0x0000),
    (0x062A, 0xFE95, 0xFE96, 0xFE97, 0xFE98),
    (0x062B, 0xFE99, 0xFE9A, 0xFE9B, 0xFE9C),
    (0x062C, 0xFE9D, 0xFE9E, 0xFE9F, 0xFEA0),
    (0x062D, 0xFEA1, 0xFEA2, 0xFEA3, 0xFEA4),
    (0x062E, 0xFEA5, 0xFEA6, 0xFEA7, 0xFEA8),
    (0x062F, 0xFEA9, 0xFEAA, 0x0000, 0x0000),
    (0x0630, 0xFEAB, 0xFEAC, 0x0000, 0x0000),
    (0x0631, 0xFEAD, 0xFEAE, 0x0000, 0x0000),
    (0x0632, 0xFEAF, 0xFEB0, 0x0000, 0x0000),
    (0x0633, 0xFEB1, 0xFEB2, 0xFEB3, 0xFEB4),
    (0x0634, 0xFEB5, 0xFEB6, 0xFEB7, 0xFEB8),
    (0x0635, 0xFEB9, 0xFEBA, 0xFEBB, 0xFEBC),
    (0x0636, 0xFEBD, 0xFEBE, 0xFEBF, 0xFEC0),
    (0x0637, 0xFEC1, 0xFEC2, 0xFEC3, 0xFEC4),
    (0x0638, 0xFEC5, 0xFEC6, 0xFEC7, 0xFEC8),
    (0x0639, 0xFEC9, 0xFECA, 0xFECB, 0xFECC),
    (0x063A, 0xFECD, 0xFECE, 0xFECF, 0xFED0),
    (0x0641, 0xFED1, 0xFED2, 0xFED3, 0xFED4),
    (0x0642, 0xFED5, 0xFED6, 0xFED7, 0xFED8),
    (0x0643, 0xFED9, 0xFEDA, 0xFEDB, 0xFEDC),
    (0x0644, 0xFEDD, 0xFEDE, 0xFEDF, 0xFEE0),
    (0x0645, 0xFEE1, 0xFEE2, 0xFEE3, 0xFEE4),
    (0x0646, 0xFEE5, 0xFEE6, 0xFEE7, 0xFEE8),
    (0x0647, 0xFEE9, 0xFEEA, 0xFEEB, 0xFEEC),
    (0x0648, 0xFEED, 0xFEEE, 0x0000, 0x0000),
    (0x0649, 0xFEEF, 0xFEF0, 0xFBE8, 0xFBE9),
    (0x064A, 0xFEF1, 0xFEF2, 0xFEF3, 0xFEF4),
    (0x0671, 0xFB50, 0xFB51, 0x0000, 0x0000),
    (0x0677, 0xFBDD, 0x0000, 0x0000, 0x0000),
    (0x0679, 0xFB66, 0xFB67, 0xFB68, 0xFB69),
    (0x067A, 0xFB5E, 0xFB5F, 0xFB60, 0xFB61),
    (0x067B, 0xFB52, 0xFB53, 0xFB54, 0xFB55),
    (0x067E, 0xFB56, 0xFB57, 0xFB58, 0xFB59),
    (0x067F, 0xFB62, 0xFB63, 0xFB64, 0xFB65),
    (0x0680, 0xFB5A, 0xFB5B, 0xFB5C, 0xFB5D),
    (0x0683, 0xFB76, 0xFB77, 0xFB78, 0xFB79),
    (0x0684, 0xFB72, 0xFB73, 0xFB74, 0xFB75),
    (0x0686, 0xFB7A, 0xFB7B, 0xFB7C, 0xFB7D),
    (0x0687, 0xFB7E, 0xFB7F, 0xFB80, 0xFB81),
    (0x0688, 0xFB88, 0xFB89, 0x0000, 0x0000),
    (0x068C, 0xFB84, 0xFB85, 0x0000, 0x0000),
    (0x068D, 0xFB82, 0xFB83, 0x0000, 0x0000),
    (0x068E, 0xFB86, 0xFB87, 0x0000, 0x0000),
    (0x0691, 0xFB8C, 0xFB8D, 0x0000, 0x0000),
    (0x0698, 0xFB8A, 0xFB8B, 0x0000, 0x0000),
    (0x06A4, 0xFB6A, 0xFB6B, 0xFB6C, 0xFB6D),
    (0x06A6, 0xFB6E, 0xFB6F, 0xFB70, 0xFB71),
    (0x06A9, 0xFB8E, 0xFB8F, 0xFB90, 0xFB91),
    (0x06AD, 0xFBD3, 0xFBD4, 0xFBD5, 0xFBD6),
    (0x06AF, 0xFB92, 0xFB93, 0xFB94, 0xFB95),
    (0x06B1, 0xFB9A, 0xFB9B, 0xFB9C, 0xFB9D),
    (0x06B3, 0xFB96, 0xFB97, 0xFB98, 0xFB99),
    (0x06BA, 0xFB9E, 0xFB9F, 0x0000, 0x0000),
    (0x06BB, 0xFBA0, 0xFBA1, 0xFBA2, 0xFBA3),
    (0x06BE, 0xFBAA, 0xFBAB, 0xFBAC, 0xFBAD),
    (0x06C0, 0xFBA4, 0xFBA5, 0x0000, 0x0000),
    (0x06C1, 0xFBA6, 0xFBA7, 0xFBA8, 0xFBA9),
    (0x06C5, 0xFBE0, 0xFBE1, 0x0000, 0x0000),
    (0x06C6, 0xFBD9, 0xFBDA, 0x0000, 0x0000),
    (0x06C7, 0xFBD7, 0xFBD8, 0x0000, 0x0000),
    (0x06C8, 0xFBDB, 0xFBDC, 0x0000, 0x0000),
    (0x06C9, 0xFBE2, 0xFBE3, 0x0000, 0x0000),
    (0x06CB, 0xFBDE, 0xFBDF, 0x0000, 0x0000),
    (0x06CC, 0xFBFC, 0xFBFD, 0xFBFE, 0xFBFF),
    (0x06D0, 0xFBE4, 0xFBE5, 0xFBE6, 0xFBE7),
    (0x06D2, 0xFBAE, 0xFBAF, 0x0000, 0x0000),
    (0x06D3, 0xFBB0, 0xFBB1, 0x0000, 0x0000),
];
/// Lam followed by these alefs is one ligature: (alef, isolated, final).
const LAM_ALEF: &[(u32, u32, u32)] = &[(0x0622, 0xFEF5, 0xFEF6), (0x0623, 0xFEF7, 0xFEF8), (0x0625, 0xFEF9, 0xFEFA), (0x0627, 0xFEFB, 0xFEFC)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Rtl,
    Ltr,
    Number,
    Neutral,
}

/// Letters, marks and punctuation of the right-to-left scripts' blocks (digits excepted).
pub(crate) fn is_rtl(c: char) -> bool {
    !is_digit(c) && matches!(u32::from(c), 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFC | 0x1_0800..=0x1_0FFF | 0x1_E800..=0x1_EFFF)
}

/// The Hebrew block and the Hebrew presentation forms.
pub(crate) fn is_hebrew(c: char) -> bool {
    matches!(u32::from(c), 0x0590..=0x05FF | 0xFB1D..=0xFB4F)
}

/// Hebrew points and cantillation marks (niqqud, te'amim): combining, drawn on their letter.
pub(crate) fn is_hebrew_mark(c: char) -> bool {
    matches!(u32::from(c), 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7 | 0xFB1E)
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || matches!(c, '\u{0660}'..='\u{0669}' | '\u{06F0}'..='\u{06F9}')
}

/// Combining marks that ride on the character before them.
fn is_mark(c: char) -> bool {
    is_hebrew_mark(c)
        || matches!(
            u32::from(c),
            0x0300..=0x036F | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC | 0x06DF..=0x06E4 | 0x06E7..=0x06E8 | 0x06EA..=0x06ED | 0xFE20..=0xFE2F
        )
}

/// Direction marks, embeddings, overrides and isolates: they steer the reordering and are not drawn.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn mirrored(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        other => other,
    }
}

fn class(c: char) -> Class {
    if is_digit(c) {
        Class::Number
    } else if is_rtl(c) {
        Class::Rtl
    } else if c.is_alphabetic() {
        Class::Ltr
    } else {
        Class::Neutral
    }
}

/// A base character with the combining marks after it.
#[derive(Clone, Debug)]
struct Cluster {
    text: String,
    class: Class,
}

impl Cluster {
    /// The cluster with its base mirrored (marks stay as they are).
    fn mirror(&self) -> Cluster {
        let mut chars = self.text.chars();
        let mut text: String = chars.next().map(mirrored).into_iter().collect();
        text.extend(chars);
        Cluster { text, class: self.class }
    }
}

fn clusters(s: &str) -> Vec<Cluster> {
    let mut out: Vec<Cluster> = Vec::new();
    for c in s.chars() {
        match out.last_mut() {
            Some(last) if is_mark(c) => last.text.push(c),
            _ => out.push(Cluster { text: c.to_string(), class: class(c) }),
        }
    }
    out
}

/// Whether a line reads right to left as a whole. Its first and last strong letters decide when
/// they agree (a Hebrew sentence quoting an English word, an English sentence quoting a Hebrew
/// phrase); otherwise the more numerous letters do. Both rules give the same answer for a line in
/// visual or in logical order, so reading a line and writing it back agree on its direction.
pub(crate) fn rtl_base(text: &str) -> bool {
    let strong = |c: &char| !is_mark(*c) && matches!(class(*c), Class::Rtl | Class::Ltr);
    let first = text.chars().find(strong).map(class);
    let last = text.chars().rev().find(strong).map(class);
    if first.is_some() && first == last {
        return first == Some(Class::Rtl);
    }
    let (mut r, mut l) = (0usize, 0usize);
    for c in text.chars() {
        match class(c) {
            Class::Rtl if !is_mark(c) => r = r.saturating_add(1),
            Class::Ltr if !is_mark(c) => l = l.saturating_add(1),
            _ => {}
        }
    }
    r > l
}

/// Maximal ranges that start and end with a `member` and hold only members and `bridge`s.
fn runs(cl: &[Cluster], member: impl Fn(&Cluster) -> bool, bridge: impl Fn(&[Cluster], usize) -> bool) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < cl.len() {
        if !cl.get(i).is_some_and(&member) {
            i += 1;
            continue;
        }
        let mut end = i;
        let mut j = i + 1;
        while let Some(c) = cl.get(j) {
            if member(c) {
                end = j;
            } else if !bridge(cl, j) {
                break;
            }
            j += 1;
        }
        out.push(i..end + 1);
        i = end + 1;
    }
    out
}

/// One separator between two digits (`1,000`, `12:30`, `3.5`, `1/2`, `5-6`) keeps a number whole.
fn number_separator(cl: &[Cluster], j: usize) -> bool {
    let digit = |k: Option<usize>| k.and_then(|k| cl.get(k)).is_some_and(|c| c.class == Class::Number);
    cl.get(j).is_some_and(|c| matches!(c.text.as_str(), "." | "," | ":" | "/" | "-" | "+")) && digit(j.checked_sub(1)) && digit(Some(j + 1))
}

fn reverse_mirrored(cl: &mut [Cluster]) {
    cl.reverse();
    for c in cl.iter_mut() {
        *c = c.mirror();
    }
}

/// One reading of `visual` in logical order. `wide` lets runs of the other direction swallow the
/// spaces and numbers between their words; narrow keeps numbers and words apart.
fn reading(visual: &[Cluster], rtl: bool, wide: bool) -> String {
    let mut cl = visual.to_vec();
    let number = |c: &Cluster| c.class == Class::Number;
    if rtl {
        // Everything reads right to left, except left-to-right words and numbers.
        reverse_mirrored(&mut cl);
        let ltr = |c: &Cluster| matches!(c.class, Class::Ltr | Class::Number);
        let bridge =
            |cl: &[Cluster], j: usize| cl.get(j).is_some_and(|c| c.class == Class::Neutral) && (wide || !neutral_between_word_and_number(cl, j));
        for r in runs(&cl, ltr, bridge) {
            if let Some(run) = cl.get_mut(r) {
                reverse_mirrored(run);
            }
        }
    } else {
        // Left to right, except right-to-left stretches; numbers inside those read left to right.
        let rtl_member = |c: &Cluster| c.class == Class::Rtl;
        let bridge = |cl: &[Cluster], j: usize| cl.get(j).is_some_and(|c| c.class == Class::Neutral || (wide && c.class == Class::Number));
        for r in runs(&cl, rtl_member, bridge) {
            if let Some(run) = cl.get_mut(r) {
                reverse_mirrored(run);
                for n in runs(run, number, number_separator) {
                    if let Some(num) = run.get_mut(n) {
                        reverse_mirrored(num);
                    }
                }
            }
        }
    }
    cl.iter().map(|c| c.text.as_str()).collect()
}

/// Whether the neutral at `j` sits between a left-to-right word on one side and a number on the
/// other (UAX #9 resolves such a space to the line's direction, splitting the run).
fn neutral_between_word_and_number(cl: &[Cluster], j: usize) -> bool {
    let strong = |mut k: usize, step: isize| -> Option<Class> {
        loop {
            k = k.checked_add_signed(step)?;
            match cl.get(k)?.class {
                Class::Neutral => continue,
                other => return Some(other),
            }
        }
    };
    matches!((strong(j, -1), strong(j, 1)), (Some(Class::Ltr), Some(Class::Number)) | (Some(Class::Number), Some(Class::Ltr)))
}

/// A line read from a content stream (drawn left to right), in logical order.
pub fn to_logical(visual: &str) -> String {
    if !visual.chars().any(is_rtl) {
        return visual.to_owned();
    }
    let cl = clusters(visual);
    let rtl = rtl_base(visual);
    let readings = [reading(&cl, rtl, true), reading(&cl, rtl, false)];
    // Readings that draw back exactly as the page did; of those, one whose brackets pair up
    // (`12 (PDF)`, not `PDF) 12)`), else the first.
    let exact: Vec<&String> = readings.iter().filter(|r| to_visual(r) == visual).collect();
    let chosen = exact.iter().find(|r| balanced(r)).or(exact.first()).map_or_else(|| readings[0].clone(), |r| (*r).clone());
    // Some producers (LibreOffice) map a bracket drawn in a right-to-left run to the character it
    // stands for, not the shape drawn, so mirroring it again turns it inside out: `)טיוטה(`.
    let swapped: String = chosen.chars().map(mirrored).collect();
    if !balanced(&chosen) && balanced(&swapped) { swapped } else { chosen }
}

/// Whether every closing bracket closes an open one.
fn balanced(text: &str) -> bool {
    let mut open: Vec<char> = Vec::new();
    for c in text.chars() {
        match c {
            '(' | '[' | '{' => open.push(c),
            ')' | ']' | '}' if open.pop() != Some(mirrored(c)) => return false,
            _ => {}
        }
    }
    open.is_empty()
}

/// A line in logical order, in the order it must be drawn (left to right), without the bidi
/// controls fonts can't draw.
pub fn to_visual(logical: &str) -> String {
    let text: String = logical.chars().filter(|c| !is_bidi_control(*c)).collect();
    if !text.chars().any(is_rtl) {
        return text;
    }
    let level = if rtl_base(&text) { Level::rtl() } else { Level::ltr() };
    let info = BidiInfo::new(&text, Some(level));
    let mut out = String::with_capacity(text.len());
    for para in &info.paragraphs {
        let (levels, runs) = info.visual_runs(para, para.range.clone());
        for run in runs {
            let rtl = levels.get(run.start).is_some_and(|l| l.is_rtl());
            // Runs lie on character boundaries; a missing slice is skipped, never a panic.
            let Some(piece) = text.get(run) else { continue };
            if rtl {
                for c in clusters(piece).iter().rev() {
                    out.push_str(&c.mirror().text);
                }
            } else {
                out.push_str(piece);
            }
        }
    }
    out
}

/// Characters that stand for others in what fonts map glyphs to: Arabic and Hebrew presentation
/// forms, Latin ligatures, Kangxi and CJK radicals, CJK compatibility ideographs.
fn stands_in(c: char) -> bool {
    matches!(c as u32, 0xFB00..=0xFB06 | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFC | 0x2E80..=0x2FDF | 0xF900..=0xFAFF | 0x2F800..=0x2FA1F)
}

/// Letters only Persian, Urdu and related languages use.
fn persian_or_urdu(c: char) -> bool {
    matches!(c as u32, 0x067E | 0x0686 | 0x0698 | 0x06A9 | 0x06AF | 0x0679 | 0x0688 | 0x0691 | 0x06BA | 0x06D2 | 0x06D3 | 0xFB56..=0xFB95 | 0xFBA0..=0xFBAB | 0xFBAE..=0xFBB1)
}

/// The forms fonts share between Arabic letters and their Persian or Urdu cousins, read as the
/// Arabic letters unless the text is Persian or Urdu: initial and medial yeh (Persian yeh's
/// code), and initial and medial heh (heh doachashmee's).
pub(crate) fn arabic_shared_forms(s: &str) -> String {
    if s.chars().any(persian_or_urdu) {
        return s.to_string();
    }
    s.chars()
        .map(|c| match c as u32 {
            0xFBFE => '\u{FEF3}',
            0xFBFF => '\u{FEF4}',
            0xFBAC => '\u{FEEB}',
            0xFBAD => '\u{FEEC}',
            _ => c,
        })
        .collect()
}

/// `s` with characters that stand in for others replaced by what they stand for (their NFKC
/// form): ﺳ → س, ﻻ → لا, ⽥ → 田, ﬁ → fi. Other characters stay as they are.
pub(crate) fn normalize(s: &str) -> String {
    if !s.chars().any(stands_in) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if stands_in(c) {
            out.extend(std::iter::once(c).nfkc());
        } else {
            out.push(c);
        }
    }
    out
}

/// Radicals and compatibility ideographs that stand for ideograph `c` (⽥ for 田): fonts map
/// glyphs to them, so a PDF's ToUnicode may name one instead of `c`.
pub(crate) fn stand_ins_for(c: char) -> Vec<char> {
    if !matches!(c as u32, 0x3400..=0x9FFF | 0x20000..=0x3134F) {
        return Vec::new();
    }
    (0x2E80u32..=0x2FDF).chain(0xF900..=0xFAFF).filter_map(char::from_u32).filter(|s| std::iter::once(*s).nfkc().eq(std::iter::once(c))).collect()
}

/// The joining forms a letter has: (isolated, final, initial, medial).
fn forms(c: char) -> Option<(u32, u32, u32, u32)> {
    FORMS.binary_search_by_key(&(c as u32), |f| f.0).ok().and_then(|i| FORMS.get(i)).map(|f| (f.1, f.2, f.3, f.4))
}

/// Combining marks (harakat, superscript alef) that letters join across.
fn transparent(c: char) -> bool {
    matches!(c as u32, 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC | 0x06DF..=0x06E4 | 0x06E7 | 0x06E8 | 0x06EA..=0x06ED)
}

/// Whether `c` joins to the letter after it (a dual-joining letter, or tatweel).
fn joins_next(c: char) -> bool {
    c == '\u{0640}' || forms(c).is_some_and(|f| f.2 != 0)
}

/// Whether `c` joins to the letter before it (any joining letter, or tatweel).
fn joins_prev(c: char) -> bool {
    c == '\u{0640}' || forms(c).is_some_and(|f| f.1 != 0)
}

/// Arabic letters of logical `text` replaced by their contextual presentation forms (and lam
/// before alef by the ligature), still in logical order.
pub(crate) fn shape_arabic(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if !chars.iter().any(|c| forms(*c).is_some()) {
        return text.to_string();
    }
    let neighbour = |from: usize, back: bool| -> Option<char> {
        let mut i = from;
        loop {
            i = if back { i.checked_sub(1)? } else { i + 1 };
            let c = *chars.get(i)?;
            if !transparent(c) {
                return Some(c);
            }
        }
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        let Some((iso, fin, ini, med)) = forms(c) else {
            out.push(c);
            i += 1;
            continue;
        };
        let prev = neighbour(i, true).is_some_and(joins_next);
        // Lam then alef: one ligature, joined to the letter before when it can be.
        if c == '\u{0644}'
            && let Some(alef) = chars.get(i + 1).copied()
            && let Some(&(_, l_iso, l_fin)) = LAM_ALEF.iter().find(|l| l.0 == alef as u32)
        {
            out.extend(char::from_u32(if prev { l_fin } else { l_iso }));
            i += 2;
            continue;
        }
        let next = neighbour(i, false).is_some_and(joins_prev);
        let form = match (prev, next) {
            (true, true) if med != 0 => med,
            (true, _) if fin != 0 => fin,
            (false, true) if ini != 0 => ini,
            _ => iso,
        };
        out.extend(char::from_u32(if form != 0 { form } else { c as u32 }));
        i += 1;
    }
    out
}

/// Presentation forms another one draws the same: the initial and medial forms of Arabic and
/// Persian yeh and of heh and heh doachashmee, and the final and isolated forms of Persian yeh
/// and alef maksura (fonts share one glyph, so a PDF's ToUnicode may name either).
pub(crate) fn same_glyph(c: char) -> Option<char> {
    let other = match c as u32 {
        0xFEF3 => 0xFBFE,
        0xFBFE => 0xFEF3,
        0xFEF4 => 0xFBFF,
        0xFBFF => 0xFEF4,
        0xFEEF => 0xFBFC,
        0xFBFC => 0xFEEF,
        0xFEF0 => 0xFBFD,
        0xFBFD => 0xFEF0,
        0xFEEB => 0xFBAC,
        0xFBAC => 0xFEEB,
        0xFEEC => 0xFBAD,
        0xFBAD => 0xFEEC,
        _ => return None,
    };
    char::from_u32(other)
}

/// For an isolated presentation form, the letter whose nominal glyph it is: fonts map that
/// glyph to the letter itself, so a PDF's ToUnicode often does too.
pub(crate) fn isolated_letter(c: char) -> Option<char> {
    FORMS.iter().find(|f| f.1 == c as u32).and_then(|f| char::from_u32(f.0))
}

/// What an Arabic presentation form shows: its letters (two for the lam-alef ligatures), and
/// whether it joins the letter before and the letter after (a final form joins the one before,
/// an initial the one after, a medial both).
pub(crate) fn presentation_form(c: char) -> Option<(String, bool, bool)> {
    let u = c as u32;
    if let Some(f) = FORMS.iter().find(|f| [f.1, f.2, f.3, f.4].contains(&u)) {
        let letter = char::from_u32(f.0)?.to_string();
        return Some(if u == f.4 {
            (letter, true, true)
        } else if u == f.3 {
            (letter, false, true)
        } else if u == f.2 {
            (letter, true, false)
        } else {
            (letter, false, false)
        });
    }
    let l = LAM_ALEF.iter().find(|l| l.1 == u || l.2 == u)?;
    Some((['\u{0644}', char::from_u32(l.0)?].iter().collect(), l.2 == u, false))
}

/// Typed `text` (one line) as a PDF draws it without shaping tables: Arabic letters joined with
/// their presentation forms, in display order.
pub(crate) fn display(text: &str) -> String {
    if !text.chars().any(is_rtl) {
        return to_visual(text);
    }
    to_visual(&shape_arabic(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a producer writes into the content stream for `logical`.
    fn drawn(logical: &str) -> String {
        to_visual(logical)
    }

    #[test]
    fn the_reported_word_reads_back_in_typing_order() {
        // The report: Edit text showed "בדיוק" (exactly) reversed.
        assert_eq!(drawn("בדיוק"), "קוידב");
        assert_eq!(to_logical("קוידב"), "בדיוק");
    }

    #[test]
    fn hebrew_sentences_numbers_latin_and_brackets_round_trip() {
        for logical in [
            "שלום עולם",
            "עמוד 12 מתוך 40",
            "מחיר: 1,250.50 ₪",
            "השעה 12:30",
            "קובץ PDF חדש",
            "שלום (עולם)",
            "ראו [1] ו-[2]",
            "גרסה 2.0 של PdfCraft נוסחה",
            "hello שלום עולם world",
            "abc שלום def",
            "שלום abc def עולם",
            "Report: דוח שנתי 2026",
            "שלום עולם, עמוד 12 (PDF)",
            "פרק 3 (מבוא)",
            "שָׁלוֹם עוֹלָם",
            "مرحبا بالعالم",
        ] {
            let visual = drawn(logical);
            assert_ne!(visual, logical, "{logical:?} should be reordered");
            assert_eq!(to_visual(&to_logical(&visual)), visual, "{logical:?} drawn as {visual:?}");
            assert_eq!(to_logical(&visual), logical, "{logical:?} drawn as {visual:?}");
        }
    }

    #[test]
    fn ambiguous_lines_still_draw_back_the_same() {
        // "abc 12 םולש" is both "abc שלום 12" and "abc 12 שלום"; either must draw the same.
        for logical in ["abc שלום 12", "שלום 12 abc", "a (ב) c", "דוח Report 2026", "(1) שלום"] {
            let visual = drawn(logical);
            assert_eq!(to_visual(&to_logical(&visual)), visual, "{logical:?}");
        }
    }

    #[test]
    fn brackets_mapped_to_their_logical_character_pair_up() {
        // LibreOffice draws "(טיוטה)" with ToUnicode giving the logical brackets: `)הטויט(`.
        assert_eq!(to_logical(")הטויט("), "(טיוטה)");
        // Brackets mapped to the shape drawn read the same.
        assert_eq!(to_logical("(הטויט)"), "(טיוטה)");
    }

    #[test]
    fn left_to_right_text_is_untouched() {
        for s in ["", "Hello, world (1)", "日本語のテキスト", "Ünïcödé 12:30"] {
            assert_eq!(to_logical(s), s);
            assert_eq!(to_visual(s), s);
        }
    }

    #[test]
    fn points_stay_on_their_letter() {
        // Each point follows its letter in both orders.
        let visual = drawn("שָׁלוֹם");
        let first = visual.chars().next();
        assert_eq!(first, Some('ם'));
        assert!(visual.contains("לוֹ") || visual.contains("וֹל"), "{visual:?}");
        assert_eq!(to_logical(&visual), "שָׁלוֹם");
    }

    #[test]
    fn controls_are_not_drawn_and_hostile_input_does_not_panic() {
        assert_eq!(to_visual("\u{200F}שלום\u{202B}"), "םולש");
        for s in ["\u{05B8}", "\u{05B8}\u{05B8}א", "(((", "א\u{0300}", "1-", "-1א", "א\n\tב", "\u{202E}abc"] {
            let _ = to_visual(&to_logical(s));
        }
        let long = "שלום 12 abc (x) ".repeat(2_000);
        assert_eq!(to_visual(&to_logical(&to_visual(&long))), to_visual(&long));
    }

    #[test]
    fn stand_in_characters_read_as_what_they_stand_for() {
        assert_eq!(normalize("\u{FEB3}\u{FE8E}\u{FEA3}"), "ساح");
        assert_eq!(normalize("\u{FEFB}"), "لا");
        assert_eq!(normalize("千代\u{2F65}区"), "千代田区");
        assert_eq!(stand_ins_for('田'), ['\u{2F65}']);
        assert!(stand_ins_for('a').is_empty());
        assert_eq!(normalize("\u{FB01}le ½ ²"), "file ½ ²", "only stand-ins change");
        // Glyphs Arabic letters share with Persian ones read as Arabic, except in Persian text.
        assert_eq!(normalize(&arabic_shared_forms("\u{FBAC}\u{FEAC}\u{FE8E}")), "هذا");
        assert_eq!(normalize(&arabic_shared_forms("\u{FBFE}\u{FB58}")), "یپ");
    }

    #[test]
    fn display_order_reads_back_as_typed() {
        // Chrome's drawing of "المبلغ الإجمالي 1250 دينار" (right to left), read left to right.
        let visual: String = "المبلغ الإجمالي 1250 دينار".chars().rev().collect::<String>().replace("0521", "1250");
        assert_eq!(to_logical(&visual), "المبلغ الإجمالي 1250 دينار");
        assert_eq!(to_logical("םולש"), "שלום");
        assert_eq!(to_logical("(םלוע) םולש"), "שלום (עולם)");
        // A left-to-right line with a Hebrew phrase: only the phrase turns around.
        assert_eq!(to_logical("say םלוע םולש now"), "say שלום עולם now");
        assert_eq!(to_logical("plain"), "plain");
    }

    #[test]
    fn arabic_letters_take_their_joined_forms() {
        // مرحبا: meem initial, reh final, hah initial, beh medial, alef final.
        assert_eq!(shape_arabic("مرحبا"), "\u{FEE3}\u{FEAE}\u{FEA3}\u{FE92}\u{FE8E}");
        // Lam-alef is one ligature; a lone letter is isolated; harakat don't break joining.
        assert_eq!(shape_arabic("لا"), "\u{FEFB}");
        assert_eq!(shape_arabic("ب"), "\u{FE8F}");
        assert_eq!(shape_arabic("بَب"), "\u{FE91}\u{064E}\u{FE90}");
        assert_eq!(shape_arabic("abc"), "abc");
        assert_eq!(isolated_letter('\u{FE8F}'), Some('ب'));
        assert_eq!(isolated_letter('\u{FE91}'), None);
        // Shaped text reads back as typed.
        assert_eq!(normalize(&shape_arabic("مرحبا بكم")), "مرحبا بكم");
    }

    #[test]
    fn typed_text_is_drawn_in_display_order_with_mirrored_brackets() {
        assert_eq!(to_visual("שלום (עולם)"), "(םלוע) םולש");
        assert_eq!(to_visual("المبلغ 1250 دينار"), "رانيد 1250 غلبملا");
        assert_eq!(to_visual("plain"), "plain");
        // A line's direction: its first and last letters when they agree, else the majority.
        assert!(rtl_base("שלום world עולם") && !rtl_base("say שלום עולם now") && rtl_base("שלום עולם world"));
        // Round trips through display order.
        for (s, rtl) in [("المبلغ الإجمالي 1250 دينار", true), ("שלום עולם, ברוכים הבאים", true), ("say שלום עולם now", false)]
        {
            assert_eq!(rtl_base(s), rtl, "{s}");
            assert_eq!(to_logical(&to_visual(s)), s);
        }
        // Drawn and read back: joined forms, display order, then normalised and reordered.
        let drawn = display("مرحبا بكم في عالم الحاسوب");
        assert_eq!(normalize(&to_logical(&drawn)), "مرحبا بكم في عالم الحاسوب");
    }
}
