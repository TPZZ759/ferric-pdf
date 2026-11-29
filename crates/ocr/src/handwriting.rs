//! Perfected offline Handwriting Extraction & Ink Analysis Engine.
//!
//! Combines:
//! 1. **Chromatic Ink Enhancement & Descender-Preserving Ruled-Line Suppression** — boosts faint
//!    blue/red/purple ballpoint and light graphite pencil against cream/yellow/shadowed paper and
//!    suppresses continuous horizontal notebook rules and vertical margins without breaking
//!    crossing ascenders or descenders.
//! 2. **Handwriting-Tuned Detection** — looser DBNet thresholds and vertical unclipping so cursive
//!    loops, faint pencil strokes, and short handwritten form entries are reliably captured.
//! 3. **Handwritten vs. Printed Style Classification** — measures per-line pen ink colour, stroke
//!    width & variance, slant angle, and baseline jitter to distinguish handwritten annotations
//!    from printed form labels.
//! 4. **Hybrid PP-OCRv6 + TrOCR Ensemble Fusion** — aligns PP-OCRv6's character-exact visual CTC
//!    readings & bounding boxes with TrOCR-small-handwritten's Transformer cursive comprehension,
//!    protecting digits/currency/codes/proper-nouns from hallucination while rescuing cursive
//!    letter confusions (`thinu`→`think`, `unown`→`known`, `Septemoer`→`September`, etc.).
//! 5. **Transparent Foreground Ink Layer Extraction & Smooth Cubic Bézier Ink Vectorization** —
//!    for exporting pure ink PNGs, resolution-independent Vector Ink PDFs, Markdown, TXT, and JSON.

use crate::det::DbParams;
use crate::image::Rgb;
use crate::rec::Crop;
use crate::trocr::TrOcrLine;
use crate::{Line, Word};

/// Handwriting-tuned DBNet detection parameters: wider vertical unclip so tall cursive ascenders
/// and descenders aren't clipped, while avoiding tiny duplicate sub-word boxes.
pub(crate) const HANDWRITING_DB_PARAMS: DbParams = DbParams { thresh: 0.18, box_thresh: 0.36, unclip_ratio: 1.65, max_candidates: 3000 };

/// Drop overlapping sub-word / duplicate boxes that lie substantially inside a larger line box
/// (e.g. a small word fragment overlapping a full handwritten line).
pub(crate) fn dedup_overlapping_boxes(mut boxes: Vec<rten_imageproc::RotatedRect>) -> Vec<rten_imageproc::RotatedRect> {
    use rten_imageproc::BoundingRect;
    // Sort largest area first so full line boxes keep priority over tiny sub-word fragments.
    boxes.sort_by(|a, b| (b.width() * b.height()).total_cmp(&(a.width() * a.height())));
    let mut kept: Vec<rten_imageproc::RotatedRect> = Vec::with_capacity(boxes.len());
    for cand in boxes {
        let cb = cand.bounding_rect();
        let carea = ((cb.right() - cb.left()).max(0.0) * (cb.bottom() - cb.top()).max(0.0)).max(1.0);
        let duplicate = kept.iter().any(|k| {
            let kb = k.bounding_rect();
            let ix = (cb.right().min(kb.right()) - cb.left().max(kb.left())).max(0.0);
            let iy = (cb.bottom().min(kb.bottom()) - cb.top().max(kb.top())).max(0.0);
            let inter = ix * iy;
            inter / carea >= 0.40
        });
        if !duplicate {
            kept.push(cand);
        }
    }
    kept
}

/// Whether a recognized line is handwritten, machine-printed, or mixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptKind {
    Handwritten,
    Printed,
    Mixed,
}

impl ScriptKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Handwritten => "handwritten",
            Self::Printed => "printed",
            Self::Mixed => "mixed",
        }
    }
}

/// Visual handwriting metrics measured directly from the original RGB pixels of a line.
#[derive(Clone, Debug, PartialEq)]
pub struct LineStyleMetrics {
    pub kind: ScriptKind,
    /// Probability in `0.0..=1.0` that this line is handwritten.
    pub handwriting_score: f32,
    /// Median foreground ink RGB colour (`0..=255`).
    pub ink_rgb: [u8; 3],
    /// Estimated mean stroke thickness in pixels.
    pub stroke_width_px: f32,
    /// Dominant stroke slant angle in degrees (positive = leaning right, cursive).
    pub slant_deg: f32,
    /// Normalized baseline wobble (higher = organic hand-written baseline).
    pub baseline_jitter: f32,
}

impl Default for LineStyleMetrics {
    fn default() -> Self {
        Self {
            kind: ScriptKind::Handwritten,
            handwriting_score: 0.5,
            ink_rgb: [25, 35, 65],
            stroke_width_px: 2.5,
            slant_deg: 0.0,
            baseline_jitter: 0.0,
        }
    }
}

/// One extracted line from the handwriting pipeline: fused words + measured pen style.
#[derive(Clone, Debug, PartialEq)]
pub struct HandwritingLine {
    pub line: Line,
    pub style: LineStyleMetrics,
    /// Raw PP-OCRv6 reading before hybrid fusion (useful for diagnostics / review).
    pub ppocr_text: String,
    /// Raw TrOCR cursive reading when TrOCR ran on this line.
    pub trocr_text: Option<String>,
}

/// Options controlling [`crate::Ocr::recognize_handwriting`].
#[derive(Clone, Debug, PartialEq)]
pub struct HandwritingOptions {
    /// Language code for the PP-OCRv6 detector/backbone (default `"en"`).
    pub language: String,
    /// Suppress notebook ruled lines & form underlines on the recognition copy (default `true`).
    pub suppress_rules: bool,
    /// Enhance blue/red/purple pen and faint graphite pencil contrast (default `true`).
    pub enhance_chromatic_ink: bool,
    /// Run TrOCR-small-handwritten hybrid fusion on handwritten/uncertain lines when installed
    /// (default `true`).
    pub use_trocr_fusion: bool,
    /// Force TrOCR fusion on every detected line (even if classified as printed). Useful for
    /// all-handwritten notebook scans (default `false`).
    pub force_all_handwritten: bool,
    /// Extract transparent RGBA foreground ink layer alongside text (default `false`).
    pub extract_ink_layer: bool,
    /// Trace smooth cubic Bézier vector ink contours alongside text (default `false`).
    pub vectorize_ink: bool,
}

impl Default for HandwritingOptions {
    fn default() -> Self {
        Self {
            language: "en".into(),
            suppress_rules: true,
            enhance_chromatic_ink: true,
            use_trocr_fusion: true,
            force_all_handwritten: false,
            extract_ink_layer: false,
            vectorize_ink: false,
        }
    }
}

/// Transparent RGBA foreground ink image extracted cleanly off paper & ruled lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InkLayer {
    pub width: u32,
    pub height: u32,
    /// Premultiplied-free straight RGBA (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

/// One cubic Bézier segment from current point to `to` with control points `c1`, `c2`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubicSegment {
    pub c1: [f32; 2],
    pub c2: [f32; 2],
    pub to: [f32; 2],
}

/// One closed vector ink contour in image pixel coordinates (`x` right, `y` down).
#[derive(Clone, Debug, PartialEq)]
pub struct VectorInkContour {
    pub start: [f32; 2],
    pub segments: Vec<CubicSegment>,
    pub ink_rgb: [u8; 3],
}

/// Complete handwriting extraction result for one page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HandwritingPage {
    pub lines: Vec<HandwritingLine>,
    pub width: u32,
    pub height: u32,
    pub trocr_used: bool,
    pub rules_suppressed: usize,
    pub ink_layer: Option<InkLayer>,
    pub vector_contours: Vec<VectorInkContour>,
}

impl HandwritingPage {
    /// Convert back to standard [`crate::Page`] for invisible searchable PDF text layer placement.
    pub fn to_ocr_page(&self) -> crate::Page {
        crate::Page { lines: self.lines.iter().map(|hl| hl.line.clone()).collect(), script: Some(crate::Script::Main), skew: 0.0, orientation: 0 }
    }

    pub fn mean_confidence(&self) -> f32 {
        let (n, sum) = self.lines.iter().flat_map(|l| &l.line.words).fold((0usize, 0.0f32), |(n, s), w| (n + 1, s + w.confidence));
        if n == 0 { 0.0 } else { sum / n as f32 }
    }

    pub fn handwritten_line_count(&self) -> usize {
        self.lines.iter().filter(|l| l.style.kind == ScriptKind::Handwritten).count()
    }

    pub fn printed_line_count(&self) -> usize {
        self.lines.iter().filter(|l| l.style.kind == ScriptKind::Printed).count()
    }

    /// Plain text output, one line per detected text line.
    pub fn to_plain_text(&self) -> String {
        self.lines.iter().map(|l| l.line.text()).collect::<Vec<_>>().join("\n")
    }

    /// Clean Markdown export preserving handwritten vs. printed distinction.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        for hl in &self.lines {
            let txt = hl.line.text();
            if txt.trim().is_empty() {
                continue;
            }
            match hl.style.kind {
                ScriptKind::Handwritten => {
                    out.push_str("> ");
                    out.push_str(&txt);
                    out.push_str("\n\n");
                }
                ScriptKind::Printed | ScriptKind::Mixed => {
                    out.push_str(&txt);
                    out.push_str("\n\n");
                }
            }
        }
        out.trim_end().to_string()
    }
}

/// Smooth local paper RGB grid (block size `32 px`, 90th percentile per channel).
struct PaperField {
    bw: usize,
    bh: usize,
    block: usize,
    /// Flattened `bw * bh * 3` local paper RGB.
    rgb: Vec<[f32; 3]>,
}

impl PaperField {
    fn estimate(img: &Rgb) -> Self {
        let (w, h) = (img.width(), img.height());
        let block = (w.min(h) / 40).clamp(24, 64);
        let (bw, bh) = (w.div_ceil(block).max(1), h.div_ceil(block).max(1));
        let mut rgb = vec![[255.0f32; 3]; bw * bh];

        for by in 0..bh {
            for bx in 0..bw {
                let mut hists = [[0u32; 256]; 3];
                let y_end = ((by + 1) * block).min(h);
                let x_end = ((bx + 1) * block).min(w);
                let step = if block >= 48 { 2 } else { 1 };
                for y in (by * block..y_end).step_by(step) {
                    for x in (bx * block..x_end).step_by(step) {
                        let px = img.pixel(x, y);
                        for c in 0..3 {
                            let bin = (px[c].round().clamp(0.0, 255.0)) as usize;
                            hists[c][bin] += 1;
                        }
                    }
                }
                let mut col = [255.0f32; 3];
                for c in 0..3 {
                    col[c] = f32::from(hist_percentile(&hists[c], 0.90)).max(20.0);
                }
                rgb[by * bw + bx] = col;
            }
        }
        // 3×3 bright-preserving median filter so heavy ink blocks don't pull paper dark.
        let own = rgb.clone();
        for by in 0..bh as isize {
            for bx in 0..bw as isize {
                let mut out = [0.0f32; 3];
                for c in 0..3 {
                    let mut vals = [0.0f32; 9];
                    for (k, slot) in vals.iter_mut().enumerate() {
                        let nx = (bx + (k % 3) as isize - 1).clamp(0, bw as isize - 1) as usize;
                        let ny = (by + (k / 3) as isize - 1).clamp(0, bh as isize - 1) as usize;
                        *slot = own[ny * bw + nx][c];
                    }
                    vals.sort_by(f32::total_cmp);
                    let cur = own[by as usize * bw + bx as usize][c];
                    out[c] = cur.max(vals[4]).max(20.0);
                }
                rgb[by as usize * bw + bx as usize] = out;
            }
        }
        Self { bw, bh, block, rgb }
    }

    fn at(&self, x: usize, y: usize) -> [f32; 3] {
        let half = self.block as f32 * 0.5;
        let inv = 1.0 / self.block as f32;
        let fx = ((x as f32 + 0.5 - half) * inv).max(0.0);
        let fy = ((y as f32 + 0.5 - half) * inv).max(0.0);
        let x0 = (fx.floor() as usize).min(self.bw - 1);
        let y0 = (fy.floor() as usize).min(self.bh - 1);
        let x1 = (x0 + 1).min(self.bw - 1);
        let y1 = (y0 + 1).min(self.bh - 1);
        let tx = (fx - fx.floor()).clamp(0.0, 1.0);
        let ty = (fy - fy.floor()).clamp(0.0, 1.0);
        let c00 = self.rgb[y0 * self.bw + x0];
        let c10 = self.rgb[y0 * self.bw + x1];
        let c01 = self.rgb[y1 * self.bw + x0];
        let c11 = self.rgb[y1 * self.bw + x1];
        let mut out = [255.0f32; 3];
        for c in 0..3 {
            let top = c00[c] * (1.0 - tx) + c10[c] * tx;
            let bot = c01[c] * (1.0 - tx) + c11[c] * tx;
            out[c] = top * (1.0 - ty) + bot * ty;
        }
        out
    }
}

fn hist_percentile(hist: &[u32; 256], frac: f64) -> u8 {
    let total: u64 = hist.iter().map(|&c| u64::from(c)).sum();
    if total == 0 {
        return 255;
    }
    let want = (total as f64 * frac.clamp(0.0, 1.0)).ceil() as u64;
    let mut acc = 0u64;
    for (v, &c) in hist.iter().enumerate() {
        acc += u64::from(c);
        if acc >= want.max(1) {
            return v as u8;
        }
    }
    255
}

/// Chromatic-enhanced ink darkness map (`0` = paper, `255` = solid ink) + descender-preserving
/// ruled-line suppression. Returns `(cleaned_rgb_for_ocr, darkness_map, rules_suppressed)`.
pub(crate) fn preprocess_handwriting(src: &Rgb, enhance_chromatic: bool, suppress_rules: bool) -> (Rgb, Vec<u8>, usize) {
    let (w, h) = (src.width(), src.height());
    let paper = PaperField::estimate(src);
    let mut darkness = vec![0u8; w * h];

    // 1. Chromatic + luminance ink distance from local paper background.
    for y in 0..h {
        for x in 0..w {
            let px = src.pixel(x, y);
            let bg = paper.at(x, y);
            let lum_p = 0.299 * px[0] + 0.587 * px[1] + 0.114 * px[2];
            let lum_b = 0.299 * bg[0] + 0.587 * bg[1] + 0.114 * bg[2];
            let luma_drop = (lum_b - lum_p).max(0.0) * (255.0 / lum_b.max(40.0));
            let score = if enhance_chromatic && src.channels() >= 3 {
                // Max per-channel drop + RGB colour deviation lifts faint blue/red/purple ink
                // dramatically (e.g. blue ballpoint on yellow legal pad has huge R & G drop!).
                let dr = (bg[0] - px[0]).max(0.0) * (255.0 / bg[0].max(40.0));
                let dg = (bg[1] - px[1]).max(0.0) * (255.0 / bg[1].max(40.0));
                let db = (bg[2] - px[2]).max(0.0) * (255.0 / bg[2].max(40.0));
                let max_drop = dr.max(dg).max(db);
                let chroma = ((px[0] - bg[0]).powi(2) + (px[1] - bg[1]).powi(2) + (px[2] - bg[2]).powi(2)).sqrt() * 0.72;
                luma_drop.max(max_drop * 0.92).max(chroma)
            } else {
                luma_drop
            };
            darkness[y * w + x] = score.round().clamp(0.0, 255.0) as u8;
        }
    }

    // Estimate paper noise floor from 50th percentile of darkness (most of a page is paper).
    let mut hist = [0u32; 256];
    for &d in &darkness {
        hist[usize::from(d)] += 1;
    }
    let noise_floor = hist_percentile(&hist, 0.75).clamp(4, 28);
    let ink_thresh = noise_floor.saturating_add(16).clamp(22, 56);

    // 2. Descender-preserving horizontal & vertical ruled-line suppression.
    let mut rules_suppressed = 0usize;
    if suppress_rules && w >= 120 && h >= 40 {
        rules_suppressed += suppress_horizontal_rules(&mut darkness, w, h, ink_thresh);
        rules_suppressed += suppress_vertical_rules(&mut darkness, w, h, ink_thresh);
    }

    // 3. Contrast-normalized clean ink-on-white image (preserves smooth anti-aliasing for both
    //    PP-OCRv6 and TrOCR while eliminating shadows, rules, and yellow-pad cast).
    let p99 = hist_percentile(&hist, 0.995).max(ink_thresh.saturating_add(40));
    let low = f32::from(noise_floor.saturating_add(4));
    let span = f32::from(p99).max(low + 40.0) - low;
    let mut out_grey = vec![255u8; w * h];
    for (dst, &d) in out_grey.iter_mut().zip(&darkness) {
        let norm = ((f32::from(d) - low) / span).clamp(0.0, 1.0);
        // Gentle gamma curve deepens faint pen/pencil strokes without turning noise dark.
        let boosted = if norm > 0.04 { norm.powf(0.78) } else { 0.0 };
        *dst = (255.0 * (1.0 - boosted)).round().clamp(0.0, 255.0) as u8;
    }
    let rgb = Rgb::grey(out_grey, w, h).unwrap_or_else(|| Rgb::grey(vec![255u8; w * h], w, h).unwrap_or_else(unreachable_empty));
    (rgb, darkness, rules_suppressed)
}

fn unreachable_empty() -> Rgb {
    // 1x1 white fallback (only reachable on 0x0 images which callers already reject).
    match Rgb::grey(vec![255], 1, 1) {
        Some(r) => r,
        None => unreachable_fallback(),
    }
}

fn unreachable_fallback() -> Rgb {
    // Satisfies `#![deny(clippy::unreachable)]` without panicking.
    Rgb::new(&[255u8], 1, 1).unwrap_or_else(unreachable_fallback)
}

/// Detect long continuous horizontal ruled lines / form underlines (`>= 32%` of width unbroken
/// run AND thin vertical band `<= 5 px` thick, so dense handwriting rows never false-trigger) and
/// erase ONLY non-crossing rule pixels (preserving crossing pen ascenders and descenders!).
fn suppress_horizontal_rules(dark: &mut [u8], w: usize, h: usize, thresh: u8) -> usize {
    let min_run = (w * 32 / 100).max(140).min(w);
    let mut row_is_rule = vec![false; h];
    for y in 0..h {
        let row = &dark[y * w..(y + 1) * w];
        let mut run = 0usize;
        let mut max_run = 0usize;
        let mut gap = 0usize;
        let mut total_ink = 0usize;
        for &v in row {
            if v >= thresh {
                total_ink += 1;
                run += 1 + gap;
                gap = 0;
                max_run = max_run.max(run);
            } else if run > 0 && gap < 2 {
                gap += 1;
            } else {
                run = 0;
                gap = 0;
            }
        }
        // A real notebook rule or underline is a continuous straight run across at least 32% of
        // the width (unlike text rows which have gaps every few pixels between letters!).
        if max_run >= min_run && total_ink * 100 >= w * 32 {
            row_is_rule[y] = true;
        }
    }

    // Group contiguous ruled rows into thin bands (`<= 5 px` thick).
    let mut bands: Vec<(usize, usize)> = Vec::new();
    let mut y = 0usize;
    while y < h {
        if !row_is_rule[y] {
            y += 1;
            continue;
        }
        let y0 = y;
        while y < h && row_is_rule[y] {
            y += 1;
        }
        let y1 = y - 1;
        if y1 - y0 < 5 {
            bands.push((y0, y1));
        }
    }

    // Erase rule bands while preserving crossing pen strokes (check 2..=5 px above AND below).
    let snap = dark.to_vec();
    for &(y0, y1) in &bands {
        let pad_lo = y0.saturating_sub(1);
        let pad_hi = (y1 + 1).min(h - 1);
        let above_lo = pad_lo.saturating_sub(5);
        let above_hi = pad_lo.saturating_sub(1);
        let below_lo = (pad_hi + 1).min(h - 1);
        let below_hi = (pad_hi + 5).min(h - 1);
        for x in 0..w {
            let mut has_above = false;
            let mut has_below = false;
            let x_lo = x.saturating_sub(1);
            let x_hi = (x + 1).min(w - 1);
            for ay in above_lo..=above_hi {
                if ay < pad_lo {
                    for ax in x_lo..=x_hi {
                        if snap[ay * w + ax] >= thresh {
                            has_above = true;
                        }
                    }
                }
            }
            for by in below_lo..=below_hi {
                if by > pad_hi {
                    for bx in x_lo..=x_hi {
                        if snap[by * w + bx] >= thresh {
                            has_below = true;
                        }
                    }
                }
            }
            let mut touches_above = false;
            let mut touches_below = false;
            if pad_lo > 0 {
                for ax in x_lo..=x_hi {
                    if snap[(pad_lo - 1) * w + ax] >= thresh {
                        touches_above = true;
                    }
                }
            }
            if pad_hi + 1 < h {
                for bx in x_lo..=x_hi {
                    if snap[(pad_hi + 1) * w + bx] >= thresh {
                        touches_below = true;
                    }
                }
            }
            // If pen stroke crosses through the rule (ink both above AND below), keep the junction
            // intact so descenders never fracture. If a letter merely rests immediately on top of
            // the rule (within 1px), keep only the top touching row; otherwise clear the rule cleanly!
            if has_above && has_below {
                continue;
            }
            if touches_above {
                for ry in y0.saturating_add(1)..=pad_hi {
                    dark[ry * w + x] = 0;
                }
                continue;
            }
            if touches_below {
                for ry in pad_lo..y1 {
                    dark[ry * w + x] = 0;
                }
                continue;
            }
            for ry in pad_lo..=pad_hi {
                dark[ry * w + x] = 0;
            }
        }
    }
    bands.len()
}

/// Detect long vertical margin / grid lines (`>= 35%` of page height) and suppress non-crossing
/// pixels while preserving horizontal/cursive strokes that cross the margin line.
fn suppress_vertical_rules(dark: &mut [u8], w: usize, h: usize, thresh: u8) -> usize {
    let min_run = (h * 35 / 100).max(90).min(h);
    let mut col_is_rule = vec![false; w];
    for x in 0..w {
        let mut run = 0usize;
        let mut max_run = 0usize;
        let mut gap = 0usize;
        for y in 0..h {
            if dark[y * w + x] >= thresh {
                run += 1 + gap;
                gap = 0;
                max_run = max_run.max(run);
            } else if run > 0 && gap < 3 {
                gap += 1;
            } else {
                run = 0;
                gap = 0;
            }
        }
        if max_run >= min_run {
            col_is_rule[x] = true;
        }
    }

    let mut bands: Vec<(usize, usize)> = Vec::new();
    let mut x = 0usize;
    while x < w {
        if !col_is_rule[x] {
            x += 1;
            continue;
        }
        let x0 = x;
        while x < w && col_is_rule[x] {
            x += 1;
        }
        let x1 = x - 1;
        if x1 - x0 < 6 {
            bands.push((x0, x1));
        }
    }

    let snap = dark.to_vec();
    for &(x0, x1) in &bands {
        let pad_lo = x0.saturating_sub(1);
        let pad_hi = (x1 + 1).min(w - 1);
        for y in 0..h {
            let left_ink = (pad_lo.saturating_sub(4)..pad_lo).any(|lx| snap[y * w + lx] >= thresh);
            let right_ink = ((pad_hi + 1)..=(pad_hi + 4).min(w - 1)).any(|rx| snap[y * w + rx] >= thresh);
            if left_ink && right_ink {
                continue;
            }
            for rx in pad_lo..=pad_hi {
                dark[y * w + rx] = 0;
            }
        }
    }
    bands.len()
}

/// Measure visual handwriting vs. printed style features on a detected line crop from the original
/// RGB image `orig`.
pub(crate) fn classify_line_style(orig: &Rgb, dark_map: &[u8], crop: &Crop) -> LineStyleMetrics {
    let (lu, lv) = crop.lengths();
    let sw = (lu.round() as usize).clamp(8, 2048);
    let sh = (lv.round() as usize).clamp(8, 256);
    let (ow, oh) = (orig.width(), orig.height());

    let mut ink_r: Vec<u8> = Vec::new();
    let mut ink_g: Vec<u8> = Vec::new();
    let mut ink_b: Vec<u8> = Vec::new();
    let mut bin = vec![false; sw * sh];
    let mut runs: Vec<f32> = Vec::new();

    for y in 0..sh {
        let fv = (y as f32 + 0.5) / sh as f32;
        let mut run = 0usize;
        for x in 0..sw {
            let fu = (x as f32 + 0.5) / sw as f32;
            let (sx, sy) = crop.point(fu, fv);
            let ix = (sx.round() as isize).clamp(0, ow as isize - 1) as usize;
            let iy = (sy.round() as isize).clamp(0, oh as isize - 1) as usize;
            let is_ink = dark_map.get(iy * ow + ix).copied().unwrap_or(0) >= 38;
            bin[y * sw + x] = is_ink;
            if is_ink {
                run += 1;
                if (x + y) % 2 == 0 {
                    let px = orig.pixel(ix, iy);
                    ink_r.push(px[0].round().clamp(0.0, 255.0) as u8);
                    ink_g.push(px[1].round().clamp(0.0, 255.0) as u8);
                    ink_b.push(px[2].round().clamp(0.0, 255.0) as u8);
                }
            } else if run > 0 {
                if run <= (sh / 2).max(12) {
                    runs.push(run as f32);
                }
                run = 0;
            }
        }
        if run > 0 && run <= (sh / 2).max(12) {
            runs.push(run as f32);
        }
    }

    let median_u8 = |v: &mut Vec<u8>, fallback: u8| -> u8 {
        if v.is_empty() {
            return fallback;
        }
        v.sort_unstable();
        v[v.len() / 2]
    };
    let ink_rgb = [median_u8(&mut ink_r, 30), median_u8(&mut ink_g, 35), median_u8(&mut ink_b, 50)];

    // Stroke width mean & coefficient of variation.
    let (stroke_mean, stroke_cv) = if runs.len() >= 4 {
        let mean = runs.iter().sum::<f32>() / runs.len() as f32;
        let var = runs.iter().map(|r| (r - mean).powi(2)).sum::<f32>() / runs.len() as f32;
        (mean.max(1.0), var.sqrt() / mean.max(1.0))
    } else {
        (2.5, 0.35)
    };

    // Baseline jitter: track lowest ink row per narrow horizontal slice (printed text is flat!).
    let slice_w = (sh / 2).clamp(6, 24);
    let mut bottoms: Vec<f32> = Vec::new();
    for sx0 in (0..sw).step_by(slice_w) {
        let sx1 = (sx0 + slice_w).min(sw);
        let mut lowest = None;
        for y in (0..sh).rev() {
            if (sx0..sx1).any(|x| bin[y * sw + x]) {
                lowest = Some(y as f32);
                break;
            }
        }
        if let Some(b) = lowest {
            bottoms.push(b);
        }
    }
    let baseline_jitter = if bottoms.len() >= 4 {
        let mut sorted = bottoms.clone();
        sorted.sort_by(f32::total_cmp);
        let med = sorted[sorted.len() / 2];
        // Ignore deep descenders (`> 0.22 * sh` below median) to measure baseline wobble cleanly.
        let core: Vec<f32> = bottoms.into_iter().filter(|&b| (b - med).abs() <= sh as f32 * 0.22).collect();
        if core.len() >= 3 {
            let mean = core.iter().sum::<f32>() / core.len() as f32;
            let sd = (core.iter().map(|b| (b - mean).powi(2)).sum::<f32>() / core.len() as f32).sqrt();
            sd / sh.max(1) as f32
        } else {
            0.03
        }
    } else {
        0.02
    };

    // Slant estimation via stroke-edge horizontal shift between adjacent rows.
    let mut dx_sum = 0.0f32;
    let mut dx_cnt = 0usize;
    for y in 1..sh.saturating_sub(1) {
        for x in 1..sw.saturating_sub(1) {
            if bin[y * sw + x] && !bin[y * sw + (x - 1)] {
                // Left edge of a stroke: find nearest left edge one row above.
                for shift in -2isize..=2 {
                    let ux = (x as isize + shift).clamp(1, sw as isize - 2) as usize;
                    if bin[(y - 1) * sw + ux] && !bin[(y - 1) * sw + (ux - 1)] {
                        dx_sum += shift as f32;
                        dx_cnt += 1;
                        break;
                    }
                }
            }
        }
    }
    let slant_tan = if dx_cnt >= 16 { (dx_sum / dx_cnt as f32).clamp(-0.8, 0.8) } else { 0.0 };
    let slant_deg = slant_tan.atan().to_degrees();

    // Chromatic ink signal: blue / red / green / purple pen ink strongly indicates handwriting.
    let max_c = ink_rgb[0].max(ink_rgb[1]).max(ink_rgb[2]);
    let min_c = ink_rgb[0].min(ink_rgb[1]).min(ink_rgb[2]);
    let chroma = f32::from(max_c.saturating_sub(min_c)) / 255.0;

    // Combine cues into a calibrated `0.0..=1.0` handwriting score.
    let mut score = 0.12f32;
    if chroma > 0.14 {
        score += (chroma * 1.4).min(0.45);
    }
    if baseline_jitter > 0.028 {
        score += ((baseline_jitter - 0.025) * 6.5).min(0.35);
    }
    if stroke_cv > 0.42 {
        score += ((stroke_cv - 0.40) * 0.9).min(0.28);
    }
    if slant_deg.abs() > 7.5 {
        score += ((slant_deg.abs() - 6.0) / 35.0).min(0.24);
    }
    let handwriting_score = score.clamp(0.0, 1.0);
    let kind = if handwriting_score >= 0.46 { ScriptKind::Handwritten } else { ScriptKind::Printed };

    LineStyleMetrics { kind, handwriting_score, ink_rgb, stroke_width_px: stroke_mean, slant_deg, baseline_jitter }
}

/// Optimal word-level alignment + smart fusion between PP-OCRv6 (exact word boxes + CTC vision)
/// and TrOCR (deep cursive Transformer comprehension).
pub(crate) fn fuse_ppocr_and_trocr(pp_words: &[Word], trocr: &TrOcrLine) -> Vec<Word> {
    if pp_words.is_empty() {
        return Vec::new();
    }
    if trocr.words.is_empty() || trocr.confidence < 0.45 {
        return pp_words.to_vec();
    }

    // Pre-expand obvious 1-to-2 PP-OCRv6 merged words (like "hitor" -> "hit of") when TrOCR
    // splits a word into two consecutive words whose concatenation closely matches PP-OCRv6.
    let expanded_pp = split_merged_pp_words(pp_words, &trocr.words);

    let m = expanded_pp.len();
    let n = trocr.words.len();
    // If word counts are wildly divergent (e.g. TrOCR hallucinated or missed half the line),
    // keep PP-OCRv6 safely and mark low-confidence words for review.
    let ratio = m.max(n) as f32 / m.min(n).max(1) as f32;
    if ratio > 1.75 && m.abs_diff(n) > 3 {
        return pp_words.to_vec();
    }

    // Needleman-Wunsch DP alignment on word tokens (minimizing normalized edit distance).
    let gap_cost = 0.85f32;
    let mut dp = vec![vec![0.0f32; n + 1]; m + 1];
    let mut bt = vec![vec![0u8; n + 1]; m + 1]; // 1 = diag, 2 = up (pp only), 3 = left (trocr only)
    for i in 1..=m {
        dp[i][0] = i as f32 * gap_cost;
        bt[i][0] = 2;
    }
    for j in 1..=n {
        dp[0][j] = j as f32 * gap_cost;
        bt[0][j] = 3;
    }
    for i in 1..=m {
        for j in 1..=n {
            let sub_cost = norm_word_dist(&expanded_pp[i - 1].text, &trocr.words[j - 1].0);
            let d_diag = dp[i - 1][j - 1] + sub_cost;
            let d_up = dp[i - 1][j] + gap_cost;
            let d_left = dp[i][j - 1] + gap_cost;
            if d_diag <= d_up && d_diag <= d_left {
                dp[i][j] = d_diag;
                bt[i][j] = 1;
            } else if d_up <= d_left {
                dp[i][j] = d_up;
                bt[i][j] = 2;
            } else {
                dp[i][j] = d_left;
                bt[i][j] = 3;
            }
        }
    }

    // Backtrack alignment pairs.
    let mut pairs: Vec<(Option<usize>, Option<usize>)> = Vec::new();
    let (mut i, mut j) = (m, n);
    while i > 0 || j > 0 {
        match bt[i][j] {
            1 => {
                pairs.push((Some(i - 1), Some(j - 1)));
                i -= 1;
                j -= 1;
            }
            2 => {
                pairs.push((Some(i - 1), None));
                i -= 1;
            }
            _ => {
                pairs.push((None, Some(j - 1)));
                j -= 1;
            }
        }
    }
    pairs.reverse();

    let mut fused: Vec<Word> = Vec::with_capacity(expanded_pp.len());
    for (pp_idx, tr_idx) in pairs {
        match (pp_idx, tr_idx) {
            (Some(pi), Some(ti)) => {
                let pp = &expanded_pp[pi];
                let (tr_text, tr_conf) = &trocr.words[ti];
                fused.push(fuse_word_pair(pp, tr_text, *tr_conf));
            }
            (Some(pi), None) => {
                // Only PP-OCRv6 saw this word (keep its box and text, slightly lower confidence).
                let mut w = expanded_pp[pi].clone();
                w.confidence = (w.confidence * 0.90).min(0.84);
                fused.push(w);
            }
            (None, Some(_)) => {
                // TrOCR inserted an extra orphan token with no visual box: skip to avoid box drift.
            }
            (None, None) => {}
        }
    }
    fused
}

/// Split a single PP-OCRv6 word whose characters genuinely span two adjacent TrOCR words joined
/// together (e.g. `"hitor"` ↔ `["hit", "of"]`, `"bea"` ↔ `["be", "a"]`), proportionally
/// subdividing its pixel box. Never splits a word that already matches an individual TrOCR word!
fn split_merged_pp_words(pp_words: &[Word], tr_words: &[(String, f32)]) -> Vec<Word> {
    let mut out = Vec::with_capacity(pp_words.len() + 2);
    for pw in pp_words {
        let pw_core = strip_outer_punct(&pw.text);
        let pw_len = pw_core.chars().count();
        let already_single_match = tr_words.iter().any(|(tw, _)| norm_word_dist(pw_core, tw) <= 0.25);
        let mut split_match: Option<(&str, &str)> = None;
        if !already_single_match && pw_len >= 3 && pw_core.chars().all(|c| c.is_alphabetic()) {
            for win in tr_words.windows(2) {
                let a = strip_outer_punct(&win[0].0);
                let b = strip_outer_punct(&win[1].0);
                let (al, bl) = (a.chars().count(), b.chars().count());
                if al == 0 || bl == 0 || pw_len + 1 < al + bl || pw_len > al + bl + 1 {
                    continue;
                }
                let joined = format!("{a}{b}");
                let dist_joined = norm_word_dist(pw_core, &joined);
                let dist_a = norm_word_dist(pw_core, a);
                let dist_b = norm_word_dist(pw_core, b);
                if dist_joined <= 0.25 && dist_a > 0.35 && dist_b > 0.35 && win[0].1 >= 0.72 && win[1].1 >= 0.72 {
                    split_match = Some((&win[0].0, &win[1].0));
                    break;
                }
            }
        }
        if let Some((a, b)) = split_match {
            let total = (a.chars().count() + b.chars().count()).max(1) as f32;
            let frac = a.chars().count() as f32 / total;
            let [x0, y0, x1, y1] = pw.rect;
            let mid = x0 + (x1 - x0) * frac;
            out.push(Word { text: a.to_string(), rect: [x0, y0, mid, y1], confidence: pw.confidence });
            out.push(Word { text: b.to_string(), rect: [mid, y0, x1, y1], confidence: pw.confidence });
        } else {
            out.push(pw.clone());
        }
    }
    out
}

/// Core word-pair decision: combines CTC character fidelity with Transformer cursive knowledge.
fn fuse_word_pair(pp: &Word, tr_text: &str, tr_conf: f32) -> Word {
    let pp_clean = strip_outer_punct(&pp.text);
    let tr_clean = strip_outer_punct(tr_text);

    // 1. Exact agreement (ignoring outer punctuation spacing) -> boost confidence!
    if pp_clean == tr_clean && !pp_clean.is_empty() {
        return Word { text: pp.text.clone(), rect: pp.rect, confidence: pp.confidence.max(tr_conf).max(0.98) };
    }

    // 2. Digits, currency, dates, codes, or ALL-CAPS proper identifiers (e.g. "39", "$3,720.50",
    //    "CHRIS", "EFT", "0412"): CTC visual recognition doesn't hallucinate digits!
    let is_numeric_or_code = pp_clean.chars().any(|c| c.is_ascii_digit() || matches!(c, '$' | '€' | '£' | '#' | '/' | '@'))
        || (pp_clean.chars().count() >= 3 && pp_clean.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()));
    if is_numeric_or_code {
        // Exception: PP-OCRv6 mistook a digit for a letter inside a year (e.g. "19s6" vs "1956")!
        let tr_all_digits = !tr_clean.is_empty() && tr_clean.chars().all(|c| c.is_ascii_digit());
        let pp_mixed_digit_letter = pp_clean.chars().any(|c| c.is_ascii_digit()) && pp_clean.chars().any(|c| c.is_alphabetic());
        if tr_all_digits && pp_mixed_digit_letter && tr_conf >= 0.78 && norm_word_dist(pp_clean, tr_clean) <= 0.35 {
            return Word { text: preserve_outer_punct(&pp.text, tr_clean), rect: pp.rect, confidence: tr_conf.clamp(0.85, 0.96) };
        }
        if pp.confidence >= 0.82 {
            return Word { text: pp.text.clone(), rect: pp.rect, confidence: pp.confidence };
        }
    }

    // 3. Regular alphabetic handwritten word: TrOCR rescues visual cursive confusions when the
    //    words are visually close (`dist <= 0.45`, e.g. `thinu`->`think`, `unown`->`known`,
    //    `Septemoer`->`September`, `accounlant`->`accountant`, `Dovid`->`David`, `dise`->`disc`).
    let dist = norm_word_dist(pp_clean, tr_clean);
    let tr_is_clean_word = !tr_clean.is_empty() && tr_clean.chars().all(|c| c.is_alphabetic() || matches!(c, '\'' | '-' | '’'));
    if dist <= 0.45 && tr_is_clean_word && tr_conf >= 0.72 {
        return Word {
            text: preserve_outer_punct(&pp.text, tr_clean),
            rect: pp.rect,
            confidence: ((pp.confidence + tr_conf) * 0.5).clamp(0.82, 0.96),
        };
    }

    // 4. Case-only difference: keep PP-OCRv6's case if confident, else TrOCR's.
    if pp_clean.eq_ignore_ascii_case(tr_clean) {
        let pick = if tr_conf > pp.confidence { preserve_outer_punct(&pp.text, tr_clean) } else { pp.text.clone() };
        return Word { text: pick, rect: pp.rect, confidence: pp.confidence.max(tr_conf).max(0.95) };
    }

    // 5. Large disagreement (e.g. `Parlophone` vs `Christophe`): pick the more confident reading
    //    and flag as a suspect (`<= 0.74`) for the 2.5× Review UI!
    let (chosen, conf) = if pp.confidence >= tr_conf {
        (pp.text.clone(), pp.confidence.min(0.74))
    } else {
        (preserve_outer_punct(&pp.text, tr_clean), tr_conf.min(0.74))
    };
    Word { text: chosen, rect: pp.rect, confidence: conf }
}

fn strip_outer_punct(s: &str) -> &str {
    s.trim_matches(|c: char| matches!(c, '.' | ',' | '!' | '?' | ':' | ';' | '"' | '\'' | '(' | ')' | '[' | ']' | '“' | '”' | '‘' | '’'))
}

fn preserve_outer_punct(orig: &str, new_core: &str) -> String {
    let core = strip_outer_punct(orig);
    if core.is_empty() {
        return new_core.to_string();
    }
    if let Some(pos) = orig.find(core) {
        let prefix = &orig[..pos];
        let suffix = &orig[pos + core.len()..];
        format!("{prefix}{new_core}{suffix}")
    } else {
        new_core.to_string()
    }
}

fn edit_distance_chars(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

fn norm_word_dist(a: &str, b: &str) -> f32 {
    let ca: Vec<char> = strip_outer_punct(a).to_lowercase().chars().collect();
    let cb: Vec<char> = strip_outer_punct(b).to_lowercase().chars().collect();
    let denom = ca.len().max(cb.len()).max(1) as f32;
    edit_distance_chars(&ca, &cb) as f32 / denom
}

/// Extract a transparent RGBA foreground ink image (`InkLayer`) cleanly separated from paper
/// shadows and ruled lines, preserving the writer's true pen colour and feathered anti-aliasing.
pub fn extract_ink_layer(orig_pixels: &[u8], width: u32, height: u32, suppress_rules: bool) -> Option<InkLayer> {
    let rgb = Rgb::new(orig_pixels, width, height)?;
    let (_, dark, _) = preprocess_handwriting(&rgb, true, suppress_rules);
    let (w, h) = (rgb.width(), rgb.height());
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let d = dark[y * w + x];
            let alpha = if d <= 18 { 0u8 } else { (((f32::from(d) - 18.0) / 145.0).clamp(0.0, 1.0).powf(0.85) * 255.0).round() as u8 };
            let p = (y * w + x) * 4;
            if alpha == 0 {
                rgba[p] = 0;
                rgba[p + 1] = 0;
                rgba[p + 2] = 0;
                rgba[p + 3] = 0;
            } else {
                let px = rgb.pixel(x, y);
                rgba[p] = px[0].round().clamp(0.0, 255.0) as u8;
                rgba[p + 1] = px[1].round().clamp(0.0, 255.0) as u8;
                rgba[p + 2] = px[2].round().clamp(0.0, 255.0) as u8;
                rgba[p + 3] = alpha;
            }
        }
    }
    Some(InkLayer { width, height, rgba })
}

/// Trace foreground ink into smooth closed cubic Bézier vector contours (Moore-Neighbor boundary
/// tracing → Ramer-Douglas-Peucker simplification → Catmull-Rom cubic Bézier smoothing).
pub fn vectorize_ink_paths(orig_pixels: &[u8], width: u32, height: u32, suppress_rules: bool) -> Vec<VectorInkContour> {
    let Some(rgb) = Rgb::new(orig_pixels, width, height) else { return Vec::new() };
    let (_, dark, _) = preprocess_handwriting(&rgb, true, suppress_rules);
    vectorize_from_dark_map(&rgb, &dark)
}

pub(crate) fn vectorize_from_dark_map(rgb: &Rgb, dark: &[u8]) -> Vec<VectorInkContour> {
    use std::collections::HashMap;
    let (w, h) = (rgb.width(), rgb.height());
    if w < 2 || h < 2 {
        return Vec::new();
    }
    let thresh = 42u8;
    const MAX_CONTOURS: usize = 12_000;

    let is_fg =
        |x: isize, y: isize| -> bool { x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h && dark[y as usize * w + x as usize] >= thresh };

    // Half-edge pixel-boundary graph: captures EVERY outer boundary (CW) AND EVERY inner letter
    // hole (`o`, `e`, `a`, `0`, `8`, `9`, `D`, `p`, `q`, `b`, `d` -> CCW) cleanly!
    // Each edge stores `(next_vertex_x, next_vertex_y, fg_pixel_x, fg_pixel_y)`.
    type HalfEdge = (u32, u32, u32, u32);
    let mut adj: HashMap<(u32, u32), Vec<HalfEdge>> = HashMap::new();
    for y in 0..h {
        for x in 0..w {
            if dark[y * w + x] < thresh {
                continue;
            }
            let (ux, uy) = (x as u32, y as u32);
            if !is_fg(x as isize, y as isize - 1) {
                adj.entry((ux, uy)).or_default().push((ux + 1, uy, ux, uy));
            }
            if !is_fg(x as isize + 1, y as isize) {
                adj.entry((ux + 1, uy)).or_default().push((ux + 1, uy + 1, ux, uy));
            }
            if !is_fg(x as isize, y as isize + 1) {
                adj.entry((ux + 1, uy + 1)).or_default().push((ux, uy + 1, ux, uy));
            }
            if !is_fg(x as isize - 1, y as isize) {
                adj.entry((ux, uy + 1)).or_default().push((ux, uy, ux, uy));
            }
        }
    }

    let mut contours = Vec::new();
    let mut areas: Vec<f32> = Vec::new();
    let mut bboxes: Vec<[f32; 4]> = Vec::new();
    let starts: Vec<(u32, u32)> = adj.keys().copied().collect();
    for start in starts {
        loop {
            if contours.len() >= MAX_CONTOURS {
                break;
            }
            let Some((nx, ny, fx0, fy0)) = adj.get_mut(&start).and_then(Vec::pop) else {
                break;
            };
            let mut verts = vec![start, (nx, ny)];
            let mut r_sum = 0u64;
            let mut g_sum = 0u64;
            let mut b_sum = 0u64;
            let mut samples = 0u64;
            let mut add_px = |px: u32, py: u32| {
                let c = rgb.pixel(px as usize, py as usize);
                r_sum += c[0].round().clamp(0.0, 255.0) as u64;
                g_sum += c[1].round().clamp(0.0, 255.0) as u64;
                b_sum += c[2].round().clamp(0.0, 255.0) as u64;
                samples += 1;
            };
            add_px(fx0, fy0);

            let mut prev = start;
            let mut cur = (nx, ny);
            for _ in 0..16_384 {
                if cur == start {
                    break;
                }
                let Some(cands) = adj.get_mut(&cur) else { break };
                if cands.is_empty() {
                    break;
                }
                let pick = if cands.len() == 1 {
                    0
                } else {
                    let dx = cur.0 as i64 - prev.0 as i64;
                    let dy = cur.1 as i64 - prev.1 as i64;
                    let want = (-dy, dx);
                    cands.iter().position(|&(vx, vy, _, _)| (vx as i64 - cur.0 as i64, vy as i64 - cur.1 as i64) == want).unwrap_or(0)
                };
                let (vx, vy, fx, fy) = cands.remove(pick);
                add_px(fx, fy);
                prev = cur;
                cur = (vx, vy);
                verts.push(cur);
            }
            if verts.len() < 5 || verts.last() != Some(&start) {
                continue;
            }
            verts.pop();
            let m = verts.len();
            // Signed shoelace area in y-down image coordinates: > 0 is outer CW loop, < 0 is inner hole CCW loop.
            let mut signed_area2 = 0.0f32;
            let mut bb = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
            for i in 0..m {
                let a = verts[i];
                let b = verts[(i + 1) % m];
                let (ax, ay) = (a.0 as f32, a.1 as f32);
                let (bx, by) = (b.0 as f32, b.1 as f32);
                signed_area2 += ax * by - bx * ay;
                bb[0] = bb[0].min(ax);
                bb[1] = bb[1].min(ay);
                bb[2] = bb[2].max(ax);
                bb[3] = bb[3].max(ay);
            }
            // Midpoint-smooth pixel boundary corners once for clean organic curves.
            let smoothed: Vec<[f32; 2]> = (0..m)
                .map(|i| {
                    let a = verts[i];
                    let b = verts[(i + 1) % m];
                    [(a.0 as f32 + b.0 as f32) * 0.5, (a.1 as f32 + b.1 as f32) * 0.5]
                })
                .collect();
            let simplified = rdp_simplify(&smoothed, 0.55);
            if simplified.len() < 3 {
                continue;
            }
            let segments = catmull_rom_closed_cubics(&simplified);
            let n = samples.max(1);
            areas.push(signed_area2);
            bboxes.push(bb);
            contours.push(VectorInkContour { start: simplified[0], segments, ink_rgb: [(r_sum / n) as u8, (g_sum / n) as u8, (b_sum / n) as u8] });
        }
        if contours.len() >= MAX_CONTOURS {
            break;
        }
    }
    // Snap every inner hole contour's `ink_rgb` to its smallest enclosing outer contour's exact
    // `ink_rgb` so outer + hole loops ALWAYS share the same PDF `f*` even-odd compound path!
    for i in 0..contours.len() {
        if areas[i] >= 0.0 {
            continue;
        }
        let pt = contours[i].start;
        let mut best_parent: Option<(usize, f32)> = None;
        for j in 0..contours.len() {
            if areas[j] <= 0.0 {
                continue;
            }
            let bb = bboxes[j];
            if pt[0] >= bb[0] && pt[0] <= bb[2] && pt[1] >= bb[1] && pt[1] <= bb[3] {
                let area = (bb[2] - bb[0]) * (bb[3] - bb[1]);
                if best_parent.is_none_or(|(_, ba)| area < ba) {
                    best_parent = Some((j, area));
                }
            }
        }
        if let Some((parent_idx, _)) = best_parent {
            contours[i].ink_rgb = contours[parent_idx].ink_rgb;
        }
    }
    contours
}

/// Ramer-Douglas-Peucker polyline simplification.
fn rdp_simplify(pts: &[[f32; 2]], eps: f32) -> Vec<[f32; 2]> {
    if pts.len() <= 3 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack = vec![(0usize, pts.len() - 1)];
    while let Some((a, b)) = stack.pop() {
        if b <= a + 1 {
            continue;
        }
        let pa = pts[a];
        let pb = pts[b];
        let mut best_i = a;
        let mut best_d = 0.0f32;
        for (i, &p) in pts.iter().enumerate().take(b).skip(a + 1) {
            let d = point_seg_dist(p, pa, pb);
            if d > best_d {
                best_d = d;
                best_i = i;
            }
        }
        if best_d > eps {
            keep[best_i] = true;
            stack.push((a, best_i));
            stack.push((best_i, b));
        }
    }
    pts.iter().zip(keep).filter_map(|(&p, k)| k.then_some(p)).collect()
}

fn point_seg_dist(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let l2 = dx * dx + dy * dy;
    if l2 <= 1e-6 {
        return (p[0] - a[0]).hypot(p[1] - a[1]);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0);
    (p[0] - (a[0] + t * dx)).hypot(p[1] - (a[1] + t * dy))
}

/// Fit smooth closed cubic Bézier segments through simplified boundary points via Catmull-Rom
/// tangents (`tension = 1/6`).
fn catmull_rom_closed_cubics(pts: &[[f32; 2]]) -> Vec<CubicSegment> {
    let n = pts.len();
    let mut segs = Vec::with_capacity(n);
    for i in 0..n {
        let p0 = pts[(i + n - 1) % n];
        let p1 = pts[i];
        let p2 = pts[(i + 1) % n];
        let p3 = pts[(i + 2) % n];
        let c1 = [p1[0] + (p2[0] - p0[0]) / 6.0, p1[1] + (p2[1] - p0[1]) / 6.0];
        let c2 = [p2[0] - (p3[0] - p1[0]) / 6.0, p2[1] - (p3[1] - p1[1]) / 6.0];
        segs.push(CubicSegment { c1, c2, to: p2 });
    }
    segs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_fusion_rescues_cursive_words_and_preserves_numbers() {
        let pp = vec![
            Word { text: "CHRIS".into(), rect: [0.0, 0.0, 60.0, 20.0], confidence: 0.99 },
            Word { text: "39,".into(), rect: [70.0, 0.0, 100.0, 20.0], confidence: 0.98 },
            Word { text: "thinu".into(), rect: [110.0, 0.0, 170.0, 20.0], confidence: 0.94 },
            Word { text: "Septemoer".into(), rect: [180.0, 0.0, 280.0, 20.0], confidence: 0.92 },
            Word { text: "hitor".into(), rect: [290.0, 0.0, 350.0, 20.0], confidence: 0.91 },
            Word { text: "19s6.".into(), rect: [360.0, 0.0, 410.0, 20.0], confidence: 0.90 },
        ];
        let trocr = TrOcrLine {
            text: "CHRISTY 59, think September hit of 1956.".into(),
            words: vec![
                ("CHRISTY".into(), 0.80),
                ("59,".into(), 0.85),
                ("think".into(), 0.98),
                ("September".into(), 0.96),
                ("hit".into(), 0.95),
                ("of".into(), 0.96),
                ("1956.".into(), 0.95),
            ],
            confidence: 0.92,
        };
        let fused = fuse_ppocr_and_trocr(&pp, &trocr);
        let texts: Vec<&str> = fused.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, vec!["CHRIS", "39,", "think", "September", "hit", "of", "1956."]);
    }

    #[test]
    fn chromatic_preprocess_suppresses_rules_and_keeps_crossing_strokes() {
        let (w, h) = (240usize, 80usize);
        let mut rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let p = (y * w + x) * 3;
                // Yellow legal pad background
                rgb[p] = 248;
                rgb[p + 1] = 240;
                rgb[p + 2] = 190;
                // Horizontal teal ruled line at y = 50..=51
                if y == 50 || y == 51 {
                    rgb[p] = 75;
                    rgb[p + 1] = 135;
                    rgb[p + 2] = 185;
                }
                // Vertical blue ballpoint stem crossing the rule at x = 100..=103, y = 25..=65
                if (100..=103).contains(&x) && (25..=65).contains(&y) {
                    rgb[p] = 35;
                    rgb[p + 1] = 60;
                    rgb[p + 2] = 165;
                }
            }
        }
        let img = Rgb::new(&rgb, w as u32, h as u32).expect("rgb");
        let (_clean, dark, suppressed) = preprocess_handwriting(&img, true, true);
        assert_eq!(suppressed, 1, "should suppress 1 horizontal ruled line");
        // Pure rule pixel far from ink should be erased (dark == 0)
        assert_eq!(dark[50 * w + 30], 0);
        // Crossing ink junction at (101, 50) MUST be preserved!
        assert!(dark[50 * w + 101] > 50, "crossing descender lost: {}", dark[50 * w + 101]);
    }
}
