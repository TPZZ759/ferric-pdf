//! Text recognition. Each line box is cut out of the page, straightened and scaled to the
//! recognition model's height; the model gives, for each column step, how likely each character
//! is, and CTC decoding (best path: drop repeats and blanks) turns that into text. The step a
//! character was read at says where it is, which places each word.

use rten_imageproc::{RotatedRect, Vec2};
use rten_tensor::NdTensor;
use rten_tensor::prelude::*;

use crate::Word;
use crate::image::Rgb;

/// The model's input height.
const HEIGHT: usize = 48;
/// The narrowest input: short words are padded to the width the model was trained at.
const MIN_WIDTH: usize = 320;
/// The widest line cut out (longer lines are squeezed).
const MAX_WIDTH: usize = 3200;
/// Lines read in one run of the model.
const BATCH: usize = 8;
/// Lines read with less mean confidence than this are dropped (noise, pictures, rules).
const MIN_CONFIDENCE: f32 = 0.5;
/// A box this much taller than wide is vertical text, read turned a quarter turn.
const VERTICAL: f32 = 1.5;

/// The character list of a recognition model, from its `inference.yml`
/// (`PostProcess` ▸ `character_dict`: one character per item, plain or single-quoted).
pub(crate) fn parse_dict(yml: &str) -> Result<Vec<String>, String> {
    let mut lines = yml.lines().skip_while(|l| l.trim() != "character_dict:");
    if lines.next().is_none() {
        return Err("no character_dict in the model's inference.yml".into());
    }
    let mut out = Vec::new();
    for l in lines {
        let Some(v) = l.strip_prefix("  - ") else { break };
        let v = match v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            Some(q) if v.len() >= 2 => q.replace("''", "'"),
            _ => v.to_string(),
        };
        out.push(v);
    }
    if out.is_empty() {
        return Err("the model's character_dict is empty".into());
    }
    Ok(out)
}

/// Where a line box is cut from: its centre, the unit axes along (`u`, the reading direction)
/// and across (`v`, top to bottom) the text, their lengths, and the width it is scaled to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Crop {
    center: Vec2,
    u: Vec2,
    v: Vec2,
    lu: f32,
    lv: f32,
    width: usize,
}

impl Crop {
    /// The cut for `rect` (up axis pointing up the image).
    pub fn new(rect: &RotatedRect) -> Crop {
        let c = rect.center();
        let up = rect.up_axis();
        let right = Vec2::from_xy(-up.y, up.x);
        let down = Vec2::from_xy(-up.x, -up.y);
        let (w, h) = (rect.width().max(1.0), rect.height().max(1.0));
        let (u, v, lu, lv) = if h >= w * VERTICAL {
            // Top to bottom, as the model reads the box turned a quarter turn anticlockwise.
            (down, Vec2::from_xy(-right.x, -right.y), h, w)
        } else {
            (right, down, w, h)
        };
        let width = ((HEIGHT as f32 * lu / lv).round() as usize).clamp(8, MAX_WIDTH);
        Crop { center: Vec2::from_xy(c.x, c.y), u, v, lu, lv, width }
    }

    /// The image point at fractions (`fu`, `fv`) of the box along and across the text.
    pub fn point(&self, fu: f32, fv: f32) -> (f32, f32) {
        let p = self.center + self.u * ((fu - 0.5) * self.lu) + self.v * ((fv - 0.5) * self.lv);
        (p.x, p.y)
    }

    /// The axis-aligned box `[left, top, right, bottom]` of the part of the line from `fu0` to
    /// `fu1` (fractions along it).
    fn span(&self, fu0: f32, fu1: f32) -> [f32; 4] {
        let pts = [self.point(fu0, 0.0), self.point(fu1, 0.0), self.point(fu0, 1.0), self.point(fu1, 1.0)];
        let xs = pts.map(|p| p.0);
        let ys = pts.map(|p| p.1);
        let min = |a: [f32; 4]| a.into_iter().fold(f32::INFINITY, f32::min);
        let max = |a: [f32; 4]| a.into_iter().fold(f32::NEG_INFINITY, f32::max);
        [min(xs), min(ys), max(xs), max(ys)]
    }
}

/// A character read at time step `step` with probability `prob`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Read {
    pub text: String,
    pub step: usize,
    pub prob: f32,
}

/// Best-path CTC decoding of one line's `steps` × `classes` probabilities: class 0 is the blank,
/// classes 1..=n are `dict`, class n + 1 is a space. Repeats of a class are one character
/// unless a blank separates them.
pub(crate) fn ctc_decode(probs: &[f32], steps: usize, classes: usize, dict: &[String]) -> Vec<Read> {
    let mut out = Vec::new();
    let mut prev = 0usize;
    for t in 0..steps {
        let Some(row) = probs.get(t * classes..(t + 1) * classes) else { break };
        let (best, p) = row.iter().copied().enumerate().fold((0usize, f32::NEG_INFINITY), |a, (i, v)| if v > a.1 { (i, v) } else { a });
        if best != 0 && best != prev {
            let text = if best == dict.len() + 1 { Some(" ".to_string()) } else { dict.get(best - 1).cloned() };
            if let Some(text) = text {
                out.push(Read { text, step: t, prob: p });
            }
        }
        prev = best;
    }
    out
}

/// Characters a right-to-left line keeps in reading order among themselves when it is turned
/// around: Latin letters, digits and the punctuation that goes with numbers.
fn keeps_order(c: char) -> bool {
    c.is_ascii_alphanumeric() || " :*./%+-".contains(c)
}

/// A right-to-left word read left to right on the page, in reading order: runs of
/// [`keeps_order`] characters stay as they are, everything else is reversed.
pub(crate) fn visual_to_logical(s: &str) -> String {
    let mut units: Vec<String> = Vec::new();
    let mut run = String::new();
    for c in s.chars() {
        if keeps_order(c) {
            run.push(c);
        } else {
            if !run.is_empty() {
                units.push(std::mem::take(&mut run));
            }
            units.push(c.to_string());
        }
    }
    if !run.is_empty() {
        units.push(run);
    }
    units.into_iter().rev().collect()
}

/// Group decoded characters into words (split at spaces), each placed along the cut by the steps
/// it was read at. `width` is the cut's own width, `padded` the batch width the model saw.
pub(crate) fn words(reads: &[Read], crop: &Crop, steps: usize, padded: usize, rtl: bool) -> Vec<Word> {
    let step_px = padded as f32 / steps.max(1) as f32;
    let mut out = Vec::new();
    let mut flush = |group: &mut Vec<&Read>| {
        if let (Some(first), Some(last)) = (group.first(), group.last()) {
            let text: String = group.iter().map(|r| r.text.as_str()).collect();
            let fu0 = (first.step as f32 * step_px / crop.width as f32).clamp(0.0, 1.0);
            let fu1 = ((last.step + 1) as f32 * step_px / crop.width as f32).clamp(0.0, 1.0);
            let text = if rtl { visual_to_logical(&text) } else { text };
            if !text.trim().is_empty() {
                out.push(Word { text, rect: crop.span(fu0, fu1.max(fu0)) });
            }
        }
        group.clear();
    };
    let mut group: Vec<&Read> = Vec::new();
    for r in reads {
        if r.text.trim().is_empty() {
            flush(&mut group);
        } else {
            group.push(r);
        }
    }
    flush(&mut group);
    if rtl {
        out.reverse();
    }
    out
}

pub(crate) struct Recognizer {
    model: rten::Model,
    dict: Vec<String>,
    rtl: bool,
}

impl Recognizer {
    pub fn new(model: rten::Model, dict: Vec<String>, rtl: bool) -> Recognizer {
        Recognizer { model, dict, rtl }
    }

    /// Read each line box of `img`: its words in reading order, or `None` when nothing was read
    /// with confidence.
    pub fn recognize(&self, img: &Rgb, boxes: &[RotatedRect]) -> Result<Vec<Option<Vec<Word>>>, String> {
        let crops: Vec<Crop> = boxes.iter().map(Crop::new).collect();
        let mut order: Vec<usize> = (0..crops.len()).collect();
        order.sort_by_key(|&i| crops.get(i).map_or(0, |c| c.width));
        let mut out: Vec<Option<Vec<Word>>> = vec![None; crops.len()];
        for chunk in order.chunks(BATCH) {
            let padded = chunk.iter().filter_map(|&i| crops.get(i)).map(|c| c.width).max().unwrap_or(0).max(MIN_WIDTH);
            let n = chunk.len();
            let plane = HEIGHT * padded;
            // Padding is 0 after normalisation (mid grey), as the model was trained.
            let mut data = vec![0f32; n * 3 * plane];
            for (b, crop) in chunk.iter().filter_map(|&i| crops.get(i)).enumerate() {
                for y in 0..HEIGHT {
                    let fv = (y as f32 + 0.5) / HEIGHT as f32;
                    for x in 0..crop.width {
                        let (px, py) = crop.point((x as f32 + 0.5) / crop.width as f32, fv);
                        let [r, g, bl] = img.sample(px, py);
                        for (c, val) in [bl, g, r].into_iter().enumerate() {
                            if let Some(d) = data.get_mut(b * 3 * plane + c * plane + y * padded + x) {
                                *d = val / 127.5 - 1.0;
                            }
                        }
                    }
                }
            }
            let input = NdTensor::try_from_data([n, 3, HEIGHT, padded], data).map_err(|e| format!("{e:?}"))?;
            let output = self.model.run_one(input.view().into(), None).map_err(|e| e.to_string())?;
            let seq: NdTensor<f32, 3> = output.try_into().map_err(|_| "the recognition model gave an unexpected output".to_string())?;
            let [_, steps, classes] = seq.shape();
            if classes != self.dict.len() + 2 {
                return Err(format!("the recognition model reads {} characters but its list has {}", classes.saturating_sub(2), self.dict.len()));
            }
            let all: Vec<f32> = seq.iter().copied().collect();
            for (b, &i) in chunk.iter().enumerate() {
                let Some(crop) = crops.get(i) else { continue };
                let Some(probs) = all.get(b * steps * classes..(b + 1) * steps * classes) else { continue };
                let reads = ctc_decode(probs, steps, classes, &self.dict);
                let shown: Vec<&Read> = reads.iter().filter(|r| !r.text.trim().is_empty()).collect();
                if shown.is_empty() {
                    continue;
                }
                let confidence = shown.iter().map(|r| r.prob).sum::<f32>() / shown.len() as f32;
                if confidence < MIN_CONFIDENCE {
                    continue;
                }
                let w = words(&reads, crop, steps, padded, self.rtl);
                if let Some(slot) = out.get_mut(i) {
                    *slot = (!w.is_empty()).then_some(w);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rten_imageproc::PointF;

    #[test]
    fn parses_plain_and_quoted_items_up_to_the_end_of_the_list() {
        let yml = "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - '!'\n  - ''''\n  - a\n  - é\n  - \\\n  - '0'\nOther: 1\n";
        assert_eq!(parse_dict(yml).unwrap(), ["!", "'", "a", "é", "\\", "0"]);
        assert!(parse_dict("PostProcess:\n  name: x\n").is_err());
        assert!(parse_dict("character_dict:\nnext: 1\n").is_err());
    }

    fn one_hot(seq: &[usize], classes: usize) -> Vec<f32> {
        seq.iter().flat_map(|&c| (0..classes).map(move |i| if i == c { 0.9 } else { 0.1 / classes as f32 })).collect()
    }

    #[test]
    fn ctc_drops_blanks_and_repeats_and_maps_the_last_class_to_a_space() {
        let dict: Vec<String> = ["a", "b"].map(String::from).to_vec();
        // a a _ a b space b
        let probs = one_hot(&[1, 1, 0, 1, 2, 3, 2], 4);
        let text: String = ctc_decode(&probs, 7, 4, &dict).iter().map(|r| r.text.clone()).collect();
        assert_eq!(text, "aab b");
        assert_eq!(ctc_decode(&probs, 7, 4, &dict)[2].step, 4);
        // Short buffers stop early instead of failing.
        assert_eq!(ctc_decode(&probs[..6], 7, 4, &dict).len(), 1);
    }

    #[test]
    fn right_to_left_words_are_reversed_but_numbers_and_latin_keep_their_order() {
        assert_eq!(visual_to_logical("ابج"), "جبا");
        assert_eq!(visual_to_logical("ب123ا"), "ا123ب");
        assert_eq!(visual_to_logical("PDF"), "PDF");
    }

    fn upright(cx: f32, cy: f32, w: f32, h: f32) -> RotatedRect {
        RotatedRect::new(PointF::from_yx(cy, cx), Vec2::from_xy(0.0, -1.0), w, h)
    }

    #[test]
    fn a_horizontal_box_reads_left_to_right_and_a_tall_one_top_to_bottom() {
        let c = Crop::new(&upright(100.0, 50.0, 200.0, 20.0));
        assert_eq!(c.width, 480);
        assert_eq!(c.point(0.0, 0.0), (0.0, 40.0));
        assert_eq!(c.point(1.0, 1.0), (200.0, 60.0));
        let v = Crop::new(&upright(100.0, 100.0, 20.0, 200.0));
        // Reading starts at the top and runs down the page.
        let (x0, y0) = v.point(0.0, 0.5);
        let (x1, y1) = v.point(1.0, 0.5);
        assert!((x0 - 100.0).abs() < 1e-3 && (y0 - 0.0).abs() < 1e-3 && (y1 - 200.0).abs() < 1e-3 && (x1 - 100.0).abs() < 1e-3);
    }

    #[test]
    fn words_are_placed_by_the_steps_they_were_read_at() {
        let crop = Crop::new(&upright(240.0, 24.0, 480.0, 48.0));
        let r = |t: &str, step| Read { text: t.into(), step, prob: 0.9 };
        // 60 steps over a 480-pixel cut: 8 pixels a step.
        let reads = [r("H", 0), r("i", 2), r(" ", 5), r("y", 10), r("o", 12)];
        let w = words(&reads, &crop, 60, 480, false);
        assert_eq!(w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hi", "yo"]);
        let near = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3);
        assert!(near(w[0].rect, [0.0, 0.0, 24.0, 48.0]), "{:?}", w[0].rect);
        assert!(near(w[1].rect, [80.0, 0.0, 104.0, 48.0]), "{:?}", w[1].rect);
        // Right to left: the rightmost word comes first.
        let w = words(&reads, &crop, 60, 480, true);
        assert_eq!(w[0].text, "yo");
    }
}
