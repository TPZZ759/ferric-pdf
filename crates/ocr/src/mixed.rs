//! Pages that mix scripts: every line (or part of a line) is read by the model that owns its
//! script. The page's own model reads everything first; the parts of lines it is unsure of, read
//! nothing of, or read in a script another installed model reads better ([`suspects`]) are read
//! again by the other models, and the reading in the script its model owns, with the best
//! confidence, replaces the first ([`choose`]). A clean page in one script costs nothing extra;
//! a mixed page costs a re-read of its doubtful parts, first by every model on a sample and then
//! only by the models that won there.

use crate::Script;
use crate::rec::{Glyph, LineRead};

/// Writing systems, as told apart by the characters a model read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Writing {
    Latin,
    Greek,
    Cyrillic,
    Arabic,
    Hebrew,
    Devanagari,
    Thai,
    Tamil,
    Telugu,
    Hangul,
    /// Chinese characters and Japanese kana.
    Cjk,
}

/// The writing system of a letter (digits, punctuation and symbols belong to none).
pub(crate) fn writing(c: char) -> Option<Writing> {
    if !c.is_alphabetic() {
        return None;
    }
    Some(match c as u32 {
        0x0041..=0x024F | 0x1E00..=0x1EFF | 0x2C60..=0x2C7F | 0xA720..=0xA7FF | 0xFF21..=0xFF3A | 0xFF41..=0xFF5A => Writing::Latin,
        0x0370..=0x03FF | 0x1F00..=0x1FFF => Writing::Greek,
        0x0400..=0x052F | 0x1C80..=0x1C8F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => Writing::Cyrillic,
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => Writing::Hebrew,
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => Writing::Arabic,
        0x0900..=0x097F | 0xA8E0..=0xA8FF => Writing::Devanagari,
        0x0E00..=0x0E7F => Writing::Thai,
        0x0B80..=0x0BFF => Writing::Tamil,
        0x0C00..=0x0C7F => Writing::Telugu,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => Writing::Hangul,
        0x2E80..=0x2FDF | 0x3005..=0x3007 | 0x3040..=0x30FF | 0x31F0..=0x31FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF => Writing::Cjk,
        0xFF66..=0xFF9F => Writing::Cjk,
        _ => return None,
    })
}

/// The writing system most of `text`'s letters are in (`None` for digits and punctuation only).
pub(crate) fn writing_of<'a>(text: impl IntoIterator<Item = &'a str>) -> Option<Writing> {
    let mut counts: Vec<(Writing, usize)> = Vec::new();
    for c in text.into_iter().flat_map(str::chars) {
        if let Some(w) = writing(c) {
            match counts.iter_mut().find(|(x, _)| *x == w) {
                Some((_, n)) => *n += 1,
                None => counts.push((w, 1)),
            }
        }
    }
    // The first to reach the highest count wins a tie.
    counts
        .iter()
        .fold(None, |best: Option<(Writing, usize)>, &(w, n)| match best {
            Some((_, bn)) if bn >= n => best,
            _ => Some((w, n)),
        })
        .map(|b| b.0)
}

/// The models that read `w` best, of those `installed` (the main model is always there): the
/// script's own pack, else the main model.
pub(crate) fn owners(w: Writing, installed: &[Script]) -> Vec<Script> {
    let packs: &[Script] = match w {
        Writing::Latin | Writing::Cjk => &[],
        Writing::Greek => &[Script::Greek],
        Writing::Cyrillic => &[Script::EastSlavic, Script::Cyrillic],
        Writing::Arabic => &[Script::Arabic],
        Writing::Devanagari => &[Script::Devanagari],
        Writing::Thai => &[Script::Thai],
        Writing::Tamil => &[Script::Tamil],
        Writing::Telugu => &[Script::Telugu],
        Writing::Hangul => &[Script::Korean],
        // Without the Hebrew pack no model reads Hebrew: none owns it.
        Writing::Hebrew => {
            return if installed.contains(&Script::Hebrew) { vec![Script::Hebrew] } else { Vec::new() };
        }
    };
    let have: Vec<Script> = packs.iter().copied().filter(|s| installed.contains(s)).collect();
    if have.is_empty() { vec![Script::Main] } else { have }
}

/// The writing systems a model's character list holds (its own script, and the Latin and Greek
/// letters most packs also list), as the installed models' lists have them.
fn alphabet(model: Script) -> &'static [Writing] {
    match model {
        Script::Main => &[Writing::Latin, Writing::Greek, Writing::Cjk],
        Script::Greek => &[Writing::Greek, Writing::Latin],
        Script::Hebrew => &[Writing::Hebrew, Writing::Latin],
        Script::Korean => &[Writing::Hangul, Writing::Latin, Writing::Greek],
        Script::Cyrillic | Script::EastSlavic => &[Writing::Cyrillic, Writing::Latin, Writing::Greek],
        Script::Arabic => &[Writing::Arabic, Writing::Latin, Writing::Greek],
        Script::Devanagari => &[Writing::Devanagari, Writing::Latin, Writing::Greek],
        Script::Thai => &[Writing::Thai, Writing::Latin, Writing::Greek],
        Script::Tamil => &[Writing::Tamil, Writing::Latin, Writing::Greek],
        Script::Telugu => &[Writing::Telugu, Writing::Latin, Writing::Greek],
    }
}

/// Whether a word in `w`, in a line read by `model`, stands as read: `model` owns the script, or
/// the word is in a script `model` cannot write at all ([`alphabet`]), so the model that owns it
/// put it there (a Russian word a Cyrillic pack read on a Greek page).
pub(crate) fn stands(w: Writing, model: Script, installed: &[Script]) -> bool {
    owners(w, installed).contains(&model) || !alphabet(model).contains(&w)
}

/// Words read with less mean probability than this are read again by the other models.
pub(crate) const UNSURE: f32 = 0.85;
/// A line read with less mean confidence than this is read again as a whole…
pub(crate) const LOST_LINE: f32 = 0.6;
/// …and one read with less than this, when the language is detected or much of the line is in a
/// script the model doesn't own.
pub(crate) const UNSURE_LINE: f32 = 0.8;
/// Another model's reading replaces the first only from this confidence.
pub(crate) const ALTERNATE_MIN: f32 = 0.75;
/// …and, where the first reading is in its model's own script, by this much more.
pub(crate) const MARGIN: f32 = 0.15;

/// The parts of a line (fractions along its cut) worth reading again with other models: all of
/// it when the line as a whole is read poorly, or unsurely and largely in a script `model` doesn't
/// own; otherwise ink nothing was read in (`unread`, from [`crate::rec::unread_ink`]) and words in
/// a script `model` doesn't own or mixing Latin, Greek and Cyrillic letters ([`look_alike_mix`])
/// or the letters of another script with any ([`script_mix`]), and, when `eager` (the language is
/// detected, or the page mixes scripts), words read unsurely: word by word, not the whole line (a
/// line of many scripts reads worse as a whole with every model). A word's part reaches
/// halfway to its neighbours on either side, so it holds the whole word and none of the next;
/// parts that touch are joined.
pub(crate) fn suspects(
    line: &LineRead,
    unread: &[(f32, f32)],
    model: Script,
    installed: &[Script],
    eager: bool,
    page: &[Writing],
) -> Vec<(f32, f32)> {
    let shown = line.glyphs.iter().filter(|g| !g.text.trim().is_empty()).count();
    if shown == 0 {
        return if line.ink.iter().any(|d| *d > 0.5) { vec![(0.0, 1.0)] } else { Vec::new() };
    }
    let foreign = |text: &str| writing_of([text]).is_some_and(|w| !owners(w, installed).contains(&model));
    // A line read poorly, or unsurely and largely in a script the model doesn't own, is looked at
    // as a whole (a Russian line read by a Greek model; a Tamil one read by a Hindi model).
    let letters: Vec<&Glyph> = line.glyphs.iter().filter(|g| g.text.chars().any(|c| writing(c).is_some())).collect();
    let foreign_share = letters.iter().filter(|g| foreign(&g.text)).count() as f32 / letters.len().max(1) as f32;
    let unsure = line.confidence < UNSURE_LINE;
    if line.confidence < LOST_LINE || (unsure && foreign_share >= 0.2) {
        return vec![(0.0, 1.0)];
    }
    // The script most of the line's sure letters are in (Latin, Greek or Cyrillic).
    let major = major_writing(line.glyphs.as_slice());
    let implausible = |t: &str| {
        // Latin letters that all pass for another script's, where the line is in that script, or
        // the page has it and the word has an accent no European language writes ("pycckuǔ").
        writing_of([t]) == Some(Writing::Latin)
            && [Writing::Cyrillic, Writing::Greek].into_iter().any(|w| {
                (major == Some(w) && look_alike_word(t, w, 1))
                    || (page.contains(&w) && look_alike_word(t, w, 2) && (odd_accent(t) || t.chars().filter(|c| c.is_alphabetic()).count() >= 4))
            })
    };
    join(
        doubtful_words(line, unread, (0.0, 1.0), if eager { UNSURE } else { 0.0 }, |t, _| {
            foreign(t) || look_alike_mix(t) || script_mix(t) || implausible(t)
        }),
        true,
    )
}

/// Lowercase and capital Latin letters (and digits) that print like letters of `to` (Cyrillic or
/// Greek): what a model reads for that script's letters when it reads them as Latin ones
/// ("pycckuǔ" for "русский", "py6." for "руб.", "Kατ" for "Κατ").
fn look_alike(c: char, to: Writing) -> bool {
    match to {
        Writing::Cyrillic => "abcehijkmnoprstuxyǔëABCEHIJKLMOPSTXY0346αβγδεικλμνοπρστυφχΑΒΓΔΕΗΙΚΛΜΝΟΠΡΣΤΥΦΧ".contains(c),
        Writing::Greek => "abeiknoptuvwxyABEHIKMNOPTXYZ0авгдеиклмнопрстуфхАВГДЕКЛМНОПРСТУФХ".contains(c),
        Writing::Latin => "авекмнорстухіјѕгпиьбАВЕКМНОРСТХУІЈЅαβεικνορτυχγηωΑΒΕΗΙΚΜΝΟΡΤΧΥΖ".contains(c),
        _ => false,
    }
}

/// Whether `text` has at least `min` letters and every letter and digit in it prints like a letter
/// of `to` ([`look_alike`]).
pub(crate) fn look_alike_word(text: &str, to: Writing, min: usize) -> bool {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    letters >= min.max(1) && text.chars().filter(|c| c.is_alphanumeric()).all(|c| look_alike(c, to))
}

/// After the other models' words went in: the words of `line` read as Latin letters that are
/// likely another script's (Cyrillic or Greek, as `page` has it surely somewhere): any Latin word
/// in a line mostly in that script ([`major_writing`]: "pyá." for "руб." among Russian words), and
/// Latin words of four or more letters (or of two, read unsurely) that all print like that
/// script's ([`look_alike_word`], "pycckuǔ" for "русский"), or with an accent no European language
/// writes. With the scripts whose models should read them.
pub(crate) fn look_alike_parts(line: &LineRead, page: &[Writing]) -> (Vec<(f32, f32)>, Vec<Writing>) {
    let major = major_writing(&line.glyphs);
    let mut scripts: Vec<Writing> = Vec::new();
    let mut hit = |t: &str, prob: f32| {
        if writing_of([t]) != Some(Writing::Latin) {
            return false;
        }
        let mut any = false;
        for w in [Writing::Cyrillic, Writing::Greek] {
            let letters = t.chars().filter(|c| c.is_alphabetic()).count();
            // Short look-alikes too when read unsurely ("py" left of a Russian word).
            let likely = major == Some(w)
                || (page.contains(&w) && look_alike_word(t, w, 2) && (odd_accent(t) || letters >= 4 || prob < UNSURE))
                || (page.contains(&w) && odd_accent(t));
            if likely {
                any = true;
                if !scripts.contains(&w) {
                    scripts.push(w);
                }
            }
        }
        any
    };
    let spans = join(doubtful_words(line, &[], (0.0, 1.0), 0.0, &mut hit), true);
    (spans, scripts)
}

/// A Latin letter with an accent no European language writes: the caron vowels of Pinyin
/// (U+01CD to U+01DC), which is how a Cyrillic "й" reads as a Latin letter.
fn odd_accent(text: &str) -> bool {
    text.chars().any(|c| matches!(c as u32, 0x01CD..=0x01DC))
}

/// The script (of Latin, Greek and Cyrillic) of most of the letters in the words of `glyphs` read
/// with at least [`UNSURE`]; `None` with fewer than four such letters, or no majority.
pub(crate) fn major_writing(glyphs: &[Glyph]) -> Option<Writing> {
    let mut counts = [0usize; 3];
    for w in glyphs.split(|g| g.text.trim().is_empty()).filter(|w| !w.is_empty()) {
        let prob = w.iter().map(|g| g.prob).sum::<f32>() / w.len() as f32;
        if prob < UNSURE {
            continue;
        }
        for c in w.iter().flat_map(|g| g.text.chars()) {
            let slot = match writing(c) {
                Some(Writing::Latin) => counts.get_mut(0),
                Some(Writing::Greek) => counts.get_mut(1),
                Some(Writing::Cyrillic) => counts.get_mut(2),
                _ => None,
            };
            if let Some(n) = slot {
                *n += 1;
            }
        }
    }
    let total: usize = counts.iter().sum();
    let (i, &n) = counts.iter().enumerate().max_by_key(|(_, n)| **n)?;
    if total < 4 || 2 * n <= total {
        return None;
    }
    [Writing::Latin, Writing::Greek, Writing::Cyrillic].get(i).copied()
}

/// The scripts read surely somewhere in `lines`: a word of at least two letters of the script,
/// read with at least [`UNSURE`].
pub(crate) fn page_writings(lines: &[LineRead]) -> Vec<Writing> {
    let mut out: Vec<Writing> = Vec::new();
    for l in lines {
        for w in l.glyphs.split(|g| g.text.trim().is_empty()).filter(|w| !w.is_empty()) {
            let prob = w.iter().map(|g| g.prob).sum::<f32>() / w.len() as f32;
            let text: String = w.iter().map(|g| g.text.as_str()).collect();
            let Some(wr) = writing_of([text.as_str()]) else { continue };
            if prob >= UNSURE && text.chars().filter(|c| writing(*c) == Some(wr)).count() >= 2 && !out.contains(&wr) {
                out.push(wr);
            }
        }
    }
    out
}

/// The words of `line` read with at least [`UNSURE`] in a script `model` owns, or in none
/// (digits, punctuation): where their glyphs are, and how far their ink may reach (a glyph is read
/// somewhere within its character: a third of the line height either side), as fractions along
/// the cut: `(glyphs, reach)`.
pub(crate) fn sure_words(line: &LineRead, model: Script, installed: &[Script]) -> Vec<((f32, f32), (f32, f32))> {
    let margin = if line.core.is_empty() { 0.0 } else { 0.3 * crate::rec::HEIGHT as f32 / line.core.len() as f32 };
    line.glyphs
        .split(|g| g.text.trim().is_empty())
        .filter(|w| !w.is_empty())
        .filter_map(|w| {
            let (first, last) = (w.first()?, w.last()?);
            let prob = w.iter().map(|g| g.prob).sum::<f32>() / w.len() as f32;
            let own = writing_of(w.iter().map(|g| g.text.as_str())).is_none_or(|x| stands(x, model, installed));
            let (lo, hi) = (first.fu0, last.fu1.max(first.fu0));
            (prob >= UNSURE && own).then_some(((lo, hi), ((lo - margin).max(0.0), (hi + margin).min(1.0))))
        })
        .collect()
}

fn text_of(glyphs: &[Glyph]) -> String {
    glyphs.iter().map(|g| g.text.as_str()).collect()
}

/// The base letter of a Latin letter with accents (`'Ü'` → `'U'`, `'ł'` → `'l'`, `'ı'` → `'i'`);
/// ASCII letters are their own; `None` for anything else.
pub(crate) fn latin_base(c: char) -> Option<char> {
    const LATIN1_EXT_A: &str = "AAAAAA?CEEEEIIII?NOOOOO?OUUUUY??aaaaaa?ceeeeiiii?nooooo?ouuuuy?yAaAaAaCcCcCcCcDdDdEeEeEeEeEeGgGgGgGgHhHhIiIiIiIiIi??JjKk?LlLlLlLlLlNnNnNn???OoOoOo??RrRrRrSsSsSsSsTtTtTtUuUuUuUuUuUuWwYyYZzZzZz?";
    const EXT_ADDITIONAL: &str = "AaBbBbBbCcDdDdDdDdDdEeEeEeEeEeFfGgHhHhHhHhHhIiIiKkKkKkLlLlLlLlMmMmMmNnNnNnNnOoOoOoOoPpPpRrRrRrRrSsSsSsSsSsTtTtTtTtUuUuUuUuUuVvVvWwWwWwWwWwXxXxYyZzZzZzhtwy??????AaAaAaAaAaAaAaAaAaAaAaAaEeEeEeEeEeEeEeEeIiIiOoOoOoOoOoOoOoOoOoOoOoOoUuUuUuUuUuUuUuYyYyYyYy??????";
    if c.is_ascii_alphabetic() {
        return Some(c);
    }
    let table = |t: &str, i: u32| t.chars().nth(i as usize).filter(|b| *b != '?');
    match c as u32 {
        u @ 0xC0..=0x17F => table(LATIN1_EXT_A, u - 0xC0),
        u @ 0x1E00..=0x1EFF => table(EXT_ADDITIONAL, u - 0x1E00),
        _ => None,
    }
}

/// Whether `accented` is `plain` with accents on some letters (case aside): the same number of
/// characters, the same base letters, and at least one accent more.
fn same_letters_but_accents(accented: &str, plain: &str) -> bool {
    let (a, p): (Vec<char>, Vec<char>) = (accented.chars().collect(), plain.chars().collect());
    a.len() == p.len()
        && a.iter().zip(&p).all(|(x, y)| x == y || latin_base(*x).zip(latin_base(*y)).is_some_and(|(bx, by)| bx.eq_ignore_ascii_case(&by)))
        && a.iter().zip(&p).any(|(x, y)| x != y && !x.is_ascii())
}

/// Whether a word mixes Latin, Greek and Cyrillic letters ("'Ovoμα" for "Όνομα", "θ0ll" for
/// "θ0∥"): letters of one script read as look-alikes of another's, worth reading again whoever
/// read it.
/// Whether a word has letters of two writing systems other than Latin, Greek, Cyrillic, Chinese,
/// Japanese and Korean (which run together with Latin words in one word: "PDF文件") — or of one of
/// those and a script of letters such as Tamil ("f-சி", "T60" read by a Tamil model over a word of
/// another script).
fn script_mix(text: &str) -> bool {
    let mut ws: Vec<Writing> = text.chars().filter_map(writing).collect();
    ws.dedup();
    let other = |w: &Writing| !matches!(w, Writing::Latin | Writing::Greek | Writing::Cyrillic | Writing::Cjk | Writing::Hangul);
    ws.iter().any(other) && ws.iter().any(|w| ws.first() != Some(w))
}

fn look_alike_mix(text: &str) -> bool {
    let ws: Vec<Writing> = text.chars().filter_map(writing).collect();
    ws.iter().all(|w| matches!(w, Writing::Latin | Writing::Greek | Writing::Cyrillic)) && ws.first().is_some_and(|f| ws.iter().any(|w| w != f))
}

/// The parts of `span` of a line worth a closer look after the other models' words were merged
/// into it ([`merge_span`]): ink still unread, and words still unsure, each on its own (a part
/// holding words in several scripts reads worse with every model than each word alone).
pub(crate) fn holes(line: &LineRead, unread: &[(f32, f32)], span: (f32, f32)) -> Vec<(f32, f32)> {
    let unread: Vec<(f32, f32)> = unread.iter().map(|&(a, b)| (a.max(span.0), b.min(span.1))).filter(|(a, b)| b > a).collect();
    join(doubtful_words(line, &unread, span, UNSURE, |_, _| false), false)
}

/// `unread`, and the parts of the words in `span` read with less than `unsure` or whose text is
/// `foreign`, each reaching halfway to its neighbours.
fn doubtful_words(
    line: &LineRead,
    unread: &[(f32, f32)],
    span: (f32, f32),
    unsure: f32,
    mut foreign: impl FnMut(&str, f32) -> bool,
) -> Vec<(f32, f32)> {
    let mut spans: Vec<(f32, f32)> = unread.to_vec();
    let mut i = 0;
    while i < line.glyphs.len() {
        if line.glyphs.get(i).is_none_or(|g| g.text.trim().is_empty()) {
            i += 1;
            continue;
        }
        let start = i;
        while line.glyphs.get(i).is_some_and(|g| !g.text.trim().is_empty()) {
            i += 1;
        }
        let word = line.glyphs.get(start..i).unwrap_or(&[]);
        let (Some(first), Some(last)) = (word.first(), word.last()) else { continue };
        let centre = (first.fu0 + last.fu1) / 2.0;
        if !(span.0..=span.1).contains(&centre) {
            continue;
        }
        let prob = word.iter().map(|g| g.prob).sum::<f32>() / word.len().max(1) as f32;
        let text: String = word.iter().map(|g| g.text.as_str()).collect();
        if prob >= unsure && !foreign(&text, prob) {
            continue;
        }
        // Halfway to the glyphs before and after.
        let before =
            line.glyphs.get(..start).unwrap_or(&[]).iter().rev().find(|g| !g.text.trim().is_empty()).map_or(0.0, |g| (g.fu1 + first.fu0) / 2.0);
        let after = line.glyphs.get(i..).unwrap_or(&[]).iter().find(|g| !g.text.trim().is_empty()).map_or(1.0, |g| (last.fu1 + g.fu0) / 2.0);
        spans.push((before.clamp(0.0, 1.0), after.clamp(0.0, 1.0)));
    }
    spans
}

/// `spans` in order, overlapping ones joined (and touching ones too, when `touching`).
fn join(mut spans: Vec<(f32, f32)>, touching: bool) -> Vec<(f32, f32)> {
    spans.retain(|(a, b)| b > a);
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let slack = if touching { 1e-3 } else { -1e-3 };
    let mut out: Vec<(f32, f32)> = Vec::new();
    for s in spans {
        match out.last_mut() {
            Some(l) if s.0 <= l.1 + slack => l.1 = l.1.max(s.1),
            _ => out.push(s),
        }
    }
    out
}

/// What a model read in one part of a line (positions as fractions of the part).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Candidate {
    pub model: Script,
    pub read: LineRead,
}

/// A word one model read in a part of a line: its glyphs (positions as fractions of the line's
/// cut), where they lie, their mean probability and their writing system.
#[derive(Clone, Debug)]
struct Reading {
    model: Script,
    glyphs: Vec<Glyph>,
    lo: f32,
    hi: f32,
    prob: f32,
    writing: Option<Writing>,
    first: bool,
    /// Confirmed by another model's plain letters ([`merge_span`]): `prob` is the surer one's.
    confirmed: bool,
    /// Where its letters lie (its whole extent when it has none): a model reading a word of
    /// another script beside its own may read a stroke of it as punctuation ("-ไทย": the top line
    /// of "हिन्दी" read by the Thai model as a hyphen).
    letters: (f32, f32),
}

/// The words (runs between spaces) of `glyphs`, mapped by `at` from the part to the line.
fn readings(model: Script, glyphs: &[Glyph], first: bool, at: impl Fn(f32) -> f32) -> Vec<Reading> {
    let mut out = Vec::new();
    for word in glyphs.split(|g| g.text.trim().is_empty()).filter(|w| !w.is_empty()) {
        let glyphs: Vec<Glyph> = word.iter().map(|g| Glyph { text: g.text.clone(), fu0: at(g.fu0), fu1: at(g.fu1), prob: g.prob }).collect();
        let (Some(head), Some(tail)) = (glyphs.first(), glyphs.last()) else { continue };
        let (lo, hi) = (head.fu0, tail.fu1.max(head.fu0));
        let prob = glyphs.iter().map(|g| g.prob).sum::<f32>() / glyphs.len() as f32;
        let writing = writing_of(glyphs.iter().map(|g| g.text.as_str()));
        let mut inked = glyphs.iter().filter(|g| g.text.chars().any(|c| crate::mixed::writing(c).is_some()));
        let letters = match (inked.next(), inked.next_back()) {
            (Some(a), Some(b)) => (a.fu0, b.fu1.max(a.fu0)),
            (Some(a), None) => (a.fu0, a.fu1.max(a.fu0)),
            _ => (lo, hi),
        };
        out.push(Reading { model, glyphs, lo, hi, prob, writing, first, confirmed: false, letters });
    }
    out
}

/// The mean probability of a reading's letters (of its glyphs when it has none; its own when
/// another model confirmed it).
fn letter_prob(r: &Reading) -> f32 {
    if r.confirmed {
        return r.prob;
    }
    let letters: Vec<f32> = r.glyphs.iter().filter(|g| g.text.chars().any(|c| writing(c).is_some())).map(|g| g.prob).collect();
    if letters.is_empty() { r.prob } else { letters.iter().sum::<f32>() / letters.len() as f32 }
}

/// Another reading in a different script this close in probability makes a word too doubtful to
/// use (Hebrew, which no model reads, comes out as Thai, Greek or Arabic letters about equally).
const AMBIGUOUS: f32 = 0.1;
/// Another model's digits and punctuation, or a pack's Latin letters, count only from this
/// probability.
const SURE: f32 = 0.9;
/// What a script pack's reading of Latin letters loses against the main model's.
const LATIN_PENALTY: f32 = 0.3;

/// The part `span` of `line` (read by the page's model, `model`) put together, word by word, from
/// the best readings of it: the first reading's words and the other models' (`candidates`).
/// - Another model's word counts only when its script is one that model owns (a Greek model
///   reading Polish as Latin letters without their accents does not; the main model reading it
///   does), it is read with at least [`ALTERNATE_MIN`], and no reading in another script is
///   about as sure.
/// - The words that don't overlap and cover the most of the part, weighted by how sure they are,
///   win; the first reading's words get [`MARGIN`] when in their model's own script, and lose some
///   when not.
///
/// Returns the new line and the other models whose words were used, or `None` when the first
/// reading stands.
pub(crate) fn merge_span(
    model: Script,
    line: &LineRead,
    span: (f32, f32),
    candidates: &[Candidate],
    installed: &[Script],
    page: &[Writing],
) -> Option<(LineRead, Vec<Script>)> {
    let (a, b) = span;
    let k = b - a;
    let within = |g: &Glyph| (a..=b).contains(&((g.fu0 + g.fu1) / 2.0));
    let inside: Vec<Glyph> = line.glyphs.iter().filter(|g| within(g)).cloned().collect();
    // The first reading's words, but junk it was unsure of in a script its model doesn't own.
    let first: Vec<Reading> = readings(model, &inside, true, |f| f)
        .into_iter()
        .filter(|r| r.prob >= 0.5 || r.writing.is_none_or(|w| stands(w, model, installed)))
        .collect();
    // A model's own script, or Latin letters (which every pack also reads, a little less well
    // than the main model).
    let own = |r: &Reading| r.writing.is_some_and(|w| owners(w, installed).contains(&r.model));
    let eligible = |r: &Reading| {
        if own(r) {
            r.prob >= ALTERNATE_MIN
        } else {
            // Digits and punctuation, or Latin letters a pack read: only when very sure.
            r.writing.is_none_or(|w| w == Writing::Latin) && r.prob >= SURE
        }
    };
    let mut raw: Vec<Reading> = candidates.iter().flat_map(|c| readings(c.model, &c.read.glyphs, false, |f| a + f * k)).collect();
    // A pack's Latin letters, read well enough ([`ALTERNATE_MIN`]) where the main model read the
    // same letters with accents (which the packs' character lists lack: "U" and "Ü"), even unsurely,
    // confirm the main model's reading: it counts as sure as the pack's, and the pack's goes.
    let tol0 = if line.ink.is_empty() { 0.0 } else { 0.3 * crate::rec::HEIGHT as f32 / line.ink.len() as f32 };
    let confirms = |m: &Reading, p: &Reading| {
        m.model == Script::Main
            && p.model != Script::Main
            && p.writing == Some(Writing::Latin)
            && m.writing == Some(Writing::Latin)
            && p.prob >= ALTERNATE_MIN
            && m.prob >= 0.3
            && m.lo < p.hi + tol0
            && p.lo < m.hi + tol0
            && same_letters_but_accents(&text_of(&m.glyphs), &text_of(&p.glyphs))
    };
    let confirmed: Vec<(usize, f32)> = (0..raw.len())
        .filter_map(|i| raw.iter().filter(|p| raw.get(i).is_some_and(|m| confirms(m, p))).map(|p| p.prob).reduce(f32::max).map(|p| (i, p)))
        .collect();
    let dropped: Vec<usize> =
        (0..raw.len()).filter(|&j| raw.get(j).is_some_and(|p| confirmed.iter().any(|&(i, _)| raw.get(i).is_some_and(|m| confirms(m, p))))).collect();
    for &(i, p) in &confirmed {
        if let Some(m) = raw.get_mut(i) {
            m.prob = m.prob.max(p);
            m.confirmed = true;
        }
    }
    let others: Vec<Reading> = raw.into_iter().enumerate().filter(|(j, r)| !dropped.contains(j) && eligible(r)).map(|(_, r)| r).collect();
    // The scripts of the sure words around the part.
    let mut context: Vec<Writing> = Vec::new();
    let outside: Vec<Glyph> = line.glyphs.iter().filter(|g| !within(g)).cloned().collect();
    for r in readings(model, &outside, true, |f| f) {
        if let Some(w) = r.writing.filter(|w| r.prob >= UNSURE && !context.contains(w)) {
            context.push(w);
        }
    }
    // Where a model reads a character varies by about a third of the line's height.
    let tol = if line.ink.is_empty() { 0.0 } else { 0.3 * crate::rec::HEIGHT as f32 / line.ink.len() as f32 };
    // Words of one reading never overlap (however close: the Hebrew pack reads word by word);
    // another reading's word overlaps them within that tolerance.
    // (Within that tolerance, by more than a tenth of the shorter: words side by side, of which a
    // model placed one a little wider, are no rivals: "250" and "руб.".)
    let overlaps = |x: &Reading, y: &Reading| {
        let t = if x.model == y.model && x.first == y.first { 0.0 } else { tol };
        let shared = x.hi.min(y.hi) + t - x.lo.max(y.lo);
        let shorter = (x.hi - x.lo).min(y.hi - y.lo);
        x.lo < y.hi + t && y.lo < x.hi + t && (t == 0.0 || shared > 0.1 * shorter)
    };
    // The script most of the sure letters around the part are in (of Latin, Greek and Cyrillic).
    let major = major_writing(&outside);
    if let Some(c) = whole(model, &inside, candidates, installed, &context, major) {
        let mut glyphs: Vec<Glyph> =
            c.read.glyphs.iter().map(|g| Glyph { text: g.text.clone(), fu0: a + g.fu0 * k, fu1: a + g.fu1 * k, prob: g.prob }).collect();
        // The main model's digits and Latin words go into a script pack's reading, as when the
        // pack reads the page ([`crate::rec::settle`]).
        if model == Script::Main && c.model != Script::Main {
            let pack = LineRead {
                confidence: crate::rec::confidence(&glyphs),
                glyphs: glyphs.clone(),
                ink: line.ink.clone(),
                core: line.core.clone(),
                rows: line.rows.clone(),
                holes: line.holes.clone(),
            };
            let main = LineRead { confidence: crate::rec::confidence(&inside), glyphs: inside.clone(), ..Default::default() };
            let (crate::rec::Settled::Script(l) | crate::rec::Settled::Main(l)) = crate::rec::settle(&pack, &main);
            glyphs = l.glyphs;
        }
        return Some((rebuild(line, span, &[glyphs]), vec![c.model]));
    }
    // Another reading in a different script about as sure (or surer, when the scripts are both,
    // or neither, among those around) makes a word doubtful; one in a script found around the
    // part is not made doubtful by one in a script that isn't.
    let doubtful = |r: &Reading| {
        let Some(rw) = r.writing else { return false };
        others.iter().any(|o| {
            // A rival covers at least half as much (a single Greek letter read over two Korean
            // syllables is no rival).
            // Their letters overlap by at least half the shorter's: two words side by side whose
            // edges models place a little differently are no rivals ("हिन्दी" and "ไทย").
            let shared = r.letters.1.min(o.letters.1) - r.letters.0.max(o.letters.0);
            let shorter = (r.letters.1 - r.letters.0).min(o.letters.1 - o.letters.0);
            let rivals = overlaps(r, o) && shared >= 0.5 * shorter;
            let Some(ow) = o.writing.filter(|w| *w != rw && own(o) && rivals && o.hi - o.lo >= 0.5 * (r.hi - r.lo)) else { return false };
            // Look-alikes of the line's own script are no rival to a reading in it ("e" to "є").
            if major == Some(rw) && look_alike_word(&text_of(&o.glyphs), rw, 1) {
                return false;
            }
            // The two disagree on letters: how surely each read its letters (digits read surely
            // around junk letters make no rival: "20267'つxn,n" over a Hebrew word).
            let (op, rp) = (letter_prob(o), letter_prob(r));
            match (context.contains(&rw), context.contains(&ow)) {
                (true, false) => false,
                (true, true) => op > rp,
                _ => op >= rp - AMBIGUOUS,
            }
        })
    };
    // Digits and punctuation from another model only fill gaps in the first reading, well clear
    // of its letters (the ink between two wide Chinese characters is no gap), or take the place
    // of first-reading words that are junk when they are a number: letters of a script its model
    // doesn't own (an Arabic model's "12/10/20262'7Nn,n" over a Hebrew date).
    let clear = if line.ink.is_empty() { 0.0 } else { 0.6 * crate::rec::HEIGHT as f32 / line.ink.len() as f32 };
    // (Letters and digits: punctuation beside a number is no part of the word it is missing from:
    // "الطابق 3،" read as one run with its comma but without the "3".)
    let near = |r: &Reading| {
        line.glyphs
            .iter()
            .filter(|g| g.text.chars().any(char::is_alphanumeric))
            .any(|g| (g.fu0 + g.fu1) / 2.0 > r.lo - clear && (g.fu0 + g.fu1) / 2.0 < r.hi + clear)
    };
    let junk = |f: &Reading| f.writing.is_some_and(|w| !stands(w, model, installed));
    let fills = |r: &Reading| {
        let under: Vec<&Reading> = first.iter().filter(|f| overlaps(f, r)).collect();
        // A number, not a lone digit that passes for a letter ("1" for "і").
        let number = text_of(&r.glyphs).chars().filter(char::is_ascii_digit).count() >= 2;
        r.writing.is_some() || !near(r) || (!under.is_empty() && number && under.iter().all(|f| junk(f)))
    };
    // A single letter in a script read nowhere else on the page or around the part, run into a
    // letter read next to it (less paper between them than between words) of a script that writes
    // parts of a syllable apart: a part of that syllable which another model read as a letter of
    // its own ("ด" for the left part of the Tamil "மொ").
    let h = crate::rec::HEIGHT as f32;
    let fragment = |r: &Reading| {
        let Some(w) = r.writing else { return false };
        let letters = r.glyphs.iter().filter(|g| g.text.chars().any(|c| writing(c).is_some())).count();
        if page.contains(&w) || context.contains(&w) || letters != 1 || line.ink.is_empty() {
            return false;
        }
        let reach = h / line.ink.len() as f32;
        // Letters of scripts that write parts of a syllable apart from its consonant (the Tamil
        // "ெ" left of it, the Devanagari "ि").
        let parted =
            |g: &Glyph| g.text.chars().any(|c| matches!(writing(c), Some(Writing::Devanagari | Writing::Tamil | Writing::Telugu | Writing::Thai)));
        let centres: Vec<f32> = line.glyphs.iter().filter(|g| parted(g)).map(|g| (g.fu0 + g.fu1) / 2.0).collect();
        let left = centres
            .iter()
            .copied()
            .filter(|c| *c < r.letters.0 && r.letters.0 - c < reach)
            .fold(None, |m: Option<f32>, c| Some(m.map_or(c, |m| m.max(c))));
        let right = centres
            .iter()
            .copied()
            .filter(|c| *c > r.letters.1 && c - r.letters.1 < reach)
            .fold(None, |m: Option<f32>, c| Some(m.map_or(c, |m| m.min(c))));
        let glued = |a: f32, b: f32| (crate::rec::paper_run(line, a, b) as f32) < crate::rec::WORD_GAP_MIN * h;
        left.is_some_and(|c| glued(c, r.letters.0)) || right.is_some_and(|c| glued(r.letters.1, c))
    };
    let others: Vec<Reading> = others.iter().filter(|r| !doubtful(r) && fills(r) && !fragment(r)).cloned().collect();
    if others.is_empty() {
        return None;
    }
    // Latin letters that print like the letters of the script around them (or of one the page has,
    // where another model read that script there) are as doubtful as another script's.
    let script_read = |w: Writing, r: &Reading| others.iter().any(|o| o.writing == Some(w) && own(o) && overlaps(o, r));
    let weight = |r: &Reading| {
        let own = r.writing.is_none_or(|w| if r.first { stands(w, r.model, installed) } else { owners(w, installed).contains(&r.model) });
        let mut bonus = match (r.first, own) {
            (true, true) => MARGIN,
            (true, false) => -0.25,
            (false, true) => 0.0,
            (false, false) => -LATIN_PENALTY,
        };
        let text = text_of(&r.glyphs);
        // Letters of one of Latin, Greek and Cyrillic that pass for those of the line's own script.
        if let (Some(rw), Some(m)) = (r.writing, major)
            && rw != m
            && matches!(rw, Writing::Latin | Writing::Greek | Writing::Cyrillic)
            && look_alike_word(&text, m, 1)
            && script_read(m, r)
        {
            bonus = bonus.min(-0.25);
        }
        if r.writing == Some(Writing::Latin) {
            for w in [Writing::Cyrillic, Writing::Greek] {
                if major == Some(w) || !look_alike_word(&text, w, 2) {
                    continue;
                }
                if odd_accent(&text) && script_read(w, r) {
                    bonus = bonus.min(-0.25);
                } else if page.contains(&w) && script_read(w, r) {
                    bonus = bonus.min(0.0);
                }
            }
        }
        (r.hi - r.lo).max(1e-3) * (r.prob.min(letter_prob(r)) - 0.5 + bonus).max(1e-3)
    };
    // Weighted interval scheduling: the set of words that don't overlap with the most weight.
    let mut all: Vec<Reading> = first.into_iter().chain(others.iter().cloned()).collect();
    all.sort_by(|x, y| x.hi.total_cmp(&y.hi));
    let n = all.len();
    let mut best = vec![0f32; n + 1];
    let mut take = vec![false; n];
    let mut prev = vec![0usize; n];
    for j in 0..n {
        let Some(r) = all.get(j) else { continue };
        // How many words end before this one starts.
        let p = all.get(..j).unwrap_or(&[]).iter().rposition(|o| !overlaps(o, r)).map_or(0, |i| i + 1);
        let with = best.get(p).copied().unwrap_or(0.0) + weight(r);
        let without = best.get(j).copied().unwrap_or(0.0);
        if let (Some(b), Some(t), Some(q)) = (best.get_mut(j + 1), take.get_mut(j), prev.get_mut(j)) {
            (*b, *t, *q) = if with > without { (with, true, p) } else { (without, false, p) };
        }
    }
    let mut chosen: Vec<&Reading> = Vec::new();
    let mut j = n;
    while j > 0 {
        if take.get(j - 1).copied().unwrap_or(false) {
            if let Some(x) = all.get(j - 1) {
                chosen.push(x);
            }
            j = prev.get(j - 1).copied().unwrap_or(0);
        } else {
            j -= 1;
        }
    }
    let mut used: Vec<Script> = Vec::new();
    for r in chosen.iter().filter(|r| !r.first) {
        if !used.contains(&r.model) {
            used.push(r.model);
        }
    }
    if used.is_empty() {
        return None;
    }
    let words: Vec<Vec<Glyph>> = chosen.iter().rev().map(|r| r.glyphs.clone()).collect();
    Some((rebuild(line, span, &words), used))
}

/// The one reading of a whole part that replaces the first (`inside`, by `model`), if any: a
/// candidate in the script its model owns, nearly all of it (a Polish line on a Greek page, a
/// Korean line on a Japanese one), read with at least [`ALTERNATE_MIN`], surer than any other
/// such reading in another script (see [`merge_span`] on `context`), and either the first read
/// nothing there, or not in its model's script, or [`MARGIN`] less surely.
fn whole<'a>(
    model: Script,
    inside: &[Glyph],
    candidates: &'a [Candidate],
    installed: &[Script],
    context: &[Writing],
    major: Option<Writing>,
) -> Option<&'a Candidate> {
    /// Mean probability, writing system and the share of the letters in it.
    fn summary(glyphs: &[Glyph]) -> Option<(f32, Option<Writing>, f32, f32)> {
        let shown: Vec<&Glyph> = glyphs.iter().filter(|g| !g.text.trim().is_empty()).collect();
        if shown.is_empty() {
            return None;
        }
        let prob = shown.iter().map(|g| g.prob).sum::<f32>() / shown.len() as f32;
        let w = writing_of(shown.iter().map(|g| g.text.as_str()));
        let letters: Vec<Writing> = shown.iter().flat_map(|g| g.text.chars()).filter_map(writing).collect();
        let pure = if letters.is_empty() { 1.0 } else { letters.iter().filter(|x| Some(**x) == w).count() as f32 / letters.len() as f32 };
        let extent = shown.last().map_or(0.0, |l| l.fu1) - shown.first().map_or(0.0, |f| f.fu0);
        Some((prob, w, pure, extent))
    }
    let kept: Vec<(&Candidate, f32, Writing, f32)> = candidates
        .iter()
        .filter_map(|c| {
            let (prob, w, pure, extent) = summary(&c.read.glyphs)?;
            let w = w?;
            // Mostly letters (not a few digits a pack read in a line of another script), over
            // most of the part.
            let shown: Vec<&Glyph> = c.read.glyphs.iter().filter(|g| !g.text.trim().is_empty()).collect();
            let letters = shown.iter().filter(|g| g.text.chars().any(|ch| writing(ch).is_some())).count();
            let wordy = 2 * letters >= shown.len() && extent >= 0.6;
            (owners(w, installed).contains(&c.model) && pure >= 0.8 && wordy && prob >= ALTERNATE_MIN).then_some((c, prob, w, extent))
        })
        .collect();
    let surest = |of: &mut dyn Iterator<Item = (&'a Candidate, f32, Writing, f32)>| {
        of.fold(None, |best: Option<(&Candidate, f32, Writing, f32)>, x| match best {
            Some(b) if b.1 >= x.1 => Some(b),
            _ => Some(x),
        })
    };
    let (mut c, mut prob, mut w, mut extent) = surest(&mut kept.iter().copied())?;
    // Latin letters that all pass for those of the Cyrillic or Greek line around the part ("py6."
    // for "руб.") give way to a reading in that script.
    if let Some(m) = major.filter(|m| *m != w && matches!(m, Writing::Cyrillic | Writing::Greek))
        && w == Writing::Latin
        && look_alike_word(&text_of(&c.read.glyphs), m, 1)
        && let Some(x) = surest(&mut kept.iter().copied().filter(|x| x.2 == m))
    {
        (c, prob, w, extent) = x;
    }
    let rival = kept.iter().any(|(_, op, ow, oe)| {
        *ow != w
            && *oe >= 0.5 * extent
            && match (context.contains(&w), context.contains(ow)) {
                (true, false) => false,
                (true, true) => *op > prob,
                _ => *op >= prob - AMBIGUOUS,
            }
    });
    if rival {
        return None;
    }
    match summary(inside) {
        // The first read nothing, or only digits and punctuation, or not in its model's script.
        None | Some((_, None, _, _)) => Some(c),
        Some((_, Some(fw), _, _)) if !stands(fw, model, installed) => Some(c),
        Some((fp, _, _, _)) if prob > fp + MARGIN => Some(c),
        _ => None,
    }
}

/// `line` with the glyphs in `span` replaced by `words` (positions as fractions of the line), set
/// off by spaces.
pub(crate) fn rebuild(line: &LineRead, span: (f32, f32), words: &[Vec<Glyph>]) -> LineRead {
    let (a, b) = span;
    let mut glyphs: Vec<Glyph> = line.glyphs.iter().filter(|g| !(a..=b).contains(&((g.fu0 + g.fu1) / 2.0))).cloned().collect();
    let edge = |fu: f32| Glyph { text: " ".into(), fu0: fu, fu1: fu, prob: 1.0 };
    glyphs.push(edge(a));
    for w in words {
        let (Some(head), Some(tail)) = (w.first(), w.last()) else { continue };
        glyphs.push(edge(head.fu0 - 1e-4));
        glyphs.extend(w.iter().cloned());
        glyphs.push(edge(tail.fu1.max(head.fu0) + 1e-4));
    }
    glyphs.push(edge(b));
    glyphs.sort_by(|x, y| x.fu0.total_cmp(&y.fu0));
    // Where a model reads a character varies by about a third of the line's height.
    let tol = if line.ink.is_empty() { 0.0 } else { 0.3 * crate::rec::HEIGHT as f32 / line.ink.len() as f32 };
    let closing = |t: &str| t.starts_with([',', '.', ';', ':', '!', '?', ')', ']', '}', '»', '%', '、', '。', '，']);
    let opening = |t: &str| t.ends_with(['(', '[', '{', '«']);
    // No two spaces in a row, none at either end, none before closing or after opening
    // punctuation; a punctuation mark two models both read next to each other is one.
    let mut out: Vec<Glyph> = Vec::with_capacity(glyphs.len());
    for g in glyphs {
        let space = g.text.trim().is_empty();
        if space && out.last().is_none_or(|l: &Glyph| l.text.trim().is_empty() || opening(&l.text)) {
            continue;
        }
        if !space && closing(&g.text) {
            while out.last().is_some_and(|l| l.text.trim().is_empty()) {
                out.pop();
            }
            if out.last().is_some_and(|l| l.text == g.text && g.fu0 - l.fu1 < tol) {
                continue;
            }
        }
        out.push(g);
    }
    while out.last().is_some_and(|g| g.text.trim().is_empty()) {
        out.pop();
    }
    LineRead {
        confidence: crate::rec::confidence(&out),
        glyphs: out,
        ink: line.ink.clone(),
        core: line.core.clone(),
        rows: line.rows.clone(),
        holes: line.holes.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(t: &str, x: f32, p: f32) -> Glyph {
        Glyph { text: t.into(), fu0: x, fu1: x + 0.02, prob: p }
    }

    fn read(glyphs: Vec<Glyph>) -> LineRead {
        LineRead { confidence: crate::rec::confidence(&glyphs), glyphs, ink: vec![1.0; 100], ..Default::default() }
    }

    #[test]
    fn letters_tell_the_writing_system() {
        assert_eq!(writing('a'), Some(Writing::Latin));
        assert_eq!(writing('ő'), Some(Writing::Latin));
        assert_eq!(writing('ệ'), Some(Writing::Latin));
        assert_eq!(writing('λ'), Some(Writing::Greek));
        assert_eq!(writing('ж'), Some(Writing::Cyrillic));
        assert_eq!(writing('ع'), Some(Writing::Arabic));
        assert_eq!(writing('ש'), Some(Writing::Hebrew));
        assert_eq!(writing('क'), Some(Writing::Devanagari));
        assert_eq!(writing('ก'), Some(Writing::Thai));
        assert_eq!(writing('த'), Some(Writing::Tamil));
        assert_eq!(writing('త'), Some(Writing::Telugu));
        assert_eq!(writing('한'), Some(Writing::Hangul));
        assert_eq!(writing('中'), Some(Writing::Cjk));
        assert_eq!(writing('か'), Some(Writing::Cjk));
        assert_eq!(writing('7'), None);
        assert_eq!(writing('.'), None);
        assert_eq!(writing_of(["Имя:", "Иван", "ok"]), Some(Writing::Cyrillic));
        assert_eq!(writing_of(["12:30"]), None);
        let installed = [Script::Main, Script::Greek, Script::EastSlavic, Script::Cyrillic];
        assert_eq!(owners(Writing::Greek, &installed), [Script::Greek]);
        assert_eq!(owners(Writing::Greek, &[Script::Main]), [Script::Main]);
        assert_eq!(owners(Writing::Cyrillic, &installed), [Script::EastSlavic, Script::Cyrillic]);
        assert!(owners(Writing::Hebrew, &installed).is_empty());
        assert_eq!(owners(Writing::Hebrew, &[Script::Main, Script::Hebrew]), [Script::Hebrew]);
    }

    #[test]
    fn unsure_and_foreign_words_and_unread_ink_are_suspects() {
        let installed = [Script::Main, Script::EastSlavic];
        // "Name: Иван ok": the Cyrillic word is foreign to the main model; "ok" is unsure.
        let glyphs = vec![
            g("N", 0.0, 0.99),
            g("a", 0.05, 0.99),
            g(" ", 0.1, 0.9),
            g("И", 0.3, 0.95),
            g("в", 0.35, 0.95),
            g(" ", 0.4, 0.9),
            g("o", 0.6, 0.6),
            g("k", 0.65, 0.6),
        ];
        let s = suspects(&read(glyphs), &[(0.8, 0.9)], Script::Main, &installed, true, &[]);
        // The Cyrillic word reaches halfway to its neighbours; "ok" runs to the end of the line,
        // taking in the unread ink after it; the two touch, so they are one part.
        assert_eq!(s.len(), 1, "{s:?}");
        assert!((s[0].0 - (0.07 + 0.3) / 2.0).abs() < 1e-4 && s[0].1 == 1.0, "{s:?}");
        // An unsure line in the model's own script, the language detected: its unsure words, not
        // the whole line (a line of many scripts reads worse as a whole).
        let unsure =
            vec![g("E", 0.0, 0.99), g("n", 0.05, 0.99), g(" ", 0.1, 0.9), g("e", 0.3, 0.6), g("v", 0.35, 0.6), g(" ", 0.4, 0.9), g("o", 0.6, 0.7)];
        let s = suspects(&read(unsure), &[], Script::Main, &installed, true, &[]);
        assert!(!s.is_empty() && s[0].0 > 0.05, "{s:?}");
        // A word mixing Greek and Latin letters is one, read surely or not.
        let mix = vec![g("o", 0.1, 0.99), g(" ", 0.2, 0.9), g("O", 0.5, 0.99), g("v", 0.52, 0.99), g("μ", 0.54, 0.99), g("α", 0.56, 0.99)];
        let s = suspects(&read(mix), &[], Script::Main, &installed, false, &[]);
        assert!(s.len() == 1 && s[0].0 > 0.1 && s[0].1 == 1.0, "{s:?}");
        assert!(
            look_alike_mix("'Ovoμα")
                && look_alike_mix("pyсский")
                && !look_alike_mix("Όνομα")
                && !look_alike_mix("12")
                && !look_alike_mix("English日本語")
                && script_mix("f-சி")
                && script_mix("clربى")
                && !script_mix("தமிழ்")
                && !script_mix("PDF文件")
                && !script_mix("12")
        );
        // Given the language, a word read unsurely in the model's own script is no suspect.
        let s = suspects(
            &read(vec![g("o", 0.1, 0.99), g(" ", 0.2, 0.9), g("k", 0.5, 0.7), g("x", 0.55, 0.99)]),
            &[],
            Script::Main,
            &installed,
            false,
            &[],
        );
        assert!(s.is_empty(), "{s:?}");
        // A sure line in the model's own script: nothing.
        let sure = read(vec![g("o", 0.1, 0.99), g("k", 0.15, 0.99)]);
        assert!(suspects(&sure, &[], Script::Main, &installed, true, &[]).is_empty());
        // An unsure line, or one where nothing was read over ink, as a whole.
        let unsure = read(vec![g("o", 0.1, 0.5), g("k", 0.15, 0.6)]);
        assert_eq!(suspects(&unsure, &[], Script::Main, &installed, false, &[]), [(0.0, 1.0)]);
        assert_eq!(suspects(&read(Vec::new()), &[], Script::Main, &installed, false, &[]), [(0.0, 1.0)]);
        let blank = LineRead { ink: vec![0.0; 10], ..Default::default() };
        assert!(suspects(&blank, &[], Script::Main, &installed, false, &[]).is_empty());
    }

    fn text(l: &LineRead) -> String {
        l.glyphs.iter().map(|g| g.text.as_str()).collect()
    }

    /// A candidate reading of a part of a line: words starting at fractions of the part.
    fn cand(model: Script, words: &[(&str, f32, f32)]) -> Candidate {
        let mut glyphs = Vec::new();
        for (t, x, p) in words {
            if !glyphs.is_empty() {
                glyphs.push(Glyph { text: " ".into(), fu0: x - 0.01, fu1: x - 0.01, prob: 1.0 });
            }
            for (i, c) in t.chars().enumerate() {
                glyphs.push(Glyph { text: c.to_string(), fu0: x + i as f32 * 0.05, fu1: x + (i + 1) as f32 * 0.05, prob: *p });
            }
        }
        Candidate { model, read: read(glyphs) }
    }

    #[test]
    fn each_word_is_read_by_the_model_that_owns_its_script() {
        let installed = [Script::Main, Script::Greek, Script::EastSlavic, Script::Korean, Script::Thai, Script::Arabic];
        // "ok ?? ?? e": the main model read the middle (0.2-0.6 of the line) as junk.
        let line = read(vec![
            g("o", 0.0, 0.99),
            g("k", 0.03, 0.99),
            g(" ", 0.1, 0.9),
            g("p", 0.25, 0.7),
            g("y", 0.3, 0.7),
            g(" ", 0.4, 0.9),
            g("x", 0.45, 0.6),
            g(" ", 0.65, 0.9),
            g("e", 0.7, 0.99),
        ]);
        let span = (0.2, 0.6);
        // A Russian word in the first half, a Korean one in the second: each from its own pack,
        // read with the other's junk around it.
        let cands = [
            cand(Script::EastSlavic, &[("ру", 0.1, 0.96), ("ж", 0.6, 0.5)]),
            cand(Script::Korean, &[("러", 0.1, 0.4), ("한국", 0.6, 0.97)]),
            cand(Script::Greek, &[("ρυ", 0.1, 0.8)]),
        ];
        let (merged, used) = merge_span(Script::Main, &line, span, &cands, &installed, &[]).unwrap();
        assert_eq!(text(&merged), "ok ру 한국 e");
        assert!(used.len() == 2 && used.contains(&Script::EastSlavic) && used.contains(&Script::Korean), "{used:?}");
        // Unsure other readings change nothing.
        let unsure = [cand(Script::EastSlavic, &[("ру", 0.1, 0.6)])];
        assert!(merge_span(Script::Main, &line, span, &unsure, &installed, &[]).is_none());
        // Two packs about equally sure in different scripts (Hebrew, which no model reads): neither.
        let hebrew = [cand(Script::Thai, &[("กข", 0.1, 0.82)]), cand(Script::Greek, &[("αβ", 0.1, 0.78)])];
        assert!(merge_span(Script::Main, &line, span, &hebrew, &installed, &[]).is_none());
        // Digits alone are nobody's script: a sure reading of them fills a gap.
        let gap = read(vec![g("a", 0.0, 0.99), g(" ", 0.1, 0.9), g("b", 0.9, 0.99)]);
        let digits = [cand(Script::Arabic, &[("12", 0.3, 0.97)])];
        assert_eq!(text(&merge_span(Script::Main, &gap, span, &digits, &installed, &[]).unwrap().0), "a 12 b");
        // Ink between two wide characters that wasn't read is no gap: no digit goes in there.
        let cjk = read(vec![g("研", 0.25, 0.99), g("修", 0.45, 0.99)]);
        let one = [cand(Script::Arabic, &[("1", 0.4, 0.97)])];
        assert!(merge_span(Script::Main, &cjk, (0.3, 0.42), &one, &installed, &[]).is_none());
    }

    #[test]
    fn a_sure_number_takes_the_place_of_junk_in_a_script_the_first_model_does_not_own() {
        let installed = [Script::Main, Script::Arabic, Script::Hebrew];
        // An Arabic model read a Hebrew date line as Latin junk ("nn2y7nnv"), beside an Arabic word.
        let mut glyphs: Vec<Glyph> = "nn2y7nnv".chars().enumerate().map(|(i, c)| g(&c.to_string(), 0.25 + i as f32 * 0.045, 0.6)).collect();
        glyphs.push(g(" ", 0.65, 1.0));
        glyphs.extend([g("ع", 0.7, 0.95), g("م", 0.75, 0.95)]);
        let line = read(glyphs);
        // The Hebrew pack read a date and a Hebrew word there.
        let hebrew = [cand(Script::Hebrew, &[("2026", 0.1, 0.97), ("שלום", 0.5, 0.95)])];
        let (merged, _) = merge_span(Script::Arabic, &line, (0.2, 0.62), &hebrew, &installed, &[]).unwrap();
        assert!(text(&merged).contains("2026") && text(&merged).contains("שלום"), "{}", text(&merged));
        // A lone digit that passes for a letter does not ("1" for a junk "i").
        let lone = [cand(Script::Hebrew, &[("1", 0.1, 0.97)])];
        assert!(merge_span(Script::Arabic, &line, (0.2, 0.62), &lone, &installed, &[]).is_none());
    }

    #[test]
    fn words_the_pages_model_cannot_write_stand_and_cyrillic_beats_its_latin_look_alikes() {
        let installed = [Script::Main, Script::Greek, Script::Cyrillic];
        let word =
            |t: &str, x: f32, p: f32| -> Vec<Glyph> { t.chars().enumerate().map(|(i, c)| g(&c.to_string(), x + i as f32 * 0.04, p)).collect() };
        // A Russian line on a Greek page: "столица" put in by the Cyrillic pack, then the Greek
        // model's Latin look-alike "py6." for "руб.".
        let mut glyphs = word("столица", 0.0, 0.99);
        glyphs.push(g(" ", 0.5, 1.0));
        glyphs.extend(word("py6.", 0.6, 0.96));
        let line = read(glyphs);
        // The Main model reads "py6." surer than the Cyrillic pack reads "руб.": still, in a
        // Cyrillic line, the Cyrillic reading replaces the part.
        let cands = [cand(Script::Main, &[("py6.", 0.1, 0.98)]), cand(Script::Cyrillic, &[("руб.", 0.1, 0.83)])];
        let (merged, used) = merge_span(Script::Greek, &line, (0.55, 1.0), &cands, &installed, &[]).unwrap();
        assert_eq!(text(&merged), "столица руб.");
        assert_eq!(used, vec![Script::Cyrillic]);
        // Once there, the Cyrillic word stands against a pack's Latin reading of it: the Greek model
        // cannot write Cyrillic, so the model that owns it put it there.
        let again = [cand(Script::Greek, &[("py6.", 0.1, 0.98)])];
        assert!(merge_span(Script::Greek, &merged, (0.55, 1.0), &again, &installed, &[]).is_none());
        assert!(stands(Writing::Cyrillic, Script::Greek, &installed) && !stands(Writing::Latin, Script::Greek, &installed));
    }

    #[test]
    fn words_side_by_side_in_two_scripts_are_no_rivals() {
        let installed = [Script::Main, Script::Arabic, Script::Devanagari, Script::Thai];
        // "العربية हिन्दी ไทย", read by the main model as junk; the Thai model reads the top line of
        // "हिन्दी" as a hyphen in front of "ไทย", so its word reaches into the Hindi one.
        let line = LineRead {
            ink: vec![1.0; 1000],
            ..read(vec![g("x", 0.0, 0.99), g(" ", 0.05, 1.0), g("n", 0.4, 0.3), g(" ", 0.9, 1.0), g("y", 0.95, 0.99)])
        };
        let thai = read(vec![g("-", 0.6, 0.8), g("ไ", 0.8, 0.85), g("ท", 0.84, 0.85), g("ย", 0.88, 0.85)]);
        let cands = [
            cand(Script::Arabic, &[("ةيبرعلا", 0.0, 0.87)]),
            cand(Script::Devanagari, &[("हिन्दी", 0.45, 0.89)]),
            Candidate { model: Script::Thai, read: thai },
        ];
        // Each is the only reading of its script there: the Hindi word is not dropped as a rival of
        // the Thai one (before, both were, and only the Arabic word went in; the Thai word goes in
        // when the rest of the part is read again).
        let (merged, used) = merge_span(Script::Main, &line, (0.1, 0.9), &cands, &installed, &[]).unwrap();
        let t = text(&merged);
        assert!(t.contains("ةيبرعلا") && (t.contains("हिन्दी") || t.contains("ไทย")), "{t}");
        assert!(used.len() >= 2, "{used:?}");
    }

    #[test]
    fn a_letter_of_a_script_found_nowhere_run_into_an_indic_syllable_is_a_part_of_it() {
        let installed = [Script::Main, Script::Tamil, Script::Thai];
        // "மாழி" read by the Tamil model at 0.27-0.38; the left part of "மொ" before it (0.235-0.245)
        // was left unread, and the Thai model reads it as "ด".
        let line = |ink: &[(usize, usize)]| {
            let mut core = vec![0.0f32; 1000];
            for &(a, b) in ink {
                core[a..b].iter_mut().for_each(|d| *d = 1.0);
            }
            LineRead { ink: core.clone(), core, ..read(vec![g("ம", 0.27, 0.98), g("ா", 0.30, 0.98), g("ழ", 0.33, 0.98), g("ி", 0.36, 0.98)]) }
        };
        let cands = [cand(Script::Thai, &[("ด", 0.6, 0.97)])];
        let page = [Writing::Tamil];
        // Run into the syllable: no letter of its own.
        assert!(merge_span(Script::Tamil, &line(&[(235, 450)]), (0.2, 0.265), &cands, &installed, &page).is_none());
        // Set off by a gap between words, or where the page has Thai, it is a word.
        assert!(merge_span(Script::Tamil, &line(&[(235, 245), (265, 450)]), (0.2, 0.265), &cands, &installed, &page).is_some());
        assert!(merge_span(Script::Tamil, &line(&[(235, 450)]), (0.2, 0.265), &cands, &installed, &[Writing::Tamil, Writing::Thai]).is_some());
    }

    #[test]
    fn a_word_placed_a_little_wide_beside_a_number_is_no_rival_of_it() {
        let installed = [Script::Main, Script::EastSlavic];
        // "столица 250 руб." read by the main model with "py6." for "руб."; the Russian pack reads
        // "руб." starting a little to the left, within the tolerance of the end of "250".
        let word = |t: &str, x: f32, p: f32| -> Vec<Glyph> {
            t.chars()
                .enumerate()
                .map(|(i, c)| Glyph { text: c.to_string(), fu0: x + i as f32 * 0.025, fu1: x + i as f32 * 0.025 + 0.02, prob: p })
                .collect()
        };
        let mut glyphs = word("столица", 0.0, 0.99);
        glyphs.push(g(" ", 0.6, 1.0));
        glyphs.extend(word("250", 0.78, 0.89));
        glyphs.push(g(" ", 0.87, 1.0));
        glyphs.extend(word("py6.", 0.897, 0.99));
        let line = LineRead { ink: vec![1.0; 500], ..read(glyphs) };
        // In the part's own fractions (0.76-1.0): "руб." from 0.875 of the line.
        let span = (0.76, 1.0);
        let at = |x: f32| (x - span.0) / (span.1 - span.0);
        let rub: Vec<Glyph> = "руб."
            .chars()
            .enumerate()
            .map(|(i, c)| Glyph { text: c.to_string(), fu0: at(0.875 + i as f32 * 0.028), fu1: at(0.875 + i as f32 * 0.028 + 0.02), prob: 0.96 })
            .collect();
        let cands = [Candidate { model: Script::EastSlavic, read: read(rub) }];
        let (merged, _) = merge_span(Script::Main, &line, span, &cands, &installed, &[Writing::Latin, Writing::Cyrillic]).unwrap();
        assert!(text(&merged).ends_with("250 руб."), "{}", text(&merged));
    }

    #[test]
    fn short_look_alikes_read_unsurely_are_read_again_where_the_script_is() {
        let page = [Writing::Latin, Writing::Cyrillic];
        let word =
            |t: &str, x: f32, p: f32| -> Vec<Glyph> { t.chars().enumerate().map(|(i, c)| g(&c.to_string(), x + i as f32 * 0.03, p)).collect() };
        let mut glyphs = word("English", 0.0, 0.99);
        glyphs.push(g(" ", 0.3, 1.0));
        glyphs.extend(word("py", 0.4, 0.67));
        glyphs.push(g(" ", 0.6, 1.0));
        glyphs.extend(word("all", 0.7, 0.99));
        let (spans, scripts) = look_alike_parts(&read(glyphs.clone()), &page);
        assert_eq!((spans.len(), scripts), (1, vec![Writing::Cyrillic]));
        // Read surely, or on a page without Cyrillic, two letters are just a Latin word.
        for g in glyphs.iter_mut().filter(|g| g.text == "p" || g.text == "y") {
            g.prob = 0.95;
        }
        assert!(look_alike_parts(&read(glyphs.clone()), &page).0.is_empty());
        assert!(look_alike_parts(&read(glyphs), &[Writing::Latin]).0.is_empty());
    }

    #[test]
    fn latin_look_alikes_of_cyrillic_and_greek_are_doubtful_where_that_script_is() {
        let installed = [Script::Main, Script::Greek, Script::EastSlavic, Script::Cyrillic];
        assert!(look_alike_word("pycckuǔ", Writing::Cyrillic, 2) && look_alike_word("py6.", Writing::Cyrillic, 2));
        assert!(!look_alike_word("Windows", Writing::Cyrillic, 2) && !look_alike_word("a", Writing::Cyrillic, 2));
        assert!(look_alike_word("ε", Writing::Cyrillic, 1) && look_alike_word("I", Writing::Cyrillic, 1));
        // "LeHa:" for "Цена:" (models read Ц as L).
        assert!(look_alike_word("LeHa:", Writing::Cyrillic, 2));
        assert!(odd_accent("pycckuǔ") && !odd_accent("Zażółć"));
        assert_eq!(latin_base('Ü'), Some('U'));
        assert_eq!(latin_base('ł'), Some('l'));
        assert_eq!(latin_base('ı'), Some('i'));
        assert_eq!(latin_base('ệ'), Some('e'));
        assert_eq!(latin_base('ж'), None);
        assert!(same_letters_but_accents("Ş", "S") && same_letters_but_accents("ąć", "ac") && !same_letters_but_accents("S", "S"));
        // "Цена: 1 250 py6.": the main model read "руб." as Latin letters, surely; the Russian
        // model reads it less surely. In a Russian line the Latin look-alikes lose.
        let line = read(vec![
            g("Ц", 0.0, 0.99),
            g("е", 0.03, 0.99),
            g("н", 0.06, 0.99),
            g("а", 0.09, 0.99),
            g(" ", 0.12, 0.9),
            g("p", 0.82, 0.96),
            g("y", 0.83, 0.96),
            g("6", 0.84, 0.96),
            g(".", 0.85, 0.96),
        ]);
        let span = (0.8, 1.0);
        let cands = [cand(Script::Main, &[("py6.", 0.1, 0.98)]), cand(Script::EastSlavic, &[("руб.", 0.1, 0.83)])];
        let (m, _) = merge_span(Script::Main, &line, span, &cands, &installed, &[Writing::Cyrillic]).unwrap();
        assert_eq!(text(&m), "Цена руб.");
        // The same word in an English line stays Latin.
        let english =
            read(vec![g("P", 0.0, 0.99), g("a", 0.03, 0.99), g("y", 0.06, 0.99), g(" ", 0.12, 0.9), g("p", 0.85, 0.96), g("y", 0.88, 0.96)]);
        assert!(merge_span(Script::Main, &english, span, &cands, &installed, &[]).is_none());
        // A Latin word on a page with Cyrillic, all look-alikes and with an accent no European
        // language writes, is a doubtful part even when read surely.
        let mixed = read(vec![
            g("a", 0.0, 0.99),
            g("n", 0.03, 0.99),
            g("d", 0.06, 0.99),
            g(" ", 0.1, 0.9),
            g("p", 0.3, 0.95),
            g("y", 0.33, 0.95),
            g("ǔ", 0.36, 0.95),
        ]);
        assert!(suspects(&mixed, &[], Script::Main, &installed, false, &[]).is_empty());
        let s = suspects(&mixed, &[], Script::Main, &installed, false, &[Writing::Cyrillic]);
        assert!(s.len() == 1 && s[0].0 > 0.06 && s[0].1 == 1.0, "{s:?}");
        let (parts, scripts) = look_alike_parts(&mixed, &[Writing::Cyrillic]);
        assert!(parts.len() == 1 && scripts == [Writing::Cyrillic], "{parts:?} {scripts:?}");
        assert!(look_alike_parts(&mixed, &[]).0.is_empty());
    }

    #[test]
    fn close_words_of_one_reading_both_count_and_sure_digits_make_no_rival() {
        let installed = [Script::Main, Script::Arabic, Script::Hebrew];
        // A Hebrew line read by the Arabic model as junk; the main model reads it as one junk word
        // of sure digits and unsure letters, the Hebrew pack as two words close together.
        let line = read(vec![g("7", 0.1, 0.8), g("N", 0.3, 0.8), g("n", 0.5, 0.6), g("μ", 0.7, 0.8)]);
        let span = (0.0, 1.0);
        let mut main = cand(Script::Main, &[("2026xnnv", 0.0, 0.9)]);
        for (k, g) in main.read.glyphs.iter_mut().enumerate() {
            g.prob = if k < 4 { 1.0 } else { 0.55 };
        }
        // Two Hebrew words a hair apart (closer than a model's placement varies).
        let hebrew = cand(Script::Hebrew, &[("אבגד", 0.0, 0.95), ("הוזח", 0.205, 0.95)]);
        let (m, used) = merge_span(Script::Arabic, &line, span, &[main, hebrew], &installed, &[]).unwrap();
        assert_eq!((text(&m).as_str(), used), ("אבגד הוזח", vec![Script::Hebrew]));
    }

    #[test]
    fn a_packs_plain_latin_letter_confirms_the_main_models_accented_one() {
        let installed = [Script::Main, Script::Greek, Script::Thai];
        // A Greek page's model read junk over "Ş"; the Thai pack reads "S" surely (its list has no
        // "Ş"), the main model reads "Ş" less surely: the main model's accent counts.
        let line = read(vec![g("ς", 0.3, 0.59)]);
        let span = (0.2, 0.6);
        let cands = [cand(Script::Thai, &[("S", 0.2, 0.95)]), cand(Script::Main, &[("Ş", 0.2, 0.6)])];
        let (m, used) = merge_span(Script::Greek, &line, span, &cands, &installed, &[]).unwrap();
        assert_eq!((text(&m).as_str(), used), ("Ş", vec![Script::Main]));
        // On a degraded list of letters the packs are less sure of "s" (0.8) and the main model of
        // "ş" (0.4): still the accent counts.
        let cands = [cand(Script::Thai, &[("s", 0.2, 0.8)]), cand(Script::Main, &[("ş", 0.2, 0.4)])];
        let (m, used) = merge_span(Script::Greek, &line, span, &cands, &installed, &[]).unwrap();
        assert_eq!((text(&m).as_str(), used), ("ş", vec![Script::Main]));
    }

    #[test]
    fn the_first_reading_stands_in_its_own_script_unless_another_is_clearly_surer() {
        let installed = [Script::Main, Script::Greek, Script::EastSlavic];
        let line = read(vec![g("к", 0.3, 0.7), g("о", 0.32, 0.7)]);
        let span = (0.2, 0.6);
        // Greek letters a little surer than the Russian model's own: the Russian stays.
        assert!(merge_span(Script::EastSlavic, &line, span, &[cand(Script::Greek, &[("κο", 0.25, 0.8)])], &installed, &[]).is_none());
        // Surer by more than the margin: replaced.
        let (m, _) = merge_span(Script::EastSlavic, &line, span, &[cand(Script::Greek, &[("κο", 0.25, 0.95)])], &installed, &[]).unwrap();
        assert_eq!(text(&m), "κο");
        // A Greek model reading Latin letters doesn't count; the main model reading them does.
        let line = read(vec![g("Z", 0.3, 0.95), g("a", 0.32, 0.95)]);
        let (m, used) = merge_span(Script::Greek, &line, span, &[cand(Script::Main, &[("Żą", 0.25, 0.9)])], &installed, &[]).unwrap();
        assert_eq!((text(&m).as_str(), used), ("Żą", vec![Script::Main]));
    }
}
