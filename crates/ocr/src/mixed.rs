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
/// it when the line as a whole is unsure; otherwise ink nothing was read in (`unread`, from
/// [`crate::rec::unread_ink`]) and words in a script `model` doesn't own or mixing Latin, Greek
/// and Cyrillic letters ([`look_alike_mix`]), and, when
/// `eager` (the language is detected, not given), words read unsurely. A word's part reaches
/// halfway to its neighbours on either side, so it holds the whole word and none of the next;
/// parts that touch are joined.
pub(crate) fn suspects(line: &LineRead, unread: &[(f32, f32)], model: Script, installed: &[Script], eager: bool) -> Vec<(f32, f32)> {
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
    if line.confidence < LOST_LINE || (unsure && (eager || foreign_share >= 0.2)) {
        return vec![(0.0, 1.0)];
    }
    join(doubtful_words(line, unread, (0.0, 1.0), if eager { UNSURE } else { 0.0 }, |t| foreign(t) || look_alike_mix(t)), true)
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
            let own = writing_of(w.iter().map(|g| g.text.as_str())).is_none_or(|x| owners(x, installed).contains(&model));
            let (lo, hi) = (first.fu0, last.fu1.max(first.fu0));
            (prob >= UNSURE && own).then_some(((lo, hi), ((lo - margin).max(0.0), (hi + margin).min(1.0))))
        })
        .collect()
}

/// Whether a word mixes Latin, Greek and Cyrillic letters ("'Ovoμα" for "Όνομα", "θ0ll" for
/// "θ0∥"): letters of one script read as look-alikes of another's, worth reading again whoever
/// read it.
fn look_alike_mix(text: &str) -> bool {
    let ws: Vec<Writing> = text.chars().filter_map(writing).collect();
    ws.iter().all(|w| matches!(w, Writing::Latin | Writing::Greek | Writing::Cyrillic)) && ws.first().is_some_and(|f| ws.iter().any(|w| w != f))
}

/// The parts of `span` of a line worth a closer look after the other models' words were merged
/// into it ([`merge_span`]): ink still unread, and words still unsure, each on its own (a part
/// holding words in several scripts reads worse with every model than each word alone).
pub(crate) fn holes(line: &LineRead, unread: &[(f32, f32)], span: (f32, f32)) -> Vec<(f32, f32)> {
    let unread: Vec<(f32, f32)> = unread.iter().map(|&(a, b)| (a.max(span.0), b.min(span.1))).filter(|(a, b)| b > a).collect();
    join(doubtful_words(line, &unread, span, UNSURE, |_| false), false)
}

/// `unread`, and the parts of the words in `span` read with less than `unsure` or whose text is
/// `foreign`, each reaching halfway to its neighbours.
fn doubtful_words(line: &LineRead, unread: &[(f32, f32)], span: (f32, f32), unsure: f32, foreign: impl Fn(&str) -> bool) -> Vec<(f32, f32)> {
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
        if prob >= unsure && !foreign(&text) {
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
        out.push(Reading { model, glyphs, lo, hi, prob, writing, first });
    }
    out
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
) -> Option<(LineRead, Vec<Script>)> {
    let (a, b) = span;
    let k = b - a;
    let within = |g: &Glyph| (a..=b).contains(&((g.fu0 + g.fu1) / 2.0));
    let inside: Vec<Glyph> = line.glyphs.iter().filter(|g| within(g)).cloned().collect();
    // The first reading's words, but junk it was unsure of in a script its model doesn't own.
    let first: Vec<Reading> = readings(model, &inside, true, |f| f)
        .into_iter()
        .filter(|r| r.prob >= 0.5 || r.writing.is_none_or(|w| owners(w, installed).contains(&model)))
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
    let others: Vec<Reading> =
        candidates.iter().flat_map(|c| readings(c.model, &c.read.glyphs, false, |f| a + f * k)).filter(|r| eligible(r)).collect();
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
    let overlaps = |x: &Reading, y: &Reading| x.lo < y.hi + tol && y.lo < x.hi + tol;
    if let Some(c) = whole(model, &inside, candidates, installed, &context) {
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
            };
            let main =
                LineRead { confidence: crate::rec::confidence(&inside), glyphs: inside.clone(), ink: Vec::new(), core: Vec::new(), rows: Vec::new() };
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
            let Some(ow) = o.writing.filter(|w| *w != rw && own(o) && overlaps(r, o) && o.hi - o.lo >= 0.5 * (r.hi - r.lo)) else { return false };
            match (context.contains(&rw), context.contains(&ow)) {
                (true, false) => false,
                (true, true) => o.prob > r.prob,
                _ => o.prob >= r.prob - AMBIGUOUS,
            }
        })
    };
    // Digits and punctuation from another model only fill gaps in the first reading, well clear
    // of its letters (the ink between two wide Chinese characters is no gap).
    let clear = if line.ink.is_empty() { 0.0 } else { 0.6 * crate::rec::HEIGHT as f32 / line.ink.len() as f32 };
    let near = |r: &Reading| {
        line.glyphs.iter().filter(|g| !g.text.trim().is_empty()).any(|g| (g.fu0 + g.fu1) / 2.0 > r.lo - clear && (g.fu0 + g.fu1) / 2.0 < r.hi + clear)
    };
    let fills = |r: &Reading| r.writing.is_some() || (!first.iter().any(|f| overlaps(f, r)) && !near(r));
    let others: Vec<Reading> = others.iter().filter(|r| !doubtful(r) && fills(r)).cloned().collect();
    if others.is_empty() {
        return None;
    }
    let weight = |r: &Reading| {
        let own = r.writing.is_none_or(|w| owners(w, installed).contains(&r.model));
        let bonus = match (r.first, own) {
            (true, true) => MARGIN,
            (true, false) => -0.25,
            (false, true) => 0.0,
            (false, false) => -LATIN_PENALTY,
        };
        (r.hi - r.lo).max(1e-3) * (r.prob - 0.5 + bonus).max(1e-3)
    };
    // Weighted interval scheduling: the set of words that don't overlap with the most weight.
    let mut all: Vec<Reading> = first.into_iter().chain(others).collect();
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
fn whole<'a>(model: Script, inside: &[Glyph], candidates: &'a [Candidate], installed: &[Script], context: &[Writing]) -> Option<&'a Candidate> {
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
    let (c, prob, w, extent) = kept.iter().copied().fold(None, |best: Option<(&Candidate, f32, Writing, f32)>, x| match best {
        Some(b) if b.1 >= x.1 => Some(b),
        _ => Some(x),
    })?;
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
        Some((_, Some(fw), _, _)) if !owners(fw, installed).contains(&model) => Some(c),
        Some((fp, _, _, _)) if prob > fp + MARGIN => Some(c),
        _ => None,
    }
}

/// `line` with the glyphs in `span` replaced by `words` (positions as fractions of the line), set
/// off by spaces.
fn rebuild(line: &LineRead, span: (f32, f32), words: &[Vec<Glyph>]) -> LineRead {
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
    LineRead { confidence: crate::rec::confidence(&out), glyphs: out, ink: line.ink.clone(), core: line.core.clone(), rows: line.rows.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(t: &str, x: f32, p: f32) -> Glyph {
        Glyph { text: t.into(), fu0: x, fu1: x + 0.02, prob: p }
    }

    fn read(glyphs: Vec<Glyph>) -> LineRead {
        LineRead { confidence: crate::rec::confidence(&glyphs), glyphs, ink: vec![1.0; 100], core: Vec::new(), rows: Vec::new() }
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
        let s = suspects(&read(glyphs), &[(0.8, 0.9)], Script::Main, &installed, true);
        // The Cyrillic word reaches halfway to its neighbours; "ok" runs to the end of the line,
        // taking in the unread ink after it; the two touch, so they are one part.
        assert_eq!(s.len(), 1, "{s:?}");
        assert!((s[0].0 - (0.07 + 0.3) / 2.0).abs() < 1e-4 && s[0].1 == 1.0, "{s:?}");
        // A word mixing Greek and Latin letters is one, read surely or not.
        let mix = vec![g("o", 0.1, 0.99), g(" ", 0.2, 0.9), g("O", 0.5, 0.99), g("v", 0.52, 0.99), g("μ", 0.54, 0.99), g("α", 0.56, 0.99)];
        let s = suspects(&read(mix), &[], Script::Main, &installed, false);
        assert!(s.len() == 1 && s[0].0 > 0.1 && s[0].1 == 1.0, "{s:?}");
        assert!(
            look_alike_mix("'Ovoμα")
                && look_alike_mix("pyсский")
                && !look_alike_mix("Όνομα")
                && !look_alike_mix("12")
                && !look_alike_mix("English日本語")
        );
        // Given the language, a word read unsurely in the model's own script is no suspect.
        let s =
            suspects(&read(vec![g("o", 0.1, 0.99), g(" ", 0.2, 0.9), g("k", 0.5, 0.7), g("x", 0.55, 0.99)]), &[], Script::Main, &installed, false);
        assert!(s.is_empty(), "{s:?}");
        // A sure line in the model's own script: nothing.
        let sure = read(vec![g("o", 0.1, 0.99), g("k", 0.15, 0.99)]);
        assert!(suspects(&sure, &[], Script::Main, &installed, true).is_empty());
        // An unsure line, or one where nothing was read over ink, as a whole.
        let unsure = read(vec![g("o", 0.1, 0.5), g("k", 0.15, 0.6)]);
        assert_eq!(suspects(&unsure, &[], Script::Main, &installed, false), [(0.0, 1.0)]);
        assert_eq!(suspects(&read(Vec::new()), &[], Script::Main, &installed, false), [(0.0, 1.0)]);
        let blank = LineRead { glyphs: Vec::new(), confidence: 0.0, ink: vec![0.0; 10], core: Vec::new(), rows: Vec::new() };
        assert!(suspects(&blank, &[], Script::Main, &installed, false).is_empty());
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
        let (merged, used) = merge_span(Script::Main, &line, span, &cands, &installed).unwrap();
        assert_eq!(text(&merged), "ok ру 한국 e");
        assert!(used.len() == 2 && used.contains(&Script::EastSlavic) && used.contains(&Script::Korean), "{used:?}");
        // Unsure other readings change nothing.
        let unsure = [cand(Script::EastSlavic, &[("ру", 0.1, 0.6)])];
        assert!(merge_span(Script::Main, &line, span, &unsure, &installed).is_none());
        // Two packs about equally sure in different scripts (Hebrew, which no model reads): neither.
        let hebrew = [cand(Script::Thai, &[("กข", 0.1, 0.82)]), cand(Script::Greek, &[("αβ", 0.1, 0.78)])];
        assert!(merge_span(Script::Main, &line, span, &hebrew, &installed).is_none());
        // Digits alone are nobody's script: a sure reading of them fills a gap.
        let gap = read(vec![g("a", 0.0, 0.99), g(" ", 0.1, 0.9), g("b", 0.9, 0.99)]);
        let digits = [cand(Script::Arabic, &[("12", 0.3, 0.97)])];
        assert_eq!(text(&merge_span(Script::Main, &gap, span, &digits, &installed).unwrap().0), "a 12 b");
        // Ink between two wide characters that wasn't read is no gap: no digit goes in there.
        let cjk = read(vec![g("研", 0.25, 0.99), g("修", 0.45, 0.99)]);
        let one = [cand(Script::Arabic, &[("1", 0.4, 0.97)])];
        assert!(merge_span(Script::Main, &cjk, (0.3, 0.42), &one, &installed).is_none());
    }

    #[test]
    fn the_first_reading_stands_in_its_own_script_unless_another_is_clearly_surer() {
        let installed = [Script::Main, Script::Greek, Script::EastSlavic];
        let line = read(vec![g("к", 0.3, 0.7), g("о", 0.32, 0.7)]);
        let span = (0.2, 0.6);
        // Greek letters a little surer than the Russian model's own: the Russian stays.
        assert!(merge_span(Script::EastSlavic, &line, span, &[cand(Script::Greek, &[("κο", 0.25, 0.8)])], &installed).is_none());
        // Surer by more than the margin: replaced.
        let (m, _) = merge_span(Script::EastSlavic, &line, span, &[cand(Script::Greek, &[("κο", 0.25, 0.95)])], &installed).unwrap();
        assert_eq!(text(&m), "κο");
        // A Greek model reading Latin letters doesn't count; the main model reading them does.
        let line = read(vec![g("Z", 0.3, 0.95), g("a", 0.32, 0.95)]);
        let (m, used) = merge_span(Script::Greek, &line, span, &[cand(Script::Main, &[("Żą", 0.25, 0.9)])], &installed).unwrap();
        assert_eq!((text(&m).as_str(), used), ("Żą", vec![Script::Main]));
    }
}
