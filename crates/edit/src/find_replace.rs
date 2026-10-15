//! Find & Replace in Edit text: find a phrase on some pages (or all) and replace it in place, the
//! way a person would have retyped it: the original font, size, colour, kerning and spacing stay.
//!
//! **Finding.** Text is searched where Edit text sees it: the page's own lines and the lines of
//! the Form XObjects and FreeText appearances it draws ([`crate::text_lines`], numbered as the
//! editor numbers them). A paragraph ([`crate::text_blocks`]) is searched as one run of text with
//! its visual rows read as separated by a space, so a phrase wrapped across a line break, or split
//! over two differently styled runs, is still found ([`FindOptions::across_lines`]). Plain
//! queries are literal; [`FindOptions::regex`] reads the query as a regular expression
//! (Rust `regex` syntax, linear time, size-limited; `^` and `$` stand for the start and end of the
//! paragraph or line searched; a replacement may use `$1`, `${name}`). Case-sensitive and
//! whole-word options narrow either kind. Hyphenated line ends are not joined.
//!
//! **Replacing.** Nothing here writes content itself. A match inside one line goes through
//! [`crate::replace_line`] (a whole line of changed words is patched operator by operator, so
//! words that stay keep their glyphs, kerning and run styles, and the text that is typed in takes
//! the style of the run it goes into; a font that lacks a letter is handled by the engine's own
//! fallback), a match inside one word of a scanned line through [`crate::replace_word`], and a
//! match across a line break through [`crate::rewrite_block`] (the paragraph is laid out again
//! where the text changed, its surviving text keeping its styles). Each occurrence is attempted on
//! its own copy of the document: one that cannot be replaced (a font that cannot encode, an
//! `/ActualText` span, a read-only form) is reported and the rest carry on, so the caller (the
//! engine) commits one undoable edit for the whole replace. Replacements are made from the end of
//! the page to its start, so line and paragraph numbers found before stay valid, and each edit
//! first checks that the line it is about to change still reads as it did when found.

use std::collections::BTreeMap;
use std::ops::Range;

use pdfcraft_cos::Document;
use regex::{Regex, RegexBuilder};

use crate::EditError;
use crate::text::{BlockStyle, TextLine};

/// Longest query, in characters.
pub const MAX_QUERY_CHARS: usize = 1_000;
/// Longest replacement, in characters.
pub const MAX_REPLACEMENT_CHARS: usize = 100_000;
/// Most occurrences one search lists (more are counted as `truncated`).
pub const MAX_OCCURRENCES: usize = 20_000;
/// Characters of context kept on each side of a match.
const CONTEXT_CHARS: usize = 40;
/// Compiled size limit of a query's regular expression, in bytes.
const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// What to match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FindOptions {
    /// Letter case must match (otherwise Unicode case-insensitive).
    pub case_sensitive: bool,
    /// The match must not touch a letter, digit or underscore on either end.
    pub whole_word: bool,
    /// Read the query as a regular expression.
    pub regex: bool,
    /// Also find phrases that run across a line break (or two runs) of one paragraph.
    pub across_lines: bool,
}

impl Default for FindOptions {
    fn default() -> Self {
        Self { case_sensitive: false, whole_word: false, regex: false, across_lines: true }
    }
}

/// One place the query was found.
#[derive(Clone, Debug, PartialEq)]
pub struct Occurrence {
    /// The page (0-based) and the occurrence's number among that page's (0-based, in reading
    /// order: the page's own text, then its forms'). Both name the occurrence to [`replace`].
    pub page: usize,
    pub index: usize,
    /// The text matched (rows joined by a space) and the text that would replace it.
    pub text: String,
    pub replacement: String,
    /// Up to 40 characters of the text before and after, white space collapsed.
    pub before: String,
    pub after: String,
    /// The matched text's box in user space, and one box for each line it runs over.
    pub rect: [f64; 4],
    pub rects: Vec<[f64; 4]>,
    /// The lines it is on (indexes into [`crate::text_lines`]) and the paragraph, if searched as one.
    pub lines: Vec<usize>,
    pub block: Option<usize>,
    /// Recognised text over a scan: replacing it repaints the scan.
    pub scanned: bool,
}

impl Occurrence {
    /// Whether the match runs over a line break (or from one run to another).
    pub fn spans_lines(&self) -> bool {
        self.lines.len() > 1
    }
}

/// The result of a search.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// In page order, then reading order.
    pub occurrences: Vec<Occurrence>,
    /// More than [`MAX_OCCURRENCES`] matches exist; the rest are not listed.
    pub truncated: bool,
}

/// An occurrence that could not be replaced.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub page: usize,
    pub index: usize,
    pub text: String,
    pub context: String,
    pub reason: String,
}

/// What a replace did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReplaceReport {
    /// Occurrences selected, replaced, and failed (`found == replaced + failed.len()`).
    pub found: usize,
    pub replaced: usize,
    pub failed: Vec<Failure>,
    /// Fonts used in place of a line's own because it could not show the new text.
    pub substituted: Vec<String>,
    /// Pages (0-based) that changed.
    pub pages: Vec<usize>,
    /// Things that went through but that a person should know about: tagged structure the edit
    /// could not keep (marked content removed with the text it tagged).
    pub warnings: Vec<String>,
}

/// The piece of a unit (a paragraph or a line) searched, and which of its text came from which line.
struct Unit {
    block: Option<usize>,
    /// The text searched (a paragraph's rows joined by one space, or by none where a row already
    /// ends, or the next begins, with white space).
    hay: String,
    /// The paragraph's own editor text, to tell that it still reads as it did.
    source: String,
    /// Byte ranges of `hay` and the line each is the text of. Text between ranges (the space a
    /// row break stands for) belongs to no line.
    spans: Vec<(Range<usize>, usize)>,
    first_line: usize,
    /// A paragraph whose rows are evenly spaced (one paragraph, not several the grouping joined).
    uniform: bool,
}

struct Hit {
    range: Range<usize>,
    replacement: String,
    /// The line pieces it covers: line, byte range inside the line's text.
    segs: Vec<(usize, Range<usize>)>,
}

impl Hit {
    fn lines(&self) -> Vec<usize> {
        let mut v: Vec<usize> = Vec::new();
        for (l, _) in &self.segs {
            if v.last() != Some(l) {
                v.push(*l);
            }
        }
        v
    }

    fn crosses(&self) -> bool {
        self.lines().len() > 1
    }
}

struct PageScan {
    lines: Vec<TextLine>,
    units: Vec<Unit>,
    /// (unit, hit) in occurrence order.
    hits: Vec<(usize, Hit)>,
}

struct Matcher {
    re: Regex,
    regex: bool,
    whole_word: bool,
    replacement: String,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Matcher {
    fn new(query: &str, replacement: &str, options: &FindOptions) -> Result<Self, EditError> {
        if query.is_empty() {
            return Err(EditError::Invalid("there is nothing to find: the query is empty".into()));
        }
        if query.chars().count() > MAX_QUERY_CHARS {
            return Err(EditError::Invalid(format!("the query is longer than {MAX_QUERY_CHARS} characters")));
        }
        if replacement.chars().count() > MAX_REPLACEMENT_CHARS {
            return Err(EditError::Invalid(format!("the replacement is longer than {MAX_REPLACEMENT_CHARS} characters")));
        }
        let pattern = if options.regex { query.to_owned() } else { regex::escape(query) };
        let re = RegexBuilder::new(&pattern)
            .case_insensitive(!options.case_sensitive)
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_SIZE_LIMIT * 4)
            .nest_limit(64)
            .build()
            .map_err(|e| EditError::Invalid(format!("the search pattern is not a valid regular expression: {e}")))?;
        // A replacement is one line of text: line breaks in it would only break the row up.
        let replacement = replacement.replace(['\r', '\n'], " ");
        Ok(Self { re, regex: options.regex, whole_word: options.whole_word, replacement })
    }

    /// The non-empty matches in `hay`, left to right.
    fn matches(&self, hay: &str) -> Vec<(Range<usize>, String)> {
        let mut out = Vec::new();
        for caps in self.re.captures_iter(hay) {
            let Some(m) = caps.get(0) else { continue };
            if m.is_empty() {
                continue;
            }
            if self.whole_word {
                let before = hay.get(..m.start()).and_then(|s| s.chars().next_back());
                let after = hay.get(m.end()..).and_then(|s| s.chars().next());
                let first = m.as_str().chars().next();
                let last = m.as_str().chars().next_back();
                if before.is_some_and(is_word_char) && first.is_some_and(is_word_char)
                    || after.is_some_and(is_word_char) && last.is_some_and(is_word_char)
                {
                    continue;
                }
            }
            let replacement = if self.regex {
                let mut s = String::new();
                caps.expand(&self.replacement, &mut s);
                s
            } else {
                self.replacement.clone()
            };
            out.push((m.range(), replacement));
            if out.len() > MAX_OCCURRENCES {
                break;
            }
        }
        out
    }
}

/// The units (paragraphs, and lines no paragraph holds) of a page, in order of their first line.
fn units(doc: &Document, page: usize, lines: &[TextLine], across: bool) -> Result<Vec<Unit>, EditError> {
    let mut units: Vec<Unit> = Vec::new();
    let mut covered = vec![false; lines.len()];
    if across {
        for (bi, b) in crate::forms::text_blocks(doc, page)?.iter().enumerate() {
            let consistent = !b.spans.is_empty()
                && b.spans.iter().all(|(r, l)| lines.get(*l).is_some_and(|line| b.editor_text.get(r.clone()) == Some(line.text.as_str())))
                && b.spans.iter().all(|(_, l)| covered.get(*l) == Some(&false));
            if !consistent {
                continue;
            }
            for (_, l) in &b.spans {
                if let Some(c) = covered.get_mut(*l) {
                    *c = true;
                }
            }
            let first_line = b.spans.iter().map(|(_, l)| *l).min().unwrap_or(0);
            let (hay, spans) = joined(b);
            units.push(Unit { block: Some(bi), hay, source: b.editor_text.clone(), spans, first_line, uniform: uniform_rows(b, lines) });
        }
    }
    for (i, line) in lines.iter().enumerate() {
        if covered.get(i) == Some(&false) {
            units.push(Unit {
                block: None,
                hay: line.text.clone(),
                source: line.text.clone(),
                spans: vec![(0..line.text.len(), i)],
                first_line: i,
                uniform: false,
            });
        }
    }
    units.sort_by_key(|u| u.first_line);
    Ok(units)
}

/// Whether a paragraph's rows are evenly spaced, so one paragraph and safe to lay out again.
fn uniform_rows(b: &crate::text::TextBlock, lines: &[TextLine]) -> bool {
    let mut base: Vec<f64> = Vec::new();
    for row in &b.rows {
        let Some(l) = row.first().and_then(|i| lines.get(*i)) else { return false };
        if !l.upright() {
            return false;
        }
        base.push(l.baseline()[1]);
    }
    let pitches: Vec<f64> = base.windows(2).map(|w| (w[0] - w[1]).abs()).collect();
    let min = pitches.iter().copied().fold(f64::INFINITY, f64::min);
    let max = pitches.iter().copied().fold(0.0, f64::max);
    pitches.is_empty() || (min > 0.5 && max <= min * 1.25)
}

/// A paragraph's text for searching: its lines in order, a row break standing for one space
/// (none when white space is already there), and where each line's text sits in it.
fn joined(b: &crate::text::TextBlock) -> (String, Vec<(Range<usize>, usize)>) {
    let (mut hay, mut spans) = (String::new(), Vec::new());
    let mut prev_end = 0usize;
    for (r, line) in &b.spans {
        let gap = b.editor_text.get(prev_end..r.start).unwrap_or_default();
        let text = b.editor_text.get(r.clone()).unwrap_or_default();
        if !gap.is_empty() && !hay.is_empty() && !hay.ends_with(char::is_whitespace) && !text.starts_with(char::is_whitespace) {
            hay.push(' ');
        }
        let start = hay.len();
        hay.push_str(text);
        spans.push((start..hay.len(), *line));
        prev_end = r.end;
    }
    (hay, spans)
}

fn scan_page(doc: &Document, page: usize, matcher: &Matcher, options: &FindOptions) -> Result<PageScan, EditError> {
    let lines = crate::forms::text_lines(doc, page)?;
    let units = units(doc, page, &lines, options.across_lines)?;
    let mut hits = Vec::new();
    for (ui, unit) in units.iter().enumerate() {
        for (range, replacement) in matcher.matches(&unit.hay) {
            let mut segs = Vec::new();
            for (span, line) in &unit.spans {
                let (s, e) = (span.start.max(range.start), span.end.min(range.end));
                if s < e {
                    segs.push((*line, s - span.start..e - span.start));
                }
            }
            // Matches that are only the space a row break stands for belong to no line.
            if !segs.is_empty() {
                hits.push((ui, Hit { range, replacement, segs }));
            }
        }
    }
    Ok(PageScan { lines, units, hits })
}

fn bbox(points: &[[f64; 2]]) -> Option<[f64; 4]> {
    let mut r = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for p in points.iter().filter(|p| p[0].is_finite() && p[1].is_finite()) {
        r = [r[0].min(p[0]), r[1].min(p[1]), r[2].max(p[0]), r[3].max(p[1])];
    }
    (r[0] <= r[2] && r[1] <= r[3]).then_some(r)
}

/// The box of the characters `bytes` of `line`'s text, from where its drawn words sit.
fn segment_rect(line: &TextLine, bytes: &Range<usize>) -> [f64; 4] {
    let text = &line.text;
    let c0 = text.get(..bytes.start).map_or(0, |s| s.chars().count());
    let c1 = c0 + text.get(bytes.clone()).map_or(0, |s| s.chars().count());
    if let Some(r) = word_span(line, c0, c1) {
        return r;
    }
    let n = text.chars().count().max(1) as f64;
    let [x0, y0, x1, y1] = line.rect;
    [x0 + (x1 - x0) * c0 as f64 / n, y0, x0 + (x1 - x0) * c1 as f64 / n, y1]
}

/// A typical advance of `c` in a proportional face, in ems: enough to place a match inside a word.
fn char_width(c: char) -> f64 {
    match c {
        'i' | 'j' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | ' ' | '1' => 0.28,
        't' | 'f' | 'r' | '(' | ')' | '[' | ']' | '-' => 0.34,
        'm' => 0.83,
        'M' => 0.83,
        'w' => 0.72,
        'W' => 0.94,
        c if c.is_ascii_digit() => 0.556,
        c if c.is_ascii_uppercase() => 0.67,
        c if c.is_ascii_lowercase() => 0.52,
        c if (c as u32) >= 0x2E80 => 1.0,
        _ => 0.55,
    }
}

fn word_span(line: &TextLine, c0: usize, c1: usize) -> Option<[f64; 4]> {
    let chars: Vec<char> = line.text.chars().collect();
    let mut at = 0usize;
    let mut points: Vec<[f64; 2]> = Vec::new();
    for w in &line.words {
        let piece: Vec<char> = w.text.trim().chars().collect();
        while chars.get(at).is_some_and(|c| c.is_whitespace()) {
            at += 1;
        }
        if piece.is_empty() {
            continue;
        }
        let end = at.checked_add(piece.len())?;
        if chars.get(at..end) != Some(piece.as_slice()) {
            return None;
        }
        let (a, b) = (at, end);
        at = end;
        let (s, e) = (c0.max(a), c1.min(b));
        if s >= e {
            continue;
        }
        let [bl, br, tl] = w.quad;
        // Where along the word: by the characters' typical widths, not their number.
        let weight = |from: usize, to: usize| -> f64 { chars.get(from..to).unwrap_or_default().iter().map(|c| char_width(*c)).sum() };
        let total = weight(a, b).max(1e-6);
        let (t0, t1) = (weight(a, s) / total, weight(a, e) / total);
        let up = [tl[0] - bl[0], tl[1] - bl[1]];
        let at_t = |t: f64| [bl[0] + (br[0] - bl[0]) * t, bl[1] + (br[1] - bl[1]) * t];
        let (p0, p1) = (at_t(t0), at_t(t1));
        points.extend([p0, p1, [p0[0] + up[0], p0[1] + up[1]], [p1[0] + up[0], p1[1] + up[1]]]);
    }
    bbox(&points)
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn context(hay: &str, range: &Range<usize>) -> (String, String) {
    let before: Vec<char> = hay.get(..range.start).unwrap_or_default().chars().rev().take(CONTEXT_CHARS).collect();
    let before: String = before.into_iter().rev().collect();
    let after: String = hay.get(range.end..).unwrap_or_default().chars().take(CONTEXT_CHARS).collect();
    (collapse(&before), collapse(&after))
}

fn occurrence(scan: &PageScan, page: usize, index: usize, unit: &Unit, hit: &Hit) -> Occurrence {
    let rects: Vec<[f64; 4]> = hit.segs.iter().filter_map(|(l, r)| scan.lines.get(*l).map(|line| segment_rect(line, r))).collect();
    let union = bbox(&rects.iter().flat_map(|r| [[r[0], r[1]], [r[2], r[3]]]).collect::<Vec<_>>()).unwrap_or([0.0; 4]);
    let (before, after) = context(&unit.hay, &hit.range);
    let lines = hit.lines();
    Occurrence {
        page,
        index,
        text: unit.hay.get(hit.range.clone()).unwrap_or_default().to_owned(),
        replacement: hit.replacement.clone(),
        before,
        after,
        rect: union,
        rects,
        scanned: lines.iter().any(|l| scan.lines.get(*l).is_some_and(|x| x.scanned)),
        lines,
        block: unit.block,
    }
}

fn check_pages(doc: &Document, pages: Option<&[usize]>) -> Result<Vec<usize>, EditError> {
    let count = pdfcraft_model::pages(doc).len();
    match pages {
        None => Ok((0..count).collect()),
        Some(p) => {
            let mut v = p.to_vec();
            v.sort_unstable();
            v.dedup();
            match v.iter().find(|n| **n >= count) {
                Some(n) => Err(EditError::NoSuchPage(*n)),
                None => Ok(v),
            }
        }
    }
}

/// Find `query` on `pages` (0-based; `None`: every page).
pub fn find(doc: &Document, pages: Option<&[usize]>, query: &str, options: &FindOptions) -> Result<Found, EditError> {
    find_replacing(doc, pages, query, "", options)
}

/// [`find`], each occurrence also carrying the text `replacement` would put in its place (groups
/// of a regular expression expanded): a preview.
pub fn find_replacing(doc: &Document, pages: Option<&[usize]>, query: &str, replacement: &str, options: &FindOptions) -> Result<Found, EditError> {
    let matcher = Matcher::new(query, replacement, options)?;
    let mut found = Found::default();
    for page in check_pages(doc, pages)? {
        let scan = match scan_page(doc, page, &matcher, options) {
            Ok(s) => s,
            // A page whose content can't be read has no text to find.
            Err(EditError::NoSuchPage(n)) => return Err(EditError::NoSuchPage(n)),
            Err(_) => continue,
        };
        for (index, (ui, hit)) in scan.hits.iter().enumerate() {
            if found.occurrences.len() >= MAX_OCCURRENCES {
                found.truncated = true;
                return Ok(found);
            }
            if let Some(unit) = scan.units.get(*ui) {
                found.occurrences.push(occurrence(&scan, page, index, unit, hit));
            }
        }
    }
    Ok(found)
}

/// Find `query` and replace it with `replacement` on `pages` (`None`: every page), or only the
/// occurrence `only` = (page, index) of [`find`]'s list. Fails only when the search itself is
/// invalid (`doc` may then have changed on earlier pages: call it on a copy, as the engine does);
/// occurrences that cannot be replaced are in the report.
pub fn replace(
    doc: &mut Document,
    pages: Option<&[usize]>,
    query: &str,
    replacement: &str,
    options: &FindOptions,
    only: Option<(usize, usize)>,
) -> Result<ReplaceReport, EditError> {
    let matcher = Matcher::new(query, replacement, options)?;
    let mut report = ReplaceReport::default();
    let pages = match only {
        Some((p, _)) => check_pages(doc, Some(&[p]))?,
        None => check_pages(doc, pages)?,
    };
    for page in pages {
        let scan = match scan_page(doc, page, &matcher, options) {
            Ok(s) => s,
            Err(EditError::NoSuchPage(n)) => return Err(EditError::NoSuchPage(n)),
            Err(_) => continue,
        };
        let selected: Vec<usize> = match only {
            Some((_, i)) => {
                if i >= scan.hits.len() {
                    return Err(EditError::Invalid(format!("page {} has no occurrence {}", page + 1, i + 1)));
                }
                vec![i]
            }
            None => (0..scan.hits.len()).collect(),
        };
        if selected.is_empty() {
            continue;
        }
        if report.found.saturating_add(selected.len()) > MAX_OCCURRENCES {
            return Err(EditError::Invalid(format!("more than {MAX_OCCURRENCES} matches: narrow the search or the pages")));
        }
        let (before, tagged) = (report.replaced, mcids(doc, page));
        replace_page(doc, page, &scan, &selected, &mut report);
        if report.replaced > before {
            report.pages.push(page);
            let now = mcids(doc, page);
            let lost: Vec<String> = tagged.difference(&now).map(ToString::to_string).collect();
            if !lost.is_empty() {
                report.warnings.push(format!(
                    "page {}: marked content (MCID {}) was removed with the text it tagged, so the page's tag structure no longer reaches that text",
                    page + 1,
                    lost.join(", ")
                ));
            }
        }
    }
    Ok(report)
}

/// The marked-content ids (`/MCID`) the page's own content opens: the tagged structure refers to
/// them.
fn mcids(doc: &Document, page: usize) -> std::collections::BTreeSet<i64> {
    let Ok(p) = crate::text::page_dict(doc, page) else { return Default::default() };
    let streams = crate::text::content_streams(doc, &p.dict);
    let ops = pdfcraft_content::Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>()).parse().ops;
    ops.iter()
        .filter(|o| o.is("BDC"))
        .filter_map(|o| o.operands.get(1).and_then(pdfcraft_cos::Object::as_dict).and_then(|d| d.get(b"MCID")).and_then(pdfcraft_cos::Object::as_int))
        .collect()
}

/// The text of `line` with the hits (disjoint, any order) replaced.
fn replaced_text(text: &str, edits: &mut [(Range<usize>, &str)]) -> String {
    edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
    let mut out = text.to_owned();
    for (r, with) in edits.iter() {
        if out.get(r.clone()).is_some() {
            out.replace_range(r.clone(), with);
        }
    }
    out
}

struct Ctx<'a> {
    page: usize,
    scan: &'a PageScan,
    report: &'a mut ReplaceReport,
}

impl Ctx<'_> {
    fn ok(&mut self, n: usize, edit: &crate::LineEdit) {
        self.report.replaced += n;
        self.report.found += n;
        if let Some(font) = &edit.substituted
            && !self.report.substituted.contains(font)
        {
            self.report.substituted.push(font.clone());
        }
    }

    fn fail(&mut self, index: usize, reason: &str) {
        self.report.found += 1;
        let Some((ui, hit)) = self.scan.hits.get(index) else { return };
        let occ = self.scan.units.get(*ui).map(|u| occurrence(self.scan, self.page, index, u, hit));
        self.report.failed.push(Failure {
            page: self.page,
            index,
            text: occ.as_ref().map(|o| o.text.clone()).unwrap_or_default(),
            context: occ.map(|o| format!("{} {} {}", o.before, o.text, o.after).trim().to_owned()).unwrap_or_default(),
            reason: reason.to_owned(),
        });
    }
}

fn replace_page(doc: &mut Document, page: usize, scan: &PageScan, selected: &[usize], report: &mut ReplaceReport) {
    // Selected hits by unit, last unit first.
    let mut by_unit: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &i in selected {
        if let Some((ui, _)) = scan.hits.get(i) {
            by_unit.entry(*ui).or_default().push(i);
        }
    }
    let mut cx = Ctx { page, scan, report };
    for (ui, mut idx) in by_unit.into_iter().rev() {
        let Some(unit) = scan.units.get(ui) else { continue };
        idx.sort_unstable();
        // A phrase across a line break in a paragraph of evenly spaced rows is laid out again as
        // the paragraph it is; the paragraph's other matches go with it.
        if let (Some(block), true, true) = (unit.block, unit.uniform, idx.iter().any(|i| scan.hits.get(*i).is_some_and(|(_, h)| h.crosses()))) {
            let snapshot = doc.clone();
            match replace_block(doc, page, block, unit, &idx, &mut cx) {
                Ok(edit) => {
                    cx.ok(idx.len(), &edit);
                    continue;
                }
                // Not laid out again: the same matches are made one by one below.
                Err(_) => *doc = snapshot,
            }
        }
        // One match at a time, from the end, each its own transaction: the text before a match
        // is as it was found when it is replaced.
        for i in idx.into_iter().rev() {
            let snapshot = doc.clone();
            match replace_hit(doc, page, i, &cx) {
                Ok(edit) => cx.ok(1, &edit),
                Err(reason) => {
                    *doc = snapshot;
                    cx.fail(i, &reason);
                }
            }
        }
    }
}

fn replace_block(doc: &mut Document, page: usize, block: usize, unit: &Unit, idx: &[usize], cx: &mut Ctx) -> Result<crate::LineEdit, String> {
    let current = crate::forms::text_blocks(doc, page).map_err(|e| e.to_string())?;
    let same = current.get(block).is_some_and(|b| b.editor_text == unit.source);
    if !same {
        return Err("the paragraph no longer reads as it did when it was found".into());
    }
    let mut edits: Vec<(Range<usize>, &str)> =
        idx.iter().filter_map(|i| cx.scan.hits.get(*i)).map(|(_, h)| (h.range.clone(), h.replacement.as_str())).collect();
    let draft = replaced_text(&unit.hay, &mut edits);
    crate::forms::rewrite_block(doc, page, block, Some(&draft), &BlockStyle::default()).map_err(|e| e.to_string())
}

/// Replace one occurrence. A match inside a line changes that line; one across line breaks puts
/// the replacement where it starts and takes the matched words out of the lines that follow (the
/// paragraph is not laid out again: its other paragraphs and breaks stay where they are). An
/// error leaves a partial change for the caller to undo.
fn replace_hit(doc: &mut Document, page: usize, index: usize, cx: &Ctx) -> Result<crate::LineEdit, String> {
    let (_, hit) = cx.scan.hits.get(index).ok_or("the occurrence is gone")?;
    let mut edit = crate::LineEdit { substituted: None };
    // The last line first: what is edited later in the text never moves what is edited next.
    for (n, (line, range)) in hit.segs.iter().enumerate().rev() {
        let source = cx.scan.lines.get(*line).ok_or("the line is gone")?;
        let current = crate::forms::text_lines(doc, page).map_err(|e| e.to_string())?;
        let now = current.get(*line).map(|l| l.text.as_str()).unwrap_or_default();
        if now.get(..range.end) != source.text.get(..range.end) {
            return Err("the line no longer reads as it did when it was found".into());
        }
        let with = if n == 0 { hit.replacement.as_str() } else { "" };
        let mut text = now.to_owned();
        text.replace_range(range.clone(), with);
        let done = match source.scanned.then(|| word_edit(now, range, with)).flatten() {
            Some((word, new_word)) => crate::forms::replace_word(doc, page, *line, word, &new_word),
            None => crate::forms::replace_line(doc, page, *line, &text),
        }
        .map_err(|e| e.to_string())?;
        if done.substituted.is_some() {
            edit.substituted = done.substituted;
        }
    }
    Ok(edit)
}

/// When `range` of `text` lies inside one space-separated word: the word's number and the word
/// with the replacement made (what [`crate::replace_word`] takes).
fn word_edit(text: &str, range: &Range<usize>, with: &str) -> Option<(usize, String)> {
    let mut word = 0usize;
    let mut start: Option<usize> = None;
    for (i, c) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(s)) => {
                if range.start >= s && range.end <= i {
                    let mut w = text.get(s..i)?.to_owned();
                    w.replace_range(range.start - s..range.end - s, with);
                    return (!w.trim().is_empty() && !w.contains(char::is_whitespace)).then_some((word, w));
                }
                if range.start < i {
                    return None;
                }
                word += 1;
                start = None;
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests;
