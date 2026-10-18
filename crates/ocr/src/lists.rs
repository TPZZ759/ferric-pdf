//! Lists of single letters ("ά έ ή ί ό", "є ї і ґ Є Ї І Ґ", "ü ş ı ö ç"), settled letter by
//! letter once the line is read: every letter of a list ([`crate::rec::letter_list`]) is a word of
//! its own, and is read once more on its own by the model of the script the line is in, allowed
//! only that script's letters ([`script`]). A model reading a whole line reads a list as it reads
//! words, by what letters usually follow each other, and takes an odd letter for a common one of
//! another alphabet ("ó" for "ώ", "I" for "І"); read alone and in its own alphabet it is read for
//! its shape. The line's own reading of a letter stays unless the reading alone is surer
//! ([`choose`]).

use crate::mixed::{Writing, major_writing, writing, writing_of};
use crate::rec::{Glyph, LineRead};

/// How much surer a letter read alone must be to replace the line's reading of it, when that is
/// in the line's script.
const SWAP_MARGIN: f32 = 0.1;
/// A letter read alone counts from this probability…
const ALONE_MIN: f32 = 0.5;
/// …but replaces a digit read in a list (more surely than the digit was read) from this one.
const DIGIT_SWAP: f32 = 0.4;
/// The paper between the letters of a list read as one word is typically at least this share of
/// the typical paper between those read apart ([`read_as_list`])…
const LIST_EVEN: f32 = 0.75;
/// …and everywhere at least this share.
const LIST_EVEN_MIN: f32 = 0.4;
/// A letter of a run read alone counts from this probability ([`settle_run`]: every letter must
/// read as the run's).
const RUN_MIN: f32 = 0.4;

/// The script of a line's lists of letters: the one most of the line's surely read letters are in
/// (of Latin, Greek and Cyrillic), else the one most of all its letters are in.
pub(crate) fn script(line: &LineRead) -> Option<Writing> {
    let w = major_writing(&line.glyphs).or_else(|| writing_of(line.glyphs.iter().map(|g| g.text.as_str())))?;
    matches!(w, Writing::Latin | Writing::Greek | Writing::Cyrillic).then_some(w)
}

/// The letters of lists ([`crate::rec::letter_list`]) that are lists indeed, in runs of at least
/// three letters at most a line height apart:
/// - each read as one character at most, two thirds of them letters;
/// - a word of the reading holding one of them holds no letter outside the run (the narrow
///   letters of "la mairie" are no list);
/// - at least a quarter of the places between two of them have a space read, and where none was,
///   the paper between them is about as wide as where one was ([`LIST_EVEN`], [`LIST_EVEN_MIN`]):
///   the letters of a word stand closer than words do, also in a monospaced font or a line set
///   wide, where they stand as far apart as a list's; but a model may read a list as words
///   ("üş1öç").
pub(crate) fn read_as_list(line: &LineRead, spans: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let w = if line.core.is_empty() { line.ink.len() } else { line.core.len() } as f32;
    let near = if w > 0.0 { crate::rec::HEIGHT as f32 / w } else { 0.0 };
    let centre = |g: &Glyph| (g.fu0 + g.fu1) / 2.0;
    let words = crate::rec::word_ranges(&line.glyphs);
    let mut out: Vec<(f32, f32)> = Vec::new();
    let mut run: Vec<(f32, f32)> = Vec::new();
    let flush = |run: &mut Vec<(f32, f32)>, out: &mut Vec<(f32, f32)>| {
        let within = |x: f32| run.iter().any(|&(a, b)| (a..=b).contains(&x));
        let shown: Vec<Vec<usize>> = run
            .iter()
            .map(|&(a, b)| {
                (0..line.glyphs.len())
                    .filter(|&i| line.glyphs.get(i).is_some_and(|g| !g.text.trim().is_empty() && (a..=b).contains(&centre(g))))
                    .collect()
            })
            .collect();
        let text = |i: usize| line.glyphs.get(i).map_or("", |g| g.text.as_str());
        let word_of = |i: usize| words.iter().position(|&(a, b)| (a..b).contains(&i));
        let single = shown.iter().all(|s| s.len() <= 1);
        let read: Vec<Option<usize>> = shown.iter().map(|s| s.first().copied()).collect();
        let filled = read.iter().flatten().count();
        let letters = read.iter().flatten().filter(|&&i| text(i).chars().any(char::is_alphabetic)).count();
        // The words of the reading with a character in the run lie in it.
        let whole = words.iter().all(|&(a, b)| {
            let glyphs = line.glyphs.get(a..b).unwrap_or(&[]);
            !glyphs.iter().any(|g| within(centre(g)))
                || glyphs.iter().filter(|g| g.text.chars().any(char::is_alphanumeric)).all(|g| within(centre(g)))
        });
        // Neighbours read as one word, and the widest paper between neighbours read apart.
        let mut spaced: Vec<usize> = Vec::new();
        let mut close: Vec<(usize, usize, Option<usize>)> = Vec::new();
        for k in 1..run.len() {
            let (Some(&(a0, a1)), Some(&(b0, b1))) = (run.get(k - 1), run.get(k)) else { continue };
            let paper = crate::rec::paper_run(line, (a0 + a1) / 2.0, (b0 + b1) / 2.0);
            match (read.get(k - 1).copied().flatten().map(word_of), read.get(k).copied().flatten().map(word_of)) {
                (Some(Some(x)), Some(Some(y))) if x == y => close.push((k, paper, Some(x))),
                _ => spaced.push(paper),
            }
        }
        spaced.sort_unstable();
        let typical = spaced.get(spaced.len() / 2).copied().unwrap_or(0) as f32;
        // Where none was read, about as much paper as where one was: typically
        // ([`LIST_EVEN`]) and everywhere ([`LIST_EVEN_MIN`]).
        let mut papers: Vec<usize> = close.iter().map(|c| c.1).collect();
        papers.sort_unstable();
        let even = papers.get(papers.len() / 2).is_none_or(|&m| m as f32 >= LIST_EVEN * typical)
            && papers.first().is_none_or(|&m| m as f32 >= LIST_EVEN_MIN * typical);
        if run.len() >= 3
            && 2 * filled >= run.len()
            && single
            && whole
            && 3 * letters >= 2 * filled
            && even
            && 4 * spaced.len() >= close.len() + spaced.len()
        {
            out.append(run);
        }
        run.clear();
    };
    for &s in spans {
        if run.last().is_some_and(|l| s.0 - l.1 > near) {
            flush(&mut run, &mut out);
        }
        run.push(s);
    }
    flush(&mut run, &mut out);
    out
}

/// Whether a model's character `s` is a letter a list in `script` may hold: one letter of that
/// script (for Latin, not the caron vowels of Pinyin, which no European language writes).
pub(crate) fn allowed(s: &str, script: Writing) -> bool {
    let mut chars = s.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return false };
    writing(c) == Some(script) && !(script == Writing::Latin && matches!(c as u32, 0x01CD..=0x01DC))
}

/// Letters of another alphabet that print exactly like a letter of `script` (Cyrillic or Greek),
/// and that letter: what is left of a list letter read in the wrong alphabet when nothing surer
/// is read alone.
fn look_alike(c: char, script: Writing) -> Option<char> {
    let (from, to) = match script {
        Writing::Cyrillic => ("iIïÏjJsSeaocpxyëEAOCPXTHKMB", "іІїЇјЈѕЅеаосрхуёЕАОСРХТНКМВ"),
        Writing::Greek => ("oOóïüúvuiíABEZHIKMNPTYX", "οΟόϊϋύνυιίΑΒΕΖΗΙΚΜΝΡΤΥΧ"),
        _ => return None,
    };
    from.chars().position(|f| f == c).and_then(|i| to.chars().nth(i))
}

/// The letter a list letter becomes: `current` is what the line's reading has there (glyphs, maybe
/// none), `alone` what the letter read alone in the line's `script` gives (its best glyph).
/// - Nothing read there: the letter read alone, if sure enough ([`ALONE_MIN`]); a digit read there
///   gives way to a letter read alone more surely than it (from [`DIGIT_SWAP`]).
/// - A reading that differs only in case keeps the line's case (a letter alone loses its size
///   against the others: "Ö" reads "ö").
/// - Read in another alphabet (or as a mark): the letter read alone; failing that, the letter of
///   the script it prints exactly like ([`look_alike`]: "I" in a Ukrainian list is "І").
/// - Read in the line's script: the letter read alone only when [`SWAP_MARGIN`] surer.
///
/// `None` keeps the line's reading.
pub(crate) fn choose(current: &[Glyph], alone: Option<(&str, f32)>, script: Writing) -> Option<String> {
    let shown: Vec<&Glyph> = current.iter().filter(|g| !g.text.trim().is_empty()).collect();
    let text: String = shown.iter().map(|g| g.text.as_str()).collect();
    let prob = if shown.is_empty() { 0.0 } else { shown.iter().map(|g| g.prob).sum::<f32>() / shown.len() as f32 };
    let alone = alone.filter(|(t, _)| !t.trim().is_empty());
    // A digit read for a letter ("1" for "І") gives way to a letter read alone more surely.
    if !text.is_empty() && text.chars().all(|c| c.is_numeric()) {
        return alone.filter(|(_, p)| *p >= DIGIT_SWAP && *p > prob).map(|(t, _)| t.to_string());
    }
    let alone = alone.filter(|(_, p)| *p >= ALONE_MIN);
    if text.is_empty() {
        return alone.map(|(t, _)| t.to_string());
    }
    if let Some((t, _)) = alone
        && t.to_lowercase() == text.to_lowercase()
    {
        return None;
    }
    if writing_of([text.as_str()]) != Some(script) {
        if let Some((t, _)) = alone {
            return Some(t.to_string());
        }
        let mut chars = text.chars();
        return match (chars.next(), chars.next()) {
            (Some(c), None) => look_alike(c, script).map(String::from),
            _ => None,
        };
    }
    match alone {
        Some((t, p)) if p >= prob + SWAP_MARGIN => Some(t.to_string()),
        _ => None,
    }
}

/// Columns at least this dark are a letter's ink, when cutting a word into letters ([`blobs`])…
const BLOB_INK: f32 = 0.5;
/// …each with paper either side, at most this much (a fraction of the line height)…
const BLOB_PAD: f32 = 0.1;
/// …and cut into groups where the paper is this many times as wide as typical ([`letter_groups`]).
const GROUP_GAP: f32 = 2.5;

/// The runs of dark columns in `region` of a line (fractions along its cut), in pixels of the
/// cut, and the region's ends in pixels.
fn ink_runs(line: &LineRead, region: (f32, f32)) -> (Vec<(usize, usize)>, usize, usize) {
    let prof = if line.core.is_empty() { &line.ink } else { &line.core };
    let width = prof.len();
    let w = width as f32;
    let (x0, x1) = (((region.0.clamp(0.0, 1.0) * w) as usize).min(width), ((region.1.clamp(0.0, 1.0) * w).ceil() as usize).min(width));
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    for x in x0..=x1 {
        let dark = x < x1 && prof.get(x).is_some_and(|d| *d >= BLOB_INK);
        match (dark, start) {
            (true, None) => start = Some(x),
            (false, Some(s)) => {
                runs.push((s, x));
                start = None;
            }
            _ => {}
        }
    }
    (runs, x0, x1)
}

/// `runs` (pixels of a cut `width` wide, within `x0..x1`) as fractions of the cut, each with up to
/// [`BLOB_PAD`] of the paper either side.
fn padded(runs: &[(usize, usize)], x0: usize, x1: usize, width: usize) -> Vec<(f32, f32)> {
    let (w, pad) = (width.max(1) as f32, BLOB_PAD * crate::rec::HEIGHT as f32);
    (0..runs.len())
        .filter_map(|k| {
            let &(a, b) = runs.get(k)?;
            let before = k.checked_sub(1).and_then(|p| runs.get(p)).map_or(a.saturating_sub(x0), |p| a - p.1) as f32;
            let after = runs.get(k + 1).map_or(x1.saturating_sub(b), |n| n.0 - b) as f32;
            Some(((a as f32 - (before / 2.0).min(pad)) / w, (b as f32 + (after / 2.0).min(pad)) / w))
        })
        .collect()
}

/// The letters of `region` of a line (fractions along its cut), from its ink: runs of dark columns
/// with paper between them, each with up to [`BLOB_PAD`] of the paper either side; in groups, cut
/// where the paper between two letters is much wider than between the others (two words side by
/// side: at least [`GROUP_GAP`] times the typical gap and a tenth of the line height).
pub(crate) fn letter_groups(line: &LineRead, region: (f32, f32)) -> Vec<Vec<(f32, f32)>> {
    let width = if line.core.is_empty() { line.ink.len() } else { line.core.len() };
    if width == 0 {
        return Vec::new();
    }
    let (runs, x0, x1) = ink_runs(line, region);
    let mut gaps: Vec<usize> = runs.windows(2).filter_map(|p| Some(p.get(1)?.0 - p.first()?.1)).collect();
    gaps.sort_unstable();
    let typical = gaps.get(gaps.len().saturating_sub(1) / 2).copied().unwrap_or(0) as f32;
    // (And at every gap as wide as one between words: no run has one.)
    let h = crate::rec::HEIGHT as f32;
    let wide = (GROUP_GAP * typical).max(0.1 * h).min(crate::rec::WORD_GAP_MIN * h);
    let mut split: Vec<Vec<(usize, usize)>> = Vec::new();
    for &r in &runs {
        match split.last_mut() {
            Some(g) if g.last().is_some_and(|l| ((r.0 - l.1) as f32) < wide) => g.push(r),
            _ => split.push(vec![r]),
        }
    }
    // Each group padded within the paper halfway to its neighbours.
    (0..split.len())
        .filter_map(|k| {
            let g = split.get(k)?;
            let start = g.first()?.0;
            let left = k.checked_sub(1).and_then(|p| split.get(p)?.last()).map_or(x0, |p| (p.1 + start) / 2);
            let right = split.get(k + 1).and_then(|n| n.first()).map_or(x1, |n| (g.last().map_or(n.0, |l| l.1) + n.0) / 2);
            Some(padded(g, left, right, width))
        })
        .collect()
}

/// The base letter of a Latin letter, small (`'Ã'` → `'a'`), if it has one.
fn base(c: char) -> Option<char> {
    crate::mixed::latin_base(c).map(|b| b.to_ascii_lowercase())
}

/// Whether a word is a run of one Latin letter with different accents ("ÀÁÂÃÄÅ", "èéêë"): at
/// least one letter, all with the same base letter, punctuation after it aside.
pub(crate) fn accent_run(text: &str) -> bool {
    let core = text.trim_end_matches(|c: char| c.is_ascii_punctuation());
    let mut bases = core.chars().map(base);
    let Some(Some(first)) = bases.next() else { return false };
    bases.all(|b| b == Some(first))
}

/// `c` in the case of `like`.
fn cased(c: &str, like: char) -> String {
    if like.is_uppercase() { c.to_uppercase() } else { c.to_lowercase() }
}

/// The letters a run of one letter with different accents ([`accent_run`], `current` as the line
/// read it) becomes, from each of its letters read alone (`alone`, one per letter of its ink,
/// [`blobs`]): read alone, the letters of such a run lose nothing to the letters around them (a
/// line model reads "àáâãäå" as "àáâãä"). Only when every letter read alone is the run's letter,
/// read well enough ([`RUN_MIN`]), and there are at least two; the run's own case stays, letter by
/// letter where the counts agree. `None` keeps the run.
pub(crate) fn settle_run(current: &[Glyph], alone: &[Option<(String, f32)>]) -> Option<Vec<String>> {
    let letters: Vec<&Glyph> = current.iter().filter(|g| g.text.chars().any(char::is_alphabetic)).collect();
    if alone.len() < 2 || alone.len() < letters.len() {
        return None;
    }
    let read: Vec<(&str, f32)> = alone.iter().map(|a| a.as_ref().map(|(t, p)| (t.as_str(), *p))).collect::<Option<Vec<_>>>()?;
    // The run's letter: the one the line read there, else the first read alone.
    let first = letters.first().and_then(|g| g.text.chars().next()).or_else(|| read.first().and_then(|r| r.0.chars().next()))?;
    let run_base = base(first)?;
    let ok = read.iter().all(|(t, p)| *p >= RUN_MIN && t.chars().count() == 1 && t.chars().next().and_then(base) == Some(run_base));
    if !ok || letters.iter().any(|g| g.text.chars().any(|c| c.is_alphabetic() && base(c) != Some(run_base))) {
        return None;
    }
    // The run's case: letter by letter where the counts agree, else the most common of the
    // letters the line read (of the letters read alone, when it read none).
    let upper = if letters.is_empty() {
        2 * read.iter().filter(|r| r.0.chars().any(char::is_uppercase)).count() > read.len()
    } else {
        2 * letters.iter().filter(|g| g.text.chars().any(char::is_uppercase)).count() > letters.len()
    };
    let same = read.len() == letters.len();
    let out: Vec<String> = read
        .iter()
        .enumerate()
        .map(|(k, &(t, p))| {
            let had = if same { letters.get(k).copied() } else { None };
            match had.and_then(|g| Some((g, g.text.chars().next()?))) {
                // A plain letter read alone where the line read an accent, or a letter read alone
                // less surely than the line read its own, leaves the line's.
                Some((g, c)) if (t.is_ascii() && !c.is_ascii()) || g.prob >= p => g.text.clone(),
                Some((_, c)) => cased(t, c),
                None => cased(t, if upper { 'A' } else { 'a' }),
            }
        })
        .collect();
    let old: Vec<&str> = letters.iter().map(|g| g.text.as_str()).collect();
    (out.iter().map(String::as_str).collect::<Vec<_>>() != old).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(t: &str, p: f32) -> Glyph {
        Glyph { text: t.into(), fu0: 0.0, fu1: 0.01, prob: p }
    }

    #[test]
    fn letters_read_alone_settle_lists() {
        // A Greek list letter read without its accent, a Latin look-alike, and one read surely.
        assert_eq!(choose(&[g("ι", 0.39)], Some(("ί", 0.98)), Writing::Greek).as_deref(), Some("ί"));
        assert_eq!(choose(&[g("ó", 0.52)], Some(("ώ", 0.95)), Writing::Greek).as_deref(), Some("ώ"));
        assert_eq!(choose(&[g("ά", 0.90)], Some(("ά", 0.95)), Writing::Greek), None);
        // A Polish letter the line read well stays against a worse reading alone.
        assert_eq!(choose(&[g("ć", 0.92)], Some(("é", 0.85)), Writing::Latin), None);
        // Only the case differs: the line's case stays.
        assert_eq!(choose(&[g("Ö", 0.73)], Some(("ö", 0.96)), Writing::Latin), None);
        // A Latin look-alike in a Ukrainian list: the letter read alone, else the look-alike.
        assert_eq!(choose(&[g("i", 0.39)], Some(("Ї", 0.86)), Writing::Cyrillic).as_deref(), Some("Ї"));
        assert_eq!(choose(&[g("I", 0.90)], Some(("І", 0.30)), Writing::Cyrillic).as_deref(), Some("І"));
        assert_eq!(choose(&[g("í", 0.32)], None, Writing::Cyrillic), None);
        // A digit for a letter gives way to a letter read alone more surely than the digit.
        assert_eq!(choose(&[g("1", 0.41)], Some(("І", 0.49)), Writing::Cyrillic).as_deref(), Some("І"));
        assert_eq!(choose(&[g("1", 0.76)], Some(("i", 0.69)), Writing::Latin), None);
        // Nothing read: the letter alone, if sure enough.
        assert_eq!(choose(&[], Some(("ö", 0.7)), Writing::Latin).as_deref(), Some("ö"));
        assert_eq!(choose(&[], Some(("ö", 0.3)), Writing::Latin), None);
        // What a list may hold.
        assert!(allowed("ş", Writing::Latin) && !allowed("ǐ", Writing::Latin) && !allowed("ab", Writing::Latin));
        assert!(allowed("ώ", Writing::Greek) && !allowed("w", Writing::Greek) && !allowed("1", Writing::Cyrillic));
    }

    /// A line 400 pixels long with ink over `letters` (pixel ranges), each read as its text, with
    /// a space read after those marked.
    fn line(letters: &[(&str, usize, usize, bool)]) -> LineRead {
        let w = 400.0;
        let mut core = vec![0.0f32; 400];
        let mut glyphs = Vec::new();
        for &(t, a, b, space) in letters {
            core[a..b].iter_mut().for_each(|d| *d = 1.0);
            let mid = (a + b) as f32 / 2.0 / w;
            if !t.is_empty() {
                glyphs.push(Glyph { text: t.into(), fu0: mid - 0.005, fu1: mid + 0.005, prob: 0.8 });
            }
            if space {
                let x = (b as f32 + 3.0) / w;
                glyphs.push(Glyph { text: " ".into(), fu0: x, fu1: x, prob: 1.0 });
            }
        }
        LineRead { confidence: 0.8, glyphs, ink: core.clone(), core, ..Default::default() }
    }

    fn spans(l: &[(&str, usize, usize, bool)]) -> Vec<(f32, f32)> {
        l.iter().map(|&(_, a, b, _)| ((a as f32 - 4.0) / 400.0, (b as f32 + 4.0) / 400.0)).collect()
    }

    #[test]
    fn lists_are_letters_read_apart_evenly_and_not_the_letters_of_words() {
        // "ü ş ı ö ç": a space read between most, and as much paper where none was ("ş ı" read as
        // one word, "ş1").
        let list = [("ü", 10, 30, true), ("ş", 50, 70, false), ("1", 90, 100, true), ("ö", 120, 140, true), ("ç", 160, 180, false)];
        assert_eq!(read_as_list(&line(&list), &spans(&list)).len(), 5);
        // "la mairie": the narrow letters "l a m" belong to words reaching past them.
        let words = [("l", 10, 20, false), ("a", 24, 40, true), ("m", 60, 80, false), ("airie", 84, 200, false)];
        assert!(read_as_list(&line(&words), &spans(&words[..3])).is_empty());
        // A monospaced word: its letters stand evenly apart, but no space was read between them.
        let mono = [("a", 10, 30, false), ("b", 40, 60, false), ("c", 70, 90, false), ("d", 100, 120, false)];
        assert!(read_as_list(&line(&mono), &spans(&mono)).is_empty());
        // Two letters read as one word with far less paper between them than between the others.
        let close = [("x", 10, 30, true), ("y", 60, 80, true), ("Г", 110, 130, false), ("Б", 132, 152, true), ("z", 182, 200, false)];
        assert!(read_as_list(&line(&close), &spans(&close)).is_empty());
    }

    #[test]
    fn runs_of_one_letter_with_accents_are_read_letter_by_letter() {
        assert!(accent_run("ÀÁÂÃÃA") && accent_run("èéë,") && accent_run("Ö"));
        assert!(!accent_run("art") && !accent_run("ß") && !accent_run("12") && !accent_run(""));
        let run = |t: &str, p: f32| -> Vec<Glyph> { t.chars().map(|c| g(&c.to_string(), p)).collect() };
        let alone = |v: &[(&str, f32)]| -> Vec<Option<(String, f32)>> { v.iter().map(|(t, p)| Some((t.to_string(), *p))).collect() };
        // A letter missing: the letters read alone, in the run's case.
        let six = alone(&[("à", 1.0), ("á", 0.97), ("â", 0.98), ("ã", 1.0), ("ä", 1.0), ("å", 1.0)]);
        assert_eq!(settle_run(&run("àáâãä", 0.7), &six).map(|v| v.concat()).as_deref(), Some("àáâãäå"));
        let caps = alone(&[("ù", 0.7), ("ú", 0.9), ("û", 0.7), ("Ü", 0.6)]);
        assert_eq!(settle_run(&run("ÚÛÜ", 0.7), &caps).map(|v| v.concat()).as_deref(), Some("ÙÚÛÜ"));
        // As many letters: each the surer of the two, an accent never dropped.
        let four = alone(&[("È", 0.99), ("É", 0.99), ("Ê", 0.98), ("É", 0.38)]);
        assert_eq!(settle_run(&run("ÈÉÊË", 0.6), &four), None);
        let plain = alone(&[("N", 0.98), ("n", 0.99)]);
        assert_eq!(settle_run(&[g("Ñ", 0.8), g("ñ", 0.9)], &plain), None);
        // A letter read alone as another letter, or too unsurely: the run stays.
        assert_eq!(settle_run(&run("ìí", 0.5), &alone(&[("ì", 0.9), ("l", 0.9)])), None);
        assert_eq!(settle_run(&run("ìí", 0.5), &alone(&[("ì", 0.9), ("î", 0.3)])), None);
    }

    #[test]
    fn letters_split_into_runs_at_the_wide_gaps() {
        // Four letters 2 pixels apart, a gap of 12, three more.
        let l = line(&[
            ("", 10, 20, false),
            ("", 22, 32, false),
            ("", 34, 44, false),
            ("", 46, 56, false),
            ("", 68, 78, false),
            ("", 80, 90, false),
            ("", 92, 102, false),
        ]);
        let groups = letter_groups(&l, (0.0, 0.3));
        assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), [4, 3]);
        // Each letter's span holds its ink and stays within the paper beside it.
        let first = groups[0][0];
        assert!(first.0 * 400.0 <= 10.0 && first.1 * 400.0 >= 20.0 && first.1 * 400.0 <= 22.0, "{first:?}");
        assert!(letter_groups(&LineRead::default(), (0.0, 1.0)).is_empty());
    }
}
