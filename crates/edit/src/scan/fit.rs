//! Fitting new words into the room they have on a scanned row. A scan's letters rarely have the
//! widths of the face the new ones are drawn in (another face, a wrong recognition, a condensed
//! scan), and the row goes on after them: more words, the next column of a table, a rule. So the
//! new letters are set as wide as the scan's letters are against the face ([`set_width`]) and
//! fitted to the room up to the next ink on the row (read in the picture), within the paragraph's
//! box when they can be:
//!
//! 1. as they are, when they fit;
//! 2. condensed (down to [`MIN_SCALE`]), when that makes them fit;
//! 3. a little smaller (down to [`MIN_SHRINK`]) where they stand;
//! 4. with the rest of the row moved along, when there is free paper after it: its own pixels,
//!    moved by whole pixels ([`Move`]), never redrawn from what the recognition read;
//! 5. smaller, as a last resort, when even that would paint over ink.
//!
//! The last words of a row may also run past the paragraph's box into free paper, as they are or
//! condensed. Words replaced one for one ([`super::Target::Words`]: a word retyped, two words
//! swapped, across runs of a row too, a line retyped with some of its words changed) are
//! repainted where they stand, consecutive changed words as one run from the first one's start,
//! and every other word of the paragraph is left as it is in the scan. Deleted words leave no
//! gap: the rest of the row closes up, again in its own pixels.

use std::ops::Range;

use super::layer::LayerWord;
use super::{Measured, Metrics, Run, Scan, Slot, Style, direction, em_along, kept_words, layer_size, look};
use crate::EditError;

/// The most new letters are condensed before the row moves along or they get smaller.
pub(crate) const MIN_SCALE: f64 = 0.85;
/// How much longer than its room a run may be and still count as the same words in a wider face
/// ([`fit`]).
const OVERFLOW: f64 = 1.5;
/// The smallest a run is made rather than moving the rest of its row along ([`lay_words`]).
const MIN_SHRINK: f64 = 0.8;
/// The word space kept before the next ink, in ems: at least, at most.
const GAP: (f64, f64) = (0.15, 0.35);
/// How much narrower or wider than the face new letters may be set to match the scan's
/// ([`set_width`]).
const SET_WIDTH: (f64, f64) = (0.8, 1.2);
/// The farthest the next ink is looked for (pixels past where it would matter).
const MAX_LOOK: f64 = 20_000.0;

/// One word of a scanned row ([`super::Target::Words`]): the line it is drawn in (an index into
/// [`crate::text_lines`]), its drawn words there (a range of the line's words in page order, see
/// [`super::visual`]) and its new text when it changes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RowWord {
    pub line: usize,
    pub words: Range<usize>,
    pub new: Option<String>,
}

/// How a run of new letters `width` wide fits (all lengths along the line from where it starts):
/// `soft` is the room it may take freely (to the next ink less a word space, within the
/// paragraph's box), `hard` the room to the next ink less a word space (infinite when there is
/// none). Its horizontal scale and its size factor, or `None` when it fits the soft room only
/// condensed further than [`MIN_SCALE`] and `last_resort` is not set (the row may move along).
pub(crate) fn fit(width: f64, soft: f64, hard: f64, last_resort: bool) -> Option<(f64, f64)> {
    if !(width.is_finite() && width > 0.0) {
        return Some((1.0, 1.0));
    }
    if width <= soft {
        return Some((1.0, 1.0));
    }
    if width * MIN_SCALE <= soft {
        return Some((soft / width, 1.0));
    }
    if !last_resort {
        return None;
    }
    // Past the box into free paper: a modest overflow (the same words in a wider face) condensed
    // as far as it may be, a much longer new text as it is.
    let scale = if width <= OVERFLOW * soft { MIN_SCALE } else { 1.0 };
    if width * scale <= hard {
        return Some((scale, 1.0));
    }
    if width * MIN_SCALE <= hard {
        return Some((hard / width, 1.0));
    }
    if hard.is_finite() && hard > 0.0 { Some((MIN_SCALE, hard / (width * MIN_SCALE))) } else { Some((1.0, 1.0)) }
}

/// Where the next ink after `from` lies along measured line `ml` (frame `s`, pixels), up to `to`:
/// the first column with ink across the line's small letters (just above the baseline to the
/// x-height), read pixel by pixel in the picture. Everything counts: words of the row in other
/// runs or paragraphs, rules, marks. `None` when there is none.
pub(crate) fn next_ink(scan: &Scan, ml: &Measured, from: f64, to: f64) -> Option<f64> {
    let m = &ml.m;
    let xh = m.x_t - m.base_t;
    if !(xh.is_finite() && xh > 0.0 && from.is_finite() && to.is_finite()) {
        return None;
    }
    let ink_lum = 0.299 * m.ink[0] + 0.587 * m.ink[1] + 0.114 * m.ink[2];
    let dev = m.erase_dev.max(0.4 * (ink_lum - m.bg_lum).abs());
    let n = (0.8 * xh).ceil().clamp(1.0, 64.0) as usize;
    let heights: Vec<f64> = (0..n).map(|k| m.base_t + 0.1 * xh + 0.8 * xh * (k as f64 + 0.5) / n as f64).collect();
    let need = if n >= 6 { 2 } else { 1 };
    let to = to.min(from + MAX_LOOK);
    let inked = |s: f64| {
        heights.iter().filter(|&&tp| look::lum_at(&scan.raster, ml.frame.at(s, m.t_at(s, tp))).is_some_and(|l| (l - m.bg_lum).abs() > dev)).count()
            >= need
    };
    // Two columns in a row: a speck of noise isn't a word.
    let mut s = from;
    let mut before = false;
    while s <= to + 1.0 {
        let now = inked(s);
        if now && before {
            return Some(s - 1.0);
        }
        before = now;
        s += 1.0;
    }
    None
}

/// The room a run of new letters `width` wide (pixels) starting at `start` has on line `ml`,
/// where the letters it replaces end at `old_end`, the next word of the row starts at `next_word`
/// (its letters may be outlines an earlier edit drew, not in the picture) and the paragraph's box
/// ends at `bound` (frame `s`), fitted ([`fit`]): its scale and size factor.
pub(crate) fn room_fit(
    scan: &Scan,
    ml: &Measured,
    (start, old_end, next_word, bound): (f64, f64, Option<f64>, f64),
    width: f64,
    px: f64,
    last_resort: bool,
) -> Option<(f64, f64)> {
    // From a little past the old letters' ink (their soft edges aren't the next word).
    let ink = next_ink(scan, ml, old_end + (0.06 * px).max(1.5), start + width + GAP.1 * px + 2.0);
    let next = match (ink, next_word) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let (soft, hard) = rooms(next, start, old_end, bound, px);
    fit(width, soft, hard, last_resort)
}

/// The soft and hard rooms ([`fit`]) from `start`, with the next ink at `next`.
fn rooms(next: Option<f64>, start: f64, old_end: f64, bound: f64, px: f64) -> (f64, f64) {
    let edge = bound.max(old_end);
    match next {
        Some(n) => {
            let gap = (n - old_end).clamp(GAP.0 * px, GAP.1 * px);
            ((n - gap).min(edge) - start, n - gap - start)
        }
        None => (edge - start, f64::INFINITY),
    }
}

/// What a [`super::Target::Words`] edit erases (per measured line, its words), draws (runs) and
/// writes in the text layer (per measured line, its words in order), and the face it draws in.
pub(crate) struct Laid {
    pub erase: Vec<Vec<usize>>,
    pub runs: Vec<Run>,
    pub layer: Vec<Vec<Slot>>,
    pub metrics: Metrics,
    pub moves: Vec<Move>,
}

/// Words of a row moved along their line ([`lay_words`]): their pixels move, they are never
/// redrawn, so what they say stays what the scan says whatever the recognition read.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Move {
    /// The measured line, and its word groups (ranges of its drawn words) that move.
    pub m: usize,
    pub words: Vec<Range<usize>>,
    /// Their ink along the line (frame `s`, pixels), and how far it moves along it.
    pub span: (f64, f64),
    pub delta: f64,
}

/// Whether moving ink that ends at `end` along `ml` by `delta` (pixels) lands on free paper inside
/// the picture: no ink up to a word space past its new end.
fn room_after(scan: &Scan, ml: &Measured, end: f64, delta: f64, px: f64) -> bool {
    let to = end + delta + GAP.0 * px;
    if next_ink(scan, ml, end + (0.06 * px).max(1.5), to + 1.0).is_some() {
        return false;
    }
    let m = &ml.m;
    let (w, h) = (scan.raster.w as f64, scan.raster.h as f64);
    [m.bottom_t, m.top_t].iter().all(|&tp| {
        let p = ml.frame.at(to, m.t_at(to, tp));
        p[0].is_finite() && p[1].is_finite() && (0.0..w).contains(&p[0]) && (0.0..h).contains(&p[1])
    })
}

/// How wide a scanned line's letters are set against `metrics`' face (their ink over the face's
/// for the same text, median over the line's words of three letters or more), within
/// [`SET_WIDTH`]; 1 when no word could be compared. New letters are drawn as much narrower or
/// wider: a reversed word then takes the room the old one had.
fn set_width(ml: &Measured, metrics: &Metrics, px: f64) -> f64 {
    let mut ratios: Vec<f64> = crate::text::word_groups(&ml.line)
        .into_iter()
        .filter_map(|g| {
            let text: String = ml.line.words.get(g.clone())?.iter().map(|w| w.text.trim()).collect();
            let last = text.chars().last()?;
            if text.chars().count() < 3 {
                return None;
            }
            let inks: Vec<(f64, f64)> = ml.m.words.get(g)?.iter().filter_map(|w| w.ink_s).collect();
            let a = inks.iter().map(|s| s.0).reduce(f64::min)?;
            let b = inks.iter().map(|s| s.1).reduce(f64::max)?;
            // The face's ink: its advance less the side bearings (the last letter's right one
            // taken to be about its left one).
            let face = (metrics.advance(&text) - metrics.lsb(&text) - metrics.lsb(&last.to_string())) * px;
            let r = (b - a) / face;
            (face > 1.0 && r.is_finite() && r > 0.0).then_some(r)
        })
        .collect();
    if ratios.is_empty() {
        return 1.0;
    }
    ratios.sort_by(f64::total_cmp);
    ratios.get(ratios.len() / 2).copied().unwrap_or(1.0).clamp(SET_WIDTH.0, SET_WIDTH.1)
}

/// One word of a row, measured: its measured line, its words there, its new text, and its ink
/// along its line.
struct Item {
    m: usize,
    words: Range<usize>,
    new: Option<String>,
    ink: (f64, f64),
}

/// Lay out a [`super::Target::Words`] edit: `measured` are the rows' lines, `members` their
/// indexes into [`crate::text_lines`] (one for one), `bound` the paragraph's box (user space).
#[allow(clippy::too_many_arguments)]
pub(crate) fn lay_words(
    scan: &Scan,
    measured: &[Measured],
    members: &[usize],
    rows: &[Vec<RowWord>],
    bound: [f64; 4],
    st: &Style,
    pick: &dyn Fn(&str) -> Metrics,
) -> Result<Laid, EditError> {
    let rows: Vec<Vec<Item>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .filter_map(|w| {
                    let m = members.iter().position(|l| *l == w.line)?;
                    let ml = measured.get(m)?;
                    let spans: Vec<(f64, f64)> = ml.m.words.get(w.words.clone())?.iter().map(|x| x.ink_s.unwrap_or(x.box_s)).collect();
                    let ink = (spans.iter().map(|s| s.0).reduce(f64::min)?, spans.iter().map(|s| s.1).reduce(f64::max)?);
                    Some(Item { m, words: w.words.clone(), new: w.new.clone(), ink })
                })
                .collect::<Vec<Item>>()
        })
        .map(|mut row| {
            // In the order the words stand along the row (its runs may be drawn in another
            // order): words are consecutive, and a run of them one run, only side by side.
            let key = |it: &Item| -> f64 {
                let (Some(base), Some(other)) = (row.first().and_then(|f| measured.get(f.m)), measured.get(it.m)) else { return it.ink.0 };
                let (a, b) = other.m.baseline();
                base.frame.local(other.frame.at(it.ink.0, a + b * it.ink.0)).map_or(it.ink.0, |p| p.0)
            };
            let keys: Vec<f64> = row.iter().map(key).collect();
            let mut order: Vec<usize> = (0..row.len()).collect();
            order.sort_by(|x, y| keys.get(*x).unwrap_or(&0.0).total_cmp(keys.get(*y).unwrap_or(&0.0)));
            let mut slots: Vec<Option<Item>> = row.drain(..).map(Some).collect();
            order.iter().filter_map(|&k| slots.get_mut(k).and_then(Option::take)).collect()
        })
        .collect();
    // One face for every run, chosen for the new words (the words left standing are never
    // redrawn, so what the recognition made of them doesn't matter).
    let new: Vec<&str> = rows.iter().flatten().filter_map(|i| i.new.as_deref()).filter(|t| !t.is_empty()).collect();
    let metrics = pick(&new.join(" "));
    let mut erase: Vec<Vec<usize>> = measured.iter().map(|_| Vec::new()).collect();
    let mut runs: Vec<Run> = Vec::new();
    let mut moves: Vec<Move> = Vec::new();
    // Per measured line: the runs it owns, by where they start along it.
    let mut owned: Vec<Vec<(f64, usize)>> = measured.iter().map(|_| Vec::new()).collect();
    let no_direction = || EditError::Invalid("the line has no direction".into());
    for row in &rows {
        let mut i = 0usize;
        while i < row.len() {
            let Some(first) = row.get(i).filter(|it| it.new.is_some()) else {
                i += 1;
                continue;
            };
            let mut j = i;
            while row.get(j).is_some_and(|it| it.new.is_some()) {
                j += 1;
            }
            let Some(ml) = measured.get(first.m) else { break };
            let px = em_along(scan, ml, st);
            // Every word of the row along this line (its frame, pixels).
            let along = |it: &Item| -> Option<(f64, f64)> {
                if it.m == first.m {
                    return Some(it.ink);
                }
                let other = measured.get(it.m)?;
                let (a, b) = other.m.baseline();
                let s = |v: f64| ml.frame.local(other.frame.at(v, a + b * v)).map(|p| p.0);
                Some((s(it.ink.0)?, s(it.ink.1)?))
            };
            let bound_s = [[bound[0], bound[1]], [bound[2], bound[1]], [bound[0], bound[3]], [bound[2], bound[3]]]
                .iter()
                .filter_map(|p| ml.frame.local(scan.to_px(*p)).map(|q| q.0))
                .fold(f64::NEG_INFINITY, f64::max);
            let text: String = row
                .get(i..j)
                .map_or_else(Vec::new, |its| its.iter().filter_map(|it| it.new.as_deref()).filter(|t| !t.is_empty()).collect::<Vec<_>>())
                .join(" ");
            let old_end = row.get(i..j).map_or(first.ink.1, |its| its.iter().filter_map(along).map(|s| s.1).fold(first.ink.1, f64::max));
            let next_word = row.get(j).and_then(along).map(|s| s.0);
            for it in row.get(i..j).unwrap_or_default() {
                if let Some(e) = erase.get_mut(it.m) {
                    e.extend(it.words.clone());
                }
            }
            // The rest of the row may move along (its own pixels, never redrawn) when its words
            // are all unchanged, on this line, and their ink is in the picture.
            let rest = row.get(j..).unwrap_or_default();
            let movable = !rest.is_empty() && rest.iter().all(|it| it.new.is_none() && it.m == first.m) && ml.stored.is_none();
            let rest_span =
                (rest.iter().map(|it| it.ink.0).fold(f64::INFINITY, f64::min), rest.iter().map(|it| it.ink.1).fold(f64::NEG_INFINITY, f64::max));
            let shifted = |delta: f64| Move { m: first.m, words: rest.iter().map(|it| it.words.clone()).collect(), span: rest_span, delta };
            if text.is_empty() {
                // Words deleted: the rest of the row closes up to where they started.
                if movable && rest_span.0.is_finite() && rest_span.0 > first.ink.0 {
                    moves.push(shifted(first.ink.0 - rest_span.0));
                }
                i = j;
                continue;
            }
            // The scan's letters are set as wide as they are against the face; the new ones too.
            let set = set_width(ml, &metrics, px);
            let start = first.ink.0 - metrics.lsb(&text) * px * set;
            let width = metrics.advance(&text) * px * set;
            let mut fitted = room_fit(scan, ml, (start, old_end, next_word, bound_s), width, px, j == row.len());
            if fitted.is_none() {
                // It doesn't fit before the next word, even condensed: the words are made a
                // little smaller where they stand (every other word keeps its pixels), else the
                // rest of the row moves along when there is free paper after it, else they are
                // made as small as they must be.
                let gap = (rest_span.0 - old_end).clamp(GAP.0 * px, GAP.1 * px);
                let delta = start + width + gap - rest_span.0;
                let free = movable && delta.is_finite() && delta > 0.0 && room_after(scan, ml, rest_span.1, delta, px);
                let alone = room_fit(scan, ml, (start, old_end, next_word, bound_s), width, px, true);
                match alone {
                    Some(f) if f.1 >= MIN_SHRINK || !free => fitted = Some(f),
                    _ => {
                        moves.push(shifted(delta));
                        fitted = Some((1.0, 1.0));
                    }
                }
            }
            let (scale, shrink) = fitted.unwrap_or((1.0, 1.0));
            let (o, u, v) = direction(scan, ml, start).ok_or_else(no_direction)?;
            let box_along = |it: &Item| -> Option<(f64, f64)> {
                let other = measured.get(it.m)?;
                let bs: Vec<(f64, f64)> = other.m.words.get(it.words.clone())?.iter().map(|w| w.box_s).collect();
                let b0 = bs.iter().map(|s| s.0).reduce(f64::min)?;
                let b1 = bs.iter().map(|s| s.1).reduce(f64::max)?;
                if it.m == first.m {
                    return Some((b0, b1));
                }
                let (a, b) = other.m.baseline();
                let s = |val: f64| ml.frame.local(other.frame.at(val, a + b * val)).map(|p| p.0);
                Some((s(b0)?, s(b1)?))
            };
            let to_u = |s_px: f64| {
                let (a, b) = ml.m.baseline();
                let pt = scan.to_user(ml.frame.at(s_px, a + b * s_px));
                let d = super::sub(pt, o);
                d[0] * u[0] + d[1] * u[1]
            };
            let pad = (0.05 * px).max(0.5);
            let lo = i
                .checked_sub(1)
                .and_then(|k| row.get(k))
                .and_then(|it| {
                    let a = along(it).map(|s| s.1);
                    let b = box_along(it).map(|s| s.1);
                    match (a, b) {
                        (Some(x), Some(y)) => Some(x.max(y)),
                        (x, y) => x.or(y),
                    }
                })
                .map(|s| to_u(s + pad))
                .unwrap_or(f64::NEG_INFINITY);
            let next_shift =
                row.get(j).and_then(|it| moves.iter().find(|mv| mv.m == it.m && mv.words.contains(&it.words)).map(|mv| mv.delta)).unwrap_or(0.0);
            let hi = row
                .get(j)
                .and_then(|it| {
                    let a = along(it).map(|s| s.0);
                    let b = box_along(it).map(|s| s.0);
                    match (a, b) {
                        (Some(x), Some(y)) => Some(x.min(y)),
                        (x, y) => x.or(y),
                    }
                })
                .map(|s| to_u(s + next_shift - pad))
                .unwrap_or(f64::INFINITY);
            let layer_bounds = (lo.is_finite() || hi.is_finite()).then_some((lo, hi));
            if let Some(list) = owned.get_mut(first.m) {
                list.push((start, runs.len()));
            }
            runs.push(Run { text, origin: o, u, v, scale: scale * set, shrink, em: Some(layer_size(ml, st)), layer_bounds });
            i = j;
        }
    }
    // Each line's recognised words afterwards: the words left standing where they are (or where
    // they moved to), the runs where they start.
    let mut layer = Vec::with_capacity(measured.len());
    for (k, ((ml, gone), runs_here)) in measured.iter().zip(&erase).zip(&owned).enumerate() {
        // How far a word group of this line moved along it, and that in user space.
        let moved = |g: &Range<usize>| moves.iter().find(|mv| mv.m == k && mv.words.contains(g)).map(|mv| mv.delta);
        let user_shift = |d: f64| super::sub(scan.to_user(ml.frame.at(d, 0.0)), scan.to_user(ml.frame.at(0.0, 0.0)));
        let mut slots: Vec<(f64, Slot)> = crate::text::word_groups(&ml.line)
            .into_iter()
            .filter(|g| !g.clone().any(|w| gone.contains(&w)))
            .filter_map(|g| {
                let d = moved(&g).unwrap_or(0.0);
                let at = ml.m.words.get(g.start).map(|w| w.ink_s.unwrap_or(w.box_s).0)? + d;
                let shift = user_shift(d);
                Some(
                    kept_words(scan, ml, std::slice::from_ref(&g), layer_size(ml, st))
                        .into_iter()
                        .map(move |s| match s {
                            Slot::Kept(w) => Slot::Kept(LayerWord { origin: super::add(w.origin, shift), ..w }),
                            s => s,
                        })
                        .map(move |s| (at, s)),
                )
            })
            .flatten()
            .collect();
        slots.extend(runs_here.iter().map(|&(at, r)| (at, Slot::Run(r))));
        slots.sort_by(|a, b| a.0.total_cmp(&b.0));
        layer.push(slots.into_iter().map(|(_, s)| s).collect());
    }
    Ok(Laid { erase, runs, layer, metrics, moves })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_letters_fit_freely_then_condensed_then_past_the_box_then_smaller() {
        // Fits as it is.
        assert_eq!(fit(90.0, 100.0, 150.0, false), Some((1.0, 1.0)));
        // Condensed into the soft room.
        assert_eq!(fit(110.0, 100.0, 150.0, false), Some((100.0 / 110.0, 1.0)));
        // Not even condensed: the row may move along first.
        assert_eq!(fit(130.0, 100.0, 150.0, false), None);
        // As a last resort, past the box into free paper: condensed when it is a little long, as
        // it is when it is much longer.
        assert_eq!(fit(130.0, 100.0, 150.0, true), Some((MIN_SCALE, 1.0)));
        assert_eq!(fit(160.0, 100.0, 200.0, true), Some((1.0, 1.0)));
        assert_eq!(fit(170.0, 100.0, 150.0, true), Some((150.0 / 170.0, 1.0)));
        // Nothing but ink ahead: smaller, never over it.
        let (scale, shrink) = fit(300.0, 100.0, 150.0, true).unwrap();
        assert!((300.0 * scale * shrink - 150.0).abs() < 1e-9 && scale == MIN_SCALE);
        // Nothing ahead at all: as it is.
        assert_eq!(fit(300.0, 100.0, f64::INFINITY, true), Some((1.0, 1.0)));
        assert_eq!(fit(f64::NAN, 100.0, 150.0, true), Some((1.0, 1.0)));
    }

    #[test]
    fn the_room_stops_a_word_space_before_the_next_ink_and_within_the_box() {
        // Next ink 40 px after the old end (a wide space, kept at 0.35 em = 7 px at 20 px).
        assert_eq!(rooms(Some(140.0), 0.0, 100.0, 300.0, 20.0), (133.0, 133.0));
        // The box ends first.
        assert_eq!(rooms(Some(140.0), 0.0, 100.0, 120.0, 20.0), (120.0, 133.0));
        // Nothing after: the box (or the old end, past a box that ends before it).
        assert_eq!(rooms(None, 10.0, 100.0, 90.0, 20.0), (90.0, f64::INFINITY));
    }
}
