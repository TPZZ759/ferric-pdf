//! Blanks typed as underscores ("Other: ____", "Received: ____ / ____ / ______"): the text
//! detector leaves them out of every line box (a rule has no letters), so the strip of the page
//! after each line, along its baseline, is looked at for them: long thin strokes on the baseline
//! with nothing above them are runs of underscores ([`pieces`]), counted from the width of an
//! underscore at the line's font size, and the small marks between them (the slashes of a date)
//! are read by the main model.

use crate::rec::HEIGHT;

/// A stroke at least this long (a fraction of the line height) is a run of underscores…
const MIN_RULE: f32 = 0.7;
/// …within this far of the end of the line (line heights); runs and marks further on follow at
/// most this far apart.
const REACH: f32 = 3.0;
/// A stroke is at most this thick (rows of the cut)…
const RULE_THICK: usize = 7;
/// …and lies from this many rows above the line's baseline to this many below.
const RULE_ABOVE: usize = 3;
const RULE_BELOW: usize = 10;
/// Ink wider than this (a fraction of the line height) is a word: the strip ends there.
const MARK_WIDE: f32 = 0.6;

/// What lies past the end of a line, in columns of the strip cut out there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    /// A run of underscores.
    Rule { from: usize, to: usize },
    /// A small mark between two runs (a slash).
    Mark { from: usize, to: usize },
}

/// What a column of the strip holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Column {
    Paper,
    Stroke,
    Ink,
}

/// The runs of underscores and the marks between them in a strip `width` columns wide whose
/// pixels are `lumas` ([`crate::rec::lumas`], [`HEIGHT`] rows a column), the line's baseline at
/// row `base`. Nothing unless the first run starts within [`REACH`] line heights.
pub(crate) fn pieces(lumas: &[u8], width: usize, base: usize) -> Vec<Piece> {
    if lumas.len() < width * HEIGHT || width == 0 {
        return Vec::new();
    }
    let mut hist = [0u32; 256];
    for &l in lumas {
        if let Some(h) = hist.get_mut(usize::from(l)) {
            *h += 1;
        }
    }
    let total: u64 = hist.iter().map(|&h| u64::from(h)).sum();
    let mut seen = 0u64;
    let paper = hist
        .iter()
        .position(|&h| {
            seen += u64::from(h);
            seen as f64 >= 0.9 * total as f64
        })
        .unwrap_or(255) as i32;
    let darkest = i32::from(lumas.iter().copied().min().unwrap_or(255));
    if paper - darkest < 60 {
        return Vec::new();
    }
    let dark = ((paper + darkest) / 2) as u8;
    let columns: Vec<Column> = lumas
        .chunks(HEIGHT)
        .take(width)
        .map(|col| {
            let top = col.iter().position(|&l| l < dark);
            let bottom = col.iter().rposition(|&l| l < dark);
            match (top, bottom) {
                (Some(t), Some(b)) if t + RULE_ABOVE >= base && b <= base + RULE_BELOW && b - t < RULE_THICK => Column::Stroke,
                (Some(_), Some(_)) => Column::Ink,
                _ => Column::Paper,
            }
        })
        .collect();
    // Runs of one kind; a stroke may break for a column or two.
    let mut segments: Vec<(Column, usize, usize)> = Vec::new();
    for (x, &c) in columns.iter().enumerate() {
        match segments.last_mut() {
            Some((k, _, end)) if *k == c => *end = x + 1,
            _ => segments.push((c, x, x + 1)),
        }
    }
    let mut joined: Vec<(Column, usize, usize)> = Vec::new();
    for s in segments {
        if let (Some(prev), Column::Stroke) = (joined.last_mut(), s.0) {
            // Stroke, a little paper, stroke: one stroke.
            if prev.0 == Column::Stroke && s.1 <= prev.2 + 2 {
                prev.2 = s.2;
                continue;
            }
        }
        if s.0 == Column::Paper && s.2 - s.1 <= 2 && joined.last().is_some_and(|p| p.0 == Column::Stroke) {
            continue;
        }
        joined.push(s);
    }
    let h = HEIGHT as f32;
    let reach = (REACH * h) as usize;
    let mut out: Vec<Piece> = Vec::new();
    let mut last_end = 0usize;
    for (kind, from, to) in joined {
        if kind == Column::Paper {
            continue;
        }
        if from > last_end + reach {
            break;
        }
        match kind {
            Column::Stroke if (to - from) as f32 >= MIN_RULE * h => {
                out.push(Piece::Rule { from, to });
                last_end = to;
            }
            Column::Ink if (to - from) as f32 <= MARK_WIDE * h => {
                // A mark only between runs (or after the first, until the next is found).
                if out.is_empty() {
                    break;
                }
                out.push(Piece::Mark { from, to });
                last_end = to;
            }
            Column::Ink => break,
            _ => {}
        }
    }
    while matches!(out.last(), Some(Piece::Mark { .. })) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A strip of paper `width` columns wide with strokes on rows 30..33 over `rules` and full-height
    /// marks over `marks`.
    fn strip(width: usize, rules: &[(usize, usize)], marks: &[(usize, usize)]) -> Vec<u8> {
        let mut px = vec![240u8; width * HEIGHT];
        for &(a, b) in rules {
            for x in a..b {
                for y in 30..33 {
                    px[x * HEIGHT + y] = 20;
                }
            }
        }
        for &(a, b) in marks {
            for x in a..b {
                for y in 10..36 {
                    px[x * HEIGHT + y] = 20;
                }
            }
        }
        px
    }

    #[test]
    fn strokes_on_the_baseline_are_underscores_and_marks_between_them_count() {
        // "____ / ____": two runs of 80 columns with a slash between, the baseline at row 30.
        let px = strip(400, &[(20, 100), (130, 210)], &[(110, 118)]);
        assert_eq!(pieces(&px, 400, 30), [Piece::Rule { from: 20, to: 100 }, Piece::Mark { from: 110, to: 118 }, Piece::Rule { from: 130, to: 210 }]);
        // A word after a run ends the strip; a mark after the last run is no part of it.
        let px = strip(400, &[(20, 100)], &[(120, 126), (200, 260)]);
        assert_eq!(pieces(&px, 400, 30), [Piece::Rule { from: 20, to: 100 }]);
        // A stroke far from the baseline (a rule through the middle of the strip) or too short, or
        // starting far from the line, is none.
        assert!(pieces(&px, 400, 10).is_empty());
        assert!(pieces(&strip(400, &[(20, 40)], &[]), 400, 30).is_empty());
        assert!(pieces(&strip(400, &[(250, 380)], &[]), 400, 30).is_empty());
        // Paper only, or a strip too short for its pixels.
        assert!(pieces(&strip(100, &[], &[]), 100, 30).is_empty());
        assert!(pieces(&[0u8; 10], 100, 30).is_empty());
    }
}
