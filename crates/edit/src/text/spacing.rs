//! The spacing a page's producer put between neighbouring glyphs, learned from the page itself, so
//! a retyped word is set the way the rest of the page is.
//!
//! Producers write kerning and their own glyph positioning in different ways: `TJ` adjustments
//! between the glyphs of a string (pair kerning from the font's `GPOS` or AFM, tracking), or each
//! glyph placed on its own with `Td` (Chrome puts every glyph at its hinted, rounded advance). Both
//! are measured here the same way: for two neighbouring glyphs of one word in one font and size,
//! how far the second starts from where the first one's advance ends, in `TJ` units (thousandths
//! of the font size, positive moving left).
//!
//! A new pair is then set as the page set the same pair, else as the page sets anything after the
//! same first glyph when that is consistent (rounded advances), else with the font's pair kerning
//! when the page's spacing agrees with it, else with the line's tracking.

use std::collections::HashMap;

use pdfcraft_content::Op;
use pdfcraft_cos::Object;

use super::Shown;
use crate::geometry;

/// A font resource and its size × horizontal scaling (in hundredths).
pub(super) type FontSize = (Vec<u8>, i64);

/// The key for the glyphs of `s`.
pub(super) fn font_size(s: &Shown) -> FontSize {
    let v = (s.state.size * s.state.scale * 100.0).round();
    (s.font.clone(), if v.is_finite() { v as i64 } else { 0 })
}

/// Most observations kept per pair or glyph (enough for a median).
const MAX_SAMPLES: usize = 32;
/// Most distinct pairs and glyphs learned from one page.
const MAX_KEYS: usize = 20_000;

#[derive(Default, Debug)]
pub(super) struct Spacing {
    pairs: HashMap<(FontSize, u32, u32), Vec<f64>>,
    after: HashMap<(FontSize, u32), Vec<f64>>,
}

fn push<K: std::hash::Hash + Eq>(map: &mut HashMap<K, Vec<f64>>, key: K, n: f64) {
    if map.len() >= MAX_KEYS && !map.contains_key(&key) {
        return;
    }
    let v = map.entry(key).or_default();
    if v.len() < MAX_SAMPLES {
        v.push(n);
    }
}

fn median(v: &[f64]) -> Option<f64> {
    let mut s: Vec<f64> = v.iter().copied().filter(|x| x.is_finite()).collect();
    s.sort_by(f64::total_cmp);
    s.get(s.len() / 2).copied()
}

/// The previous glyph of the run being read: its key, code, and the `TJ` adjustment since it.
struct Prev {
    key: FontSize,
    code: u32,
    n: f64,
}

impl Spacing {
    /// Learn the spacing of every word on the page (`shown`, what `interpret` read from `ops`).
    pub(super) fn observe(ops: &[Op], shown: &[Shown]) -> Spacing {
        let mut sp = Spacing::default();
        // The run before, when it ended in a glyph: (its key, last code, frame, text object, the
        // adjustment after that glyph, which its frame's end includes).
        let mut before: Option<(FontSize, u32, geometry::Frame, usize, f64)> = None;
        for s in shown {
            let (Some((_, m)), Some(op)) = (s.state.font.as_ref(), ops.get(s.op)) else {
                before = None;
                continue;
            };
            let key = font_size(s);
            let size = s.state.size * s.state.scale;
            if size.abs() <= 1e-9 || !size.is_finite() {
                before = None;
                continue;
            }
            // Where this run starts from the end of the one before (same font, size, text object,
            // baseline), as a TJ adjustment.
            let mut prev: Option<Prev> = before.take().and_then(|(k, code, frame, bt, trailing)| {
                if k != key || bt != s.bt {
                    return None;
                }
                let gap = geometry::continues(&frame, &s.frame, s.size.max(1e-6))?;
                let kx = s.frame.kx;
                // A number moves vertical text down (further along), horizontal text back.
                let sign = if s.vertical { -1.0 } else { 1.0 };
                (gap.abs() < s.size * 0.3 && kx > 1e-9).then(|| Prev { key: k, code, n: trailing - sign * (gap / kx) * 1000.0 / size })
            });
            let pieces: Vec<Object> = match op.op.as_slice() {
                b"TJ" => op.operands.first().and_then(Object::as_array).cloned().unwrap_or_default(),
                _ => op.operands.last().cloned().into_iter().collect(),
            };
            for p in &pieces {
                match p {
                    Object::String(st) => {
                        for (code, len) in m.codes(&st.bytes) {
                            let space = m.is_space(code, len) || m.text_of(code).is_some_and(|t| t.chars().all(char::is_whitespace));
                            if let Some(pv) = prev.take()
                                && !space
                            {
                                push(&mut sp.pairs, (pv.key.clone(), pv.code, code), pv.n);
                                push(&mut sp.after, (pv.key, pv.code), pv.n);
                            }
                            prev = (!space).then(|| Prev { key: key.clone(), code, n: 0.0 });
                        }
                    }
                    other => {
                        let Some(n) = other.as_f64() else { continue };
                        // A gap that reads as a space ends the word.
                        if if s.vertical { n } else { -n } / 1000.0 * size > s.state.size * 0.2 {
                            prev = None;
                        } else if let Some(pv) = prev.as_mut() {
                            pv.n += n;
                        }
                    }
                }
            }
            before = prev.map(|p| (key, p.code, s.frame, s.bt, p.n));
        }
        sp
    }

    /// How the page sets glyph `b` after `a` (in `key`), when it shows that very pair.
    pub(super) fn pair(&self, key: &FontSize, a: u32, b: u32) -> Option<f64> {
        self.pairs.get(&(key.clone(), a, b)).and_then(|v| median(v))
    }

    /// How the page sets anything after glyph `a` (in `key`), when every pair after it it shows
    /// agrees (within 4 units): rounded advances.
    pub(super) fn after(&self, key: &FontSize, a: u32) -> Option<f64> {
        let v = self.after.get(&(key.clone(), a))?;
        let (lo, hi) = v.iter().fold((f64::MAX, f64::MIN), |(lo, hi), x| (lo.min(*x), hi.max(*x)));
        (v.len() >= 2 && hi - lo <= 4.0).then(|| median(v)).flatten()
    }

    /// Whether the page's spacing in `key` follows the pair kerning `kern` (em, negative tighter):
    /// most pairs the font kerns are set with its kerning, give or take tracking. Returns the
    /// tracking that goes with it (the median of what is left).
    pub(super) fn follows_kerning(&self, key: &FontSize, kern: &dyn Fn(u32, u32) -> f64) -> Option<f64> {
        let mut residual = Vec::new();
        let (mut kerned, mut agree) = (0usize, 0usize);
        for ((k, a, b), v) in &self.pairs {
            if k != key {
                continue;
            }
            let Some(obs) = median(v) else { continue };
            let want = -kern(*a, *b) * 1000.0;
            residual.push(obs - want);
            if want.abs() >= 5.0 {
                kerned += 1;
                if (obs - want).abs() <= (want.abs() * 0.25).max(6.0) {
                    agree += 1;
                }
            }
        }
        (agree >= 2 && agree * 3 >= kerned * 2).then(|| median(&residual).unwrap_or(0.0))
    }
}
