//! Perfected Style-Matched In-Place Handwriting Editing.
//!
//! Enables editing handwritten words, lines, and form entries directly on scanned/handwritten
//! PDFs while preserving paper grain, lighting gradients, and notebook ruled lines / form
//! underlines:
//!
//! 1. **Style Analysis** ([`analyze_handwriting_region`]): measures exact pen ink RGB & grain,
//!    paper colour & noise, stroke thickness, slant angle, baseline slope, x-height, optical
//!    scanner blur `σ`, and auto-correlates the best-matching OFL-1.1 handwriting face.
//! 2. **Same-Page Writer Glyph Harvesting** ([`WriterGlyphBank`]): extracts clean character
//!    allographs from untouched words on the SAME page so replacement text reuses the writer's
//!    actual letterforms (cycling variants + subtle organic micro-warp so repeated letters never
//!    look stamped).
//! 3. **Humanized Handwriting Synthesis**: renders missing characters (or user-selected presets)
//!    from 7 open OFL-1.1 handwriting faces (`Caveat`, `Kalam`, `Patrick Hand`,
//!    `Architects Daughter`, `Indie Flower`, `Shadows Into Light Two`, `Dancing Script`) with
//!    exact measured slant, 8× morphological stroke-weight matching, sinusoidal wrist-wave
//!    baseline flow, micro-rotation/scale/kerning variation, natural pen-pressure shading,
//!    optical blur `σ`, and realistic ink-over-paper-and-rule compositing.
//! 4. **Ruled-Line & Grid-Preserving Inpainting**: erases original ink cleanly while preserving
//!    and seamlessly reconstructing horizontal notebook rules, form underlines, and vertical
//!    margins underneath.

use std::collections::HashMap;

use pdfcraft_content::Matrix;
use pdfcraft_cos::{Dict, Document, Object};
use pdfcraft_fonts::faces::{self, Face, GlyphPath};

use crate::EditError;
use crate::scan::ink::{self, InkLook, Placed};
use crate::scan::inpaint::{self, DetectedRule, PaperPlane};
use crate::scan::look::{InkMask, Rng};
use crate::scan::placed::{self, ShownImage};
use crate::scan::raster::Raster;
use crate::text::TextLine;

/// How replacement text should be rendered when editing a handwritten region.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum HandwritingEditMode {
    /// Automatically match the writer's handwriting: harvests same-page writer allographs where
    /// available and fills remaining characters with the closest shape-matched OFL handwriting
    /// face, preserving exact pen colour, stroke width, slant, blur, and organic flow.
    #[default]
    MatchWriter,
    /// Use a specific OFL-1.1 handwriting face (e.g. `"Caveat"`, `"Kalam"`, `"Patrick Hand"`,
    /// `"Architects Daughter"`, `"Indie Flower"`, `"Shadows Into Light Two"`, `"Dancing Script"`),
    /// still automatically matching the page's pen ink colour, stroke weight, slant, and grain.
    StylePreset(String),
    /// 1-click **Convert Handwriting to Clean Typed Text**: cleanly erases the handwritten ink
    /// (preserving paper & ruled lines) and sets crisp typed text in its place.
    ConvertToTyped {
        /// Optional base font family name (defaults to clean sans `"Arial"` / `"Arimo"`).
        family: Option<String>,
    },
}

/// Measured handwriting visual properties inside a page region.
#[derive(Clone, Debug, PartialEq)]
pub struct HandwritingStyle {
    pub ink_rgb: [u8; 3],
    pub ink_sd: [f32; 3],
    pub paper_rgb: [u8; 3],
    pub noise: f32,
    pub stroke_px: f64,
    pub slant: f64,
    pub slant_deg: f64,
    pub x_height_px: f64,
    pub cap_height_px: f64,
    pub baseline_y_px: f64,
    pub blur_sigma: f64,
    pub matched_face: String,
    pub rules_detected: usize,
}

/// Result returned after editing a handwritten region on a page.
#[derive(Clone, Debug, PartialEq)]
pub struct HandwritingEditResult {
    pub page: usize,
    pub style: HandwritingStyle,
    pub face_used: String,
    pub harvested_glyphs_used: usize,
    pub synthesized_glyphs_used: usize,
    pub rules_preserved: usize,
    pub erased_pixels: usize,
    pub painted_pixels: usize,
}

/// One normalized character bitmap harvested from the same writer's untouched handwriting.
#[derive(Clone, Debug)]
struct HarvestedGlyph {
    w: usize,
    h: usize,
    /// Ink opacity mask in `0.0..=1.0`, row-major (`w * h`).
    alpha: Vec<f32>,
    /// Distance from top of glyph bitmap to the line's baseline, as a fraction of line `cap_h`.
    baseline_y: f32,
    /// Scale reference (line cap height in pixels when harvested).
    ref_cap_h: f32,
}

/// Allograph bank of the writer's own letterforms harvested from untouched regions on the page.
#[derive(Default)]
struct WriterGlyphBank {
    variants: HashMap<char, Vec<HarvestedGlyph>>,
}

impl WriterGlyphBank {
    /// Harvest isolated character bitmaps from high-confidence words on the same page that lie
    /// outside `exclude_px` (`[x0, y0, x1, y1]`).
    fn harvest_from_page(r: &Raster, scan: &ShownImage, lines: &[TextLine], exclude_px: [usize; 4], bg_lum: f32, erase_dev: f32) -> Self {
        let mut bank = Self::default();
        let Some(inv) = Matrix(scan.matrix).invert() else { return bank };
        let to_px = |p: [f64; 2]| {
            let (u, v) = inv.apply(p[0], p[1]);
            [u * r.w as f64, (1.0 - v) * r.h as f64]
        };

        for line in lines {
            for word in &line.words {
                let text = word.text.trim();
                let chars: Vec<char> = text.chars().collect();
                if chars.is_empty() || chars.len() > 16 {
                    continue;
                }
                let bl = to_px(word.quad[0]);
                let br = to_px(word.quad[1]);
                let tl = to_px(word.quad[2]);
                let x0 = (bl[0].min(br[0]).min(tl[0]).floor().max(0.0) as usize).min(r.w.saturating_sub(1));
                let x1 = (bl[0].max(br[0]).max(tl[0]).ceil().max(0.0) as usize).min(r.w.saturating_sub(1));
                let y0 = (bl[1].min(br[1]).min(tl[1]).floor().max(0.0) as usize).min(r.h.saturating_sub(1));
                let y1 = (bl[1].max(br[1]).max(tl[1]).ceil().max(0.0) as usize).min(r.h.saturating_sub(1));
                if x1 <= x0 + 4 || y1 <= y0 + 6 {
                    continue;
                }
                // Skip anything overlapping the target edit region.
                let overlaps = x0 <= exclude_px[2] && x1 >= exclude_px[0] && y0 <= exclude_px[3] && y1 >= exclude_px[1];
                if overlaps {
                    continue;
                }
                // Compute vertical ink projection inside `[x0..=x1, y0..=y1]` to find cleanly
                // separated characters (non-ligated letters & digits).
                let bw = x1 - x0 + 1;
                let bh = y1 - y0 + 1;
                let mut col_ink = vec![0usize; bw];
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        if (bg_lum - r.lum(y * r.w + x)).max(0.0) > erase_dev {
                            col_ink[x - x0] += 1;
                        }
                    }
                }
                let mut segs: Vec<(usize, usize)> = Vec::new();
                let mut i = 0usize;
                while i < bw {
                    if col_ink[i] == 0 {
                        i += 1;
                        continue;
                    }
                    let s0 = i;
                    while i < bw && col_ink[i] > 0 {
                        i += 1;
                    }
                    let s1 = i - 1;
                    if s1 > s0 {
                        segs.push((x0 + s0, x0 + s1));
                    }
                }
                // Only harvest when the number of separated ink components matches the character
                // count exactly — guarantees clean 1-to-1 character alignment with zero guessing!
                if segs.len() != chars.len() {
                    continue;
                }
                let ref_cap_h = (bh as f32 * 0.72).max(8.0);
                let baseline_px = (bl[1] + br[1]) * 0.5;
                for (&ch, (gx0, gx1)) in chars.iter().zip(segs) {
                    if ch.is_whitespace() {
                        continue;
                    }
                    let slot = bank.variants.entry(ch).or_default();
                    if slot.len() >= 3 {
                        continue;
                    }
                    // Trim vertical bounds tightly to ink.
                    let (mut ty0, mut ty1) = (y1, y0);
                    for y in y0..=y1 {
                        for x in gx0..=gx1 {
                            if (bg_lum - r.lum(y * r.w + x)).max(0.0) > erase_dev * 0.65 {
                                ty0 = ty0.min(y);
                                ty1 = ty1.max(y);
                            }
                        }
                    }
                    if ty1 <= ty0 + 2 {
                        continue;
                    }
                    let gw = gx1 - gx0 + 1;
                    let gh = ty1 - ty0 + 1;
                    if gw > 180 || gh > 180 {
                        continue;
                    }
                    let mut alpha = vec![0.0f32; gw * gh];
                    let mut max_drop = 1.0f32;
                    for y in ty0..=ty1 {
                        for x in gx0..=gx1 {
                            let drop = (bg_lum - r.lum(y * r.w + x)).max(0.0);
                            max_drop = max_drop.max(drop);
                            alpha[(y - ty0) * gw + (x - gx0)] = drop;
                        }
                    }
                    if max_drop < erase_dev {
                        continue;
                    }
                    for a in &mut alpha {
                        *a = ((*a - erase_dev * 0.25) / (max_drop - erase_dev * 0.25).max(8.0)).clamp(0.0, 1.0);
                    }
                    slot.push(HarvestedGlyph {
                        w: gw,
                        h: gh,
                        alpha,
                        baseline_y: (baseline_px as f32 - ty0 as f32).clamp(0.0, gh as f32 * 1.4),
                        ref_cap_h,
                    });
                }
            }
        }
        bank
    }

    fn pick(&self, ch: char, variant_idx: usize) -> Option<&HarvestedGlyph> {
        let list = self.variants.get(&ch)?;
        if list.is_empty() {
            return None;
        }
        list.get(variant_idx % list.len())
    }
}

/// Pixel bounding box of a user-space rectangle `[x0, y0, x1, y1]` inside `image`.
fn rect_to_px_bounds(image: &ShownImage, r: &Raster, rect: [f64; 4]) -> Result<[usize; 4], EditError> {
    let inv = Matrix(image.matrix).invert().ok_or_else(|| EditError::Invalid("the page image has zero area".into()))?;
    let corners = [[rect[0], rect[1]], [rect[2], rect[1]], [rect[0], rect[3]], [rect[2], rect[3]]].map(|[x, y]| {
        let (u, v) = inv.apply(x, y);
        [u * r.w as f64, (1.0 - v) * r.h as f64]
    });
    let lo_x = corners.iter().map(|c| c[0]).fold(f64::INFINITY, f64::min);
    let hi_x = corners.iter().map(|c| c[0]).fold(f64::NEG_INFINITY, f64::max);
    let lo_y = corners.iter().map(|c| c[1]).fold(f64::INFINITY, f64::min);
    let hi_y = corners.iter().map(|c| c[1]).fold(f64::NEG_INFINITY, f64::max);
    if !lo_x.is_finite() || !hi_x.is_finite() || !lo_y.is_finite() || !hi_y.is_finite() {
        return Err(EditError::Invalid("invalid handwriting edit rectangle".into()));
    }
    let x0 = (lo_x.floor().max(0.0) as usize).min(r.w.saturating_sub(1));
    let y0 = (lo_y.floor().max(0.0) as usize).min(r.h.saturating_sub(1));
    let x1 = (hi_x.ceil().max(0.0) as usize).min(r.w.saturating_sub(1));
    let y1 = (hi_y.ceil().max(0.0) as usize).min(r.h.saturating_sub(1));
    if x1 <= x0 + 2 || y1 <= y0 + 2 {
        return Err(EditError::Invalid("the selected handwriting region is too small".into()));
    }
    Ok([x0, y0, x1, y1])
}

/// Find the topmost page raster image under `rect` and decode it.
pub(crate) fn load_page_scan(doc: &Document, page: usize, rect: [f64; 4]) -> Result<(ShownImage, Dict, Raster), EditError> {
    let cx = (rect[0] + rect[2]) * 0.5;
    let cy = (rect[1] + rect[3]) * 0.5;
    let images = placed::shown_images(doc, page)?;
    let image = images
        .into_iter()
        .rev()
        .find(|i| i.width > 1 && i.height > 1 && (i.rect[0]..=i.rect[2]).contains(&cx) && (i.rect[1]..=i.rect[3]).contains(&cy))
        .ok_or_else(|| EditError::Invalid("no scanned or image layer found under the selected handwriting region".into()))?;
    let obj = doc.get(image.object);
    let Object::Stream(s) = &*obj else {
        return Err(EditError::Invalid("the page image object is not a stream".into()));
    };
    let raster = Raster::load(doc, s)?;
    Ok((image, s.dict.clone(), raster))
}

/// Measure handwriting style (pen ink RGB & grain, paper colour & noise, stroke thickness, slant,
/// x-height/cap-height, baseline, optical blur `σ`, detected rules, and best-matching OFL face)
/// on `page` inside user-space `rect`.
pub fn analyze_handwriting_region(doc: &Document, page: usize, rect: [f64; 4]) -> Result<HandwritingStyle, EditError> {
    let (image, _dict, raster) = load_page_scan(doc, page, rect)?;
    let px_box = rect_to_px_bounds(&image, &raster, rect)?;
    let (style, _rules, _plane, _grain) = measure_region_internal(&raster, px_box);
    Ok(style)
}

/// Fit a 2-pass outlier-resistant [`PaperPlane`], noise estimate, and paper-grain samples around
/// `[x0..=x1, y0..=y1]`.
pub(crate) fn fit_local_paper(r: &Raster, [x0, y0, x1, y1]: [usize; 4]) -> (PaperPlane, Vec<u8>, f32, Vec<Vec<f32>>) {
    let n = r.n;
    let rx0 = x0.saturating_sub(18);
    let ry0 = y0.saturating_sub(18);
    let rx1 = (x1 + 18).min(r.w.saturating_sub(1));
    let ry1 = (y1 + 18).min(r.h.saturating_sub(1));
    let mut ring: Vec<(f32, usize, usize)> = Vec::new();
    for y in ry0..=ry1 {
        for x in rx0..=rx1 {
            if x >= x0 && x <= x1 && y >= y0 && y <= y1 {
                continue;
            }
            ring.push((r.lum(y * r.w + x), x, y));
        }
    }
    if ring.len() < 16 {
        for y in y0..=y1 {
            for x in x0..=x1 {
                ring.push((r.lum(y * r.w + x), x, y));
            }
        }
    }
    ring.sort_by(|a, b| a.0.total_cmp(&b.0));
    let bright = &ring[ring.len() / 2..];
    let mut fallback = vec![245u8; n];
    for (c, slot) in fallback.iter_mut().enumerate().take(n) {
        let mut vals: Vec<u8> = bright.iter().filter_map(|&(_, x, y)| r.data.get((y * r.w + x) * n + c).copied()).collect();
        vals.sort_unstable();
        *slot = vals.get(vals.len() / 2).copied().unwrap_or(245);
    }
    // Pass 1: fit initial plane to brightest half (excludes dark ink and dark ruled lines).
    let pass1_pts: Vec<(usize, usize)> = bright.iter().map(|&(_, x, y)| (x, y)).collect();
    let plane1 = PaperPlane::fit(r, &pass1_pts, &fallback);
    // Measure residuals of all ring pixels against `plane1`, keeping inliers (pure paper across
    // BOTH bright and shadowed sides of the gradient!).
    let mut res_all: Vec<(f32, usize, usize)> = ring
        .iter()
        .map(|&(_, x, y)| {
            let p = (y * r.w + x) * n;
            let mut max_d = 0.0f32;
            if let Some(px) = r.data.get(p..p + n) {
                for (c, &v) in px.iter().enumerate() {
                    max_d = max_d.max((f32::from(v) - plane1.channel_at(x, y, c)).abs());
                }
            }
            (max_d, x, y)
        })
        .collect();
    res_all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let med_res = res_all.get(res_all.len() / 2).map_or(2.0, |v| v.0);
    let inlier_cut = (med_res * 2.8).clamp(8.0, 22.0);
    let pass2_pts: Vec<(usize, usize)> = res_all.iter().filter(|v| v.0 <= inlier_cut).map(|&(_, x, y)| (x, y)).collect();
    let plane = if pass2_pts.len() >= 12 { PaperPlane::fit(r, &pass2_pts, &fallback) } else { plane1 };

    let mut devs: Vec<f32> = pass2_pts.iter().map(|&(x, y)| (r.lum(y * r.w + x) - plane.lum_at(x, y)).abs()).collect();
    devs.sort_by(f32::total_cmp);
    let noise = (devs.get(devs.len() / 2).copied().unwrap_or(1.2) * 1.4826).clamp(1.0, 12.0);

    let mut grain: Vec<Vec<f32>> = Vec::new();
    let step = (pass2_pts.len() / 256).max(1);
    for &(x, y) in pass2_pts.iter().step_by(step).take(256) {
        let p = (y * r.w + x) * n;
        if let Some(px) = r.data.get(p..p + n) {
            let diff: Vec<f32> = px.iter().enumerate().map(|(c, &a)| f32::from(a) - plane.channel_at(x, y, c)).collect();
            if diff.iter().all(|d| d.abs() <= 3.0 * noise + 2.0) {
                grain.push(diff);
            }
        }
    }
    let cx = (x0 + x1) / 2;
    let cy = (y0 + y1) / 2;
    let center_raw: Vec<u8> = (0..n).map(|c| plane.channel_at(cx, cy, c).round().clamp(0.0, 255.0) as u8).collect();
    (plane, center_raw, noise, grain)
}

fn measure_region_internal(r: &Raster, [x0, y0, x1, y1]: [usize; 4]) -> (HandwritingStyle, Vec<DetectedRule>, PaperPlane, Vec<Vec<f32>>) {
    let n = r.n;
    // 1. Fit planar local paper lighting model + fine noise + paper grain residuals.
    let (plane, center_raw, noise, grain) = fit_local_paper(r, [x0, y0, x1, y1]);
    let paper_rgb = raw_to_rgb(&center_raw, &r.model);

    // 2. Detect structural ruled lines crossing `[x0..=x1, y0..=y1]` so we don't confuse rule
    //    pixels (core OR anti-aliased fringes) with pen ink!
    let rules = inpaint::detect_rules(r, x0, y0, x1, y1, noise);
    let rule_tol = (4.5 * noise).clamp(24.0, 34.0);

    // 3. Separate ink pixels inside `[x0..=x1, y0..=y1]` using chromatic + luminance distance from `plane`.
    let bw = x1 - x0 + 1;
    let bh = y1 - y0 + 1;
    let ink_thresh = (4.0 * noise).max(18.0);
    let mut ink_mask = vec![false; bw * bh];
    let mut ink_pixels: Vec<(f32, usize, usize)> = Vec::new();
    for y in y0..=y1 {
        for x in x0..=x1 {
            if rules.iter().any(|rule| rule.is_pure_rule_pixel(r, x, y, rule_tol)) {
                continue;
            }
            let p = y * r.w + x;
            let ldrop = (plane.lum_at(x, y) - r.lum(p)).max(0.0);
            let mut cdrop = ldrop;
            if let Some(px) = r.data.get(p * n..p * n + n) {
                let mut sum = 0.0f32;
                for (c, &v) in px.iter().enumerate().take(n) {
                    let d = plane.channel_at(x, y, c) - f32::from(v);
                    sum += d * d;
                }
                cdrop = ldrop.max((sum / n.max(1) as f32).sqrt());
            }
            if cdrop > ink_thresh {
                ink_mask[(y - y0) * bw + (x - x0)] = true;
                ink_pixels.push((cdrop, x, y));
            }
        }
    }

    // Core ink pixels (darkest 35% of ink) define true pen RGB & texture spread (avoids AA fringe).
    ink_pixels.sort_by(|a, b| b.0.total_cmp(&a.0));
    let core_len = (ink_pixels.len() * 35 / 100).max(1).min(ink_pixels.len());
    let core_ink = &ink_pixels[..core_len];

    let mut ink_raw = vec![25u8; n];
    let mut ink_sd_raw = vec![4.0f32; n];
    if !core_ink.is_empty() {
        for c in 0..n {
            let mut vals: Vec<u8> = core_ink.iter().filter_map(|&(_, x, y)| r.data.get((y * r.w + x) * n + c).copied()).collect();
            vals.sort_unstable();
            let med = vals.get(vals.len() / 2).copied().unwrap_or(25);
            ink_raw[c] = med;
            let mut dvals: Vec<f32> = vals.iter().map(|&v| (f32::from(v) - f32::from(med)).abs()).collect();
            dvals.sort_by(f32::total_cmp);
            ink_sd_raw[c] = (dvals.get(dvals.len() / 2).copied().unwrap_or(2.5) * 1.4826).clamp(1.0, 14.0);
        }
    }
    let ink_rgb = raw_to_rgb(&ink_raw, &r.model);
    let ink_sd = [
        ink_sd_raw.first().copied().unwrap_or(2.5),
        ink_sd_raw.get(1).copied().unwrap_or(ink_sd_raw[0]),
        ink_sd_raw.get(2).copied().unwrap_or(ink_sd_raw[0]),
    ];

    // 4. True pen nib stroke thickness via cross-section `min(h_run, v_run)` at ink pixels
    //    (prevents horizontal crossbars & slanted diagonals from inflating nib width!).
    let mut h_runs = vec![0usize; bw * bh];
    for y in 0..bh {
        let mut x = 0usize;
        while x < bw {
            if !ink_mask[y * bw + x] {
                x += 1;
                continue;
            }
            let s = x;
            while x < bw && ink_mask[y * bw + x] {
                x += 1;
            }
            let len = x - s;
            for k in s..x {
                h_runs[y * bw + k] = len;
            }
        }
    }
    let mut cross_widths: Vec<f64> = Vec::new();
    for x in 0..bw {
        let mut y = 0usize;
        while y < bh {
            if !ink_mask[y * bw + x] {
                y += 1;
                continue;
            }
            let s = y;
            while y < bh && ink_mask[y * bw + x] {
                y += 1;
            }
            let vlen = y - s;
            for k in s..y {
                let w_min = h_runs[k * bw + x].min(vlen);
                if w_min >= 1 && w_min <= (bh / 3).max(12) {
                    cross_widths.push(w_min as f64);
                }
            }
        }
    }
    cross_widths.sort_by(f64::total_cmp);
    // 45th percentile of `min(h_run, v_run)` tracks true ballpoint/gel nib diameter closely.
    let stroke_px = cross_widths.get((cross_widths.len() * 45) / 100).copied().unwrap_or((bh as f64 * 0.06).clamp(1.5, 4.0)).clamp(1.1, 10.0);

    // 5. Slant tangent via left-edge step displacement.
    let mut dx_sum = 0.0f64;
    let mut dx_cnt = 0usize;
    for y in 1..bh.saturating_sub(1) {
        for x in 1..bw.saturating_sub(1) {
            if ink_mask[y * bw + x] && !ink_mask[y * bw + (x - 1)] {
                for shift in -2isize..=2 {
                    let ux = (x as isize + shift).clamp(1, bw as isize - 2) as usize;
                    if ink_mask[(y - 1) * bw + ux] && !ink_mask[(y - 1) * bw + (ux - 1)] {
                        dx_sum += shift as f64;
                        dx_cnt += 1;
                        break;
                    }
                }
            }
        }
    }
    let slant = if dx_cnt >= 12 { (dx_sum / dx_cnt as f64).clamp(-0.45, 0.45) } else { 0.10 };
    let slant_deg = slant.atan().to_degrees();

    // 6. Accurate baseline, cap height, and x-height from non-rule ink columns.
    let mut row_counts = vec![0usize; bh];
    for y in 0..bh {
        row_counts[y] = (0..bw).filter(|&x| ink_mask[y * bw + x]).count();
    }
    let max_row = row_counts.iter().copied().max().unwrap_or(1).max(1);
    let active_rows: Vec<usize> = row_counts.iter().enumerate().filter(|&(_, &c)| c * 10 >= max_row).map(|(y, _)| y).collect();
    let top_row = active_rows.first().copied().unwrap_or(bh / 6);
    let bot_row = active_rows.last().copied().unwrap_or(bh * 5 / 6);

    // Collect bottommost ink y in each ink-bearing column; the 60th percentile tracks the true
    // writing baseline accurately even when a comma, `$`, `g`, or `p` drops below the baseline!
    let mut col_bottoms: Vec<usize> = Vec::new();
    for x in 0..bw {
        if let Some(by) = (0..bh).rev().find(|&y| ink_mask[y * bw + x]) {
            col_bottoms.push(by);
        }
    }
    col_bottoms.sort_unstable();
    let base_row =
        col_bottoms.get((col_bottoms.len() * 65) / 100).copied().unwrap_or_else(|| bot_row.saturating_sub((bot_row.saturating_sub(top_row)) / 6));

    let dense_rows: Vec<usize> = row_counts.iter().enumerate().filter(|&(_, &c)| c * 100 >= max_row * 35).map(|(y, _)| y).collect();
    let x_top_row = dense_rows.first().copied().unwrap_or(top_row + (base_row.saturating_sub(top_row)) / 3);
    let baseline_y_px = y0 as f64 + base_row as f64;
    let cap_height_px = (base_row.saturating_sub(top_row) as f64).max(bh as f64 * 0.40).max(10.0);
    let x_height_px = (base_row.saturating_sub(x_top_row) as f64).clamp(cap_height_px * 0.45, cap_height_px * 0.85);

    // 7. Crisp optical blur σ estimate using peak gradient across ink edge transitions.
    let blur_sigma = estimate_edge_blur(r, &ink_mask, &plane, x0, y0, bw, bh);

    // 8. Pick closest OFL-1.1 handwriting face matching cursive slant & monoline weight!
    let stroke_ratio = stroke_px / cap_height_px.max(1.0);
    let matched_face = match_handwriting_face_by_metrics(slant_deg, stroke_ratio, x_height_px / cap_height_px.max(1.0));

    let style = HandwritingStyle {
        ink_rgb,
        ink_sd,
        paper_rgb,
        noise,
        stroke_px,
        slant,
        slant_deg,
        x_height_px,
        cap_height_px,
        baseline_y_px,
        blur_sigma,
        matched_face,
        rules_detected: rules.len(),
    };
    (style, rules, plane, grain)
}

fn raw_to_rgb(raw: &[u8], model: &crate::scan::raster::Model) -> [u8; 3] {
    match model {
        crate::scan::raster::Model::Rgb if raw.len() >= 3 => [raw[0], raw[1], raw[2]],
        crate::scan::raster::Model::Gray => {
            let v = raw.first().copied().unwrap_or(0);
            [v, v, v]
        }
        crate::scan::raster::Model::Cmyk if raw.len() >= 4 => {
            let c = f32::from(raw[0]) / 255.0;
            let m = f32::from(raw[1]) / 255.0;
            let y = f32::from(raw[2]) / 255.0;
            let k = f32::from(raw[3]) / 255.0;
            [
                ((1.0 - c) * (1.0 - k) * 255.0).round().clamp(0.0, 255.0) as u8,
                ((1.0 - m) * (1.0 - k) * 255.0).round().clamp(0.0, 255.0) as u8,
                ((1.0 - y) * (1.0 - k) * 255.0).round().clamp(0.0, 255.0) as u8,
            ]
        }
        _ => {
            let v = raw.first().copied().unwrap_or(0);
            [v, v, v]
        }
    }
}

fn estimate_edge_blur(r: &Raster, ink_mask: &[bool], plane: &PaperPlane, x0: usize, y0: usize, bw: usize, bh: usize) -> f64 {
    let mut transitions: Vec<f64> = Vec::new();
    for y in 0..bh {
        for x in 2..bw.saturating_sub(2) {
            if ink_mask[y * bw + x] && !ink_mask[y * bw + (x - 1)] {
                let gx = x0 + x;
                let gy = y0 + y;
                let bg = plane.lum_at(gx, gy);
                let l_out = r.lum(gy * r.w + (gx - 2));
                let l_in = r.lum(gy * r.w + (gx + 1)).min(r.lum(gy * r.w + gx));
                let span = (l_out - l_in).abs();
                if span > 35.0 && (bg - l_out).abs() < 20.0 {
                    // Peak single-pixel gradient across the transition (not just first crossing!).
                    let g0 = (r.lum(gy * r.w + (gx - 2)) - r.lum(gy * r.w + (gx - 1))).abs();
                    let g1 = (r.lum(gy * r.w + (gx - 1)) - r.lum(gy * r.w + gx)).abs();
                    let g2 = (r.lum(gy * r.w + gx) - r.lum(gy * r.w + (gx + 1))).abs();
                    let peak_grad = g0.max(g1).max(g2);
                    if peak_grad > 8.0 {
                        let sigma = f64::from(span) / (2.5066 * f64::from(peak_grad));
                        transitions.push(sigma.clamp(0.3, 1.8));
                    }
                }
            }
        }
    }
    if transitions.is_empty() {
        return 0.25;
    }
    transitions.sort_by(f64::total_cmp);
    // Lower-quartile transition tracks clean sharp edges (unaffected by diagonal corners).
    let total = transitions[transitions.len() / 3];
    (total * total - 0.57 * 0.57).max(0.0).sqrt().clamp(0.0, 0.72)
}

/// Intrinsic italic slant (degrees) already baked into each OFL-1.1 handwriting font so we only
/// apply the *residual* slant delta instead of double-slanting the font!
fn intrinsic_slant_deg(family: &str) -> f64 {
    match family {
        "Caveat" => 9.0,
        "Kalam" => 10.0,
        "Dancing Script" => 12.0,
        "Indie Flower" => 3.5,
        "Architects Daughter" => 3.0,
        "Shadows Into Light Two" => 2.5,
        "Patrick Hand" => 2.0,
        _ => 0.0,
    }
}

/// Select the closest OFL-1.1 handwriting face based on measured cursive slant, stroke weight,
/// and x-height/cap-height ratio. Prefers natural monoline ballpoint/gel faces (`Caveat`,
/// `Kalam`, `Patrick Hand`, `Indie Flower`) over thick-thin calligraphic scripts.
fn match_handwriting_face_by_metrics(slant_deg: f64, stroke_ratio: f64, xh_ratio: f64) -> String {
    let name = if slant_deg >= 12.0 {
        if stroke_ratio >= 0.115 { "Kalam" } else { "Caveat" }
    } else if slant_deg >= 6.0 {
        if stroke_ratio >= 0.105 { "Kalam" } else { "Caveat" }
    } else if xh_ratio < 0.58 && stroke_ratio < 0.085 {
        "Shadows Into Light Two"
    } else if stroke_ratio < 0.085 {
        "Indie Flower"
    } else if xh_ratio >= 0.72 {
        "Architects Daughter"
    } else {
        "Patrick Hand"
    };
    name.to_string()
}

/// Edit a handwritten region `rect` (user space) on `page`, replacing its visual handwriting with
/// `new_text` styled according to `mode`, preserving paper grain, lighting gradients, and any
/// horizontal/vertical ruled lines crossing `rect`.
pub fn edit_handwritten_region(
    doc: &mut Document,
    page: usize,
    rect: [f64; 4],
    new_text: &str,
    mode: &HandwritingEditMode,
) -> Result<HandwritingEditResult, EditError> {
    let (image, img_dict, mut raster) = load_page_scan(doc, page, rect)?;
    let px_box = rect_to_px_bounds(&image, &raster, rect)?;
    let [x0, y0, x1, y1] = px_box;
    let bw = x1 - x0 + 1;
    let bh = y1 - y0 + 1;

    // 1. Analyze exact handwriting style, planar paper lighting, and structural ruled lines.
    let (style, rules, plane, grain) = measure_region_internal(&raster, px_box);
    let bg_lum = plane.lum_at((x0 + x1) / 2, (y0 + y1) / 2);
    let erase_dev = (3.8 * style.noise).max(16.0);

    // 2. Harvest writer's own letterforms from untouched words on the same page before mutating.
    let page_lines = crate::text::text_lines(doc, page).unwrap_or_default();
    let bank = if matches!(mode, HandwritingEditMode::MatchWriter) {
        WriterGlyphBank::harvest_from_page(&raster, &image, &page_lines, px_box, bg_lum, erase_dev)
    } else {
        WriterGlyphBank::default()
    };

    // 3. Build ink erase mask inside `[x0..=x1, y0..=y1]` EXCLUDING pure structural ruled lines!
    let rule_tol = (4.5 * style.noise).clamp(24.0, 34.0);
    let mut mask = vec![false; bw * bh];
    for y in y0..=y1 {
        for x in x0..=x1 {
            if rules.iter().any(|rule| rule.is_pure_rule_pixel(&raster, x, y, rule_tol)) {
                continue;
            }
            let p = y * raster.w + x;
            let ldrop = (plane.lum_at(x, y) - raster.lum(p)).max(0.0);
            let mut cdrop = ldrop;
            if let Some(px) = raster.data.get(p * raster.n..p * raster.n + raster.n) {
                let mut sum = 0.0f32;
                for (c, &v) in px.iter().enumerate().take(raster.n) {
                    let d = plane.channel_at(x, y, c) - f32::from(v);
                    sum += d * d;
                }
                cdrop = ldrop.max((sum / raster.n.max(1) as f32).sqrt());
            }
            if cdrop > erase_dev * 0.72 {
                mask[(y - y0) * bw + (x - x0)] = true;
            }
        }
    }
    // Dilate mask by 2px so soft anti-aliased pen fringes vanish completely.
    for _ in 0..2 {
        let prev = mask.clone();
        for y in 0..bh {
            for x in 0..bw {
                if prev[y * bw + x] {
                    continue;
                }
                let near = [(-1isize, 0), (1, 0), (0, -1), (0, 1)].iter().any(|&(dx, dy)| {
                    let (nx, ny) = (x as isize + dx, y as isize + dy);
                    nx >= 0 && ny >= 0 && (nx as usize) < bw && (ny as usize) < bh && prev[ny as usize * bw + nx as usize]
                });
                if near {
                    mask[y * bw + x] = true;
                }
            }
        }
    }

    // 4. Erase old handwritten ink with planar lighting-matched paper grain + ruled-line reconstruction!
    let mut rng = Rng::new(0x4841_4E44_5752 ^ (page as u64).wrapping_mul(0x9E37_79B9) ^ (x0 as u64));
    let erased_pixels = erase_mask_preserving_rules(&mut raster, x0, y0, bw, bh, &mask, &rules, &plane, &grain, &mut rng);

    // 5. Render replacement text (humanized handwriting OR clean typed text).
    let (face_used, harvested_glyphs_used, synthesized_glyphs_used, painted_pixels) = if !new_text.trim().is_empty() {
        render_replacement_text(&mut raster, px_box, new_text, &style, mode, &bank, &mut rng)?
    } else {
        (style.matched_face.clone(), 0, 0, 0)
    };

    // 6. Encode updated scan image back into the PDF via copy-on-write `placed::put_image`.
    let encoded = raster.encode(&img_dict)?;
    let new_img_ref = doc.add(Object::Stream(encoded));
    let p = crate::text::page_dict(doc, page)?;
    let mut res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    placed::put_image(doc, &mut res, &image, new_img_ref)?;
    doc.update_dict(p.obj, |d| {
        d.set(b"Resources".to_vec(), Object::Dict(res));
    })?;

    Ok(HandwritingEditResult {
        page,
        rules_preserved: rules.len(),
        style,
        face_used,
        harvested_glyphs_used,
        synthesized_glyphs_used,
        erased_pixels,
        painted_pixels,
    })
}

/// Planar lighting-matched paper-grain inpainting followed immediately by anti-aliased
/// horizontal/vertical ruled-line reconstruction.
#[allow(clippy::too_many_arguments)]
pub(crate) fn erase_mask_preserving_rules(
    r: &mut Raster,
    x0: usize,
    y0: usize,
    bw: usize,
    bh: usize,
    mask: &[bool],
    rules: &[DetectedRule],
    plane: &PaperPlane,
    grain: &[Vec<f32>],
    rng: &mut Rng,
) -> usize {
    if bw == 0 || bh == 0 || !mask.iter().any(|&b| b) {
        return 0;
    }
    let n = r.n;
    let max = f32::from(r.max());
    let (x1, y1) = (x0 + bw - 1, y0 + bh - 1);
    let idx = |x: usize, y: usize| (y - y0) * bw + (x - x0);
    let mut painted = 0usize;

    // Fill every erased pixel cleanly from the exact local paper lighting plane + measured fine
    // paper grain so uneven lighting gradients (bright left -> shadowed right) remain seamless!
    for y in y0..=y1 {
        for x in x0..=x1 {
            if !mask[idx(x, y)] {
                continue;
            }
            let g = if grain.is_empty() { None } else { grain.get((rng.next() % grain.len() as u64) as usize) };
            let p = (y * r.w + x) * n;
            let Some(dst) = r.data.get_mut(p..p + n) else { continue };
            for (c, dch) in dst.iter_mut().enumerate() {
                let base = plane.channel_at(x, y, c);
                let gd = g.and_then(|gv| gv.get(c)).copied().unwrap_or(0.0);
                *dch = (base + gd * 0.65).round().clamp(0.0, max) as u8;
            }
            painted += 1;
        }
    }

    if !rules.is_empty() {
        let im = InkMask { x0, y0, bw, bh, mask: mask.to_vec() };
        inpaint::reconstruct_rules(r, &im, rules);
    }
    painted
}

/// Render humanized handwriting (combining harvested same-page writer allographs + shape-matched
/// OFL handwriting font outlines) or clean typed text into `raster` over `px_box`.
#[allow(clippy::too_many_arguments)]
fn render_replacement_text(
    r: &mut Raster,
    [x0, y0, x1, y1]: [usize; 4],
    text: &str,
    style: &HandwritingStyle,
    mode: &HandwritingEditMode,
    bank: &WriterGlyphBank,
    rng: &mut Rng,
) -> Result<(String, usize, usize, usize), EditError> {
    let bw = (x1 - x0 + 1) as f64;
    let is_typed = matches!(mode, HandwritingEditMode::ConvertToTyped { .. });
    let bold = style.stroke_px / style.cap_height_px.max(1.0) >= 0.13;
    let residual_slant = |family: &str| {
        let delta_deg = (style.slant_deg - intrinsic_slant_deg(family)).clamp(-14.0, 14.0);
        delta_deg.to_radians().tan()
    };

    let face: Face = match mode {
        HandwritingEditMode::MatchWriter => faces::handwriting_face(&style.matched_face, bold, residual_slant(&style.matched_face))
            .or_else(|| faces::dancing_script_face(residual_slant("Dancing Script")))
            .ok_or_else(|| EditError::Invalid("no handwriting font available".into()))?,
        HandwritingEditMode::StylePreset(name) => faces::handwriting_face(name, bold, residual_slant(name))
            .or_else(|| faces::dancing_script_face(residual_slant("Dancing Script")))
            .ok_or_else(|| EditError::Invalid(format!("handwriting style {name:?} could not be loaded")))?,
        HandwritingEditMode::ConvertToTyped { family } => {
            let fam = family.as_deref().unwrap_or("Arial");
            faces::face_covering(fam, bold, false, text)
                .or_else(|| faces::face_for(fam, bold, false))
                .or_else(|| faces::dancing_script_face(0.0))
                .ok_or_else(|| EditError::Invalid("no font available for typed conversion".into()))?
        }
    };

    // Calibrate em size from BOTH the face's actual cap height (`H`) AND x-height (`x`) so both
    // uppercase initials AND lowercase body letters match the neighbouring handwriting optically!
    let cap_em = face.glyph('H').map(|g| g.bbox[3] / 1000.0).filter(|v| *v > 0.3 && *v < 1.2).unwrap_or(0.68);
    let x_em = face.glyph('x').map(|g| g.bbox[3] / 1000.0).filter(|v| *v > 0.25 && *v < 1.0).unwrap_or(cap_em * 0.65);
    let em_cap = style.cap_height_px / cap_em;
    let em_x = style.x_height_px / x_em;
    let mut em_px = (em_cap * 0.55 + em_x * 0.45).clamp(12.0, (y1 - y0 + 1) as f64 * 1.65);

    // Measure total natural advance width and shrink gently if replacement text is wider than box.
    let glyphs: Vec<(char, Option<GlyphPath>)> = text.chars().map(|c| (c, face.glyph(c))).collect();
    let total_adv_em: f64 = glyphs.iter().map(|(c, g)| if *c == ' ' { 0.30 } else { g.as_ref().map_or(0.50, |gp| gp.advance) }).sum();
    let avail_w = (bw - 6.0).max(20.0);
    let mut h_scale = 1.0f64;
    if total_adv_em * em_px > avail_w && total_adv_em > 0.0 {
        let ratio = avail_w / (total_adv_em * em_px);
        if ratio >= 0.78 {
            h_scale = ratio;
        } else {
            h_scale = 0.82;
            em_px = (avail_w / (total_adv_em * h_scale)).max(10.0);
        }
    }

    let mut pen_x = x0 as f64 + 3.0;
    let base_y = style.baseline_y_px.clamp(y0 as f64 + em_px * 0.55, y1 as f64 - 2.0);
    let mut placed_outlines: Vec<(GlyphPath, Matrix)> = Vec::new();
    let mut harvested_draws: Vec<(&HarvestedGlyph, f64, f64, f64, f64)> = Vec::new();
    let mut char_seen: HashMap<char, usize> = HashMap::new();
    let mut harvested_count = 0usize;
    let mut synth_count = 0usize;

    for (idx, (ch, outline_opt)) in glyphs.into_iter().enumerate() {
        if ch.is_whitespace() {
            let jitter = if is_typed { 1.0 } else { 0.94 + (rng.next() % 120) as f64 / 1000.0 };
            pen_x += 0.30 * em_px * h_scale * jitter;
            continue;
        }
        let occ = *char_seen.entry(ch).and_modify(|v| *v += 1).or_insert(0);

        // Organic wrist-wave humanization (zero perturbation in `ConvertToTyped` mode!).
        let (dy, rot_rad, sx_jit, sy_jit, kern_jit) = if is_typed {
            (0.0, 0.0, 1.0, 1.0, 0.0)
        } else {
            let phase = idx as f64 * 0.72 + (rng.next() % 100) as f64 * 0.01;
            let wave_dy = phase.sin() * style.x_height_px * 0.028 + ((rng.next() % 200) as f64 / 100.0 - 1.0) * style.x_height_px * 0.016;
            let rot = (((rng.next() % 200) as f64 / 100.0) - 1.0) * 1.6_f64.to_radians();
            let sx = 0.97 + (rng.next() % 60) as f64 / 1000.0;
            let sy = 0.975 + (rng.next() % 50) as f64 / 1000.0;
            let kj = (((rng.next() % 200) as f64 / 100.0) - 1.0) * em_px * 0.018;
            (wave_dy, rot, sx, sy, kj)
        };

        // 1. Prefer same-page writer allograph when `MatchWriter` harvested a clean glyph!
        if matches!(mode, HandwritingEditMode::MatchWriter)
            && let Some(hg) = bank.pick(ch, occ)
        {
            let scale = (style.cap_height_px / f64::from(hg.ref_cap_h.max(6.0))).clamp(0.65, 1.55) * sy_jit;
            harvested_draws.push((hg, pen_x + kern_jit, base_y + dy, scale * h_scale * sx_jit, rot_rad));
            pen_x += hg.w as f64 * scale * h_scale + em_px * 0.06;
            harvested_count += 1;
            continue;
        }

        // 2. Otherwise synthesize via shape-matched OFL handwriting (or typed) outline!
        if let Some(gp) = outline_opt {
            let adv = gp.advance;
            let kx = em_px * h_scale * sx_jit / 1000.0;
            let ky = -em_px * sy_jit / 1000.0;
            let (sr, cr) = rot_rad.sin_cos();
            // 2D rotation + em scale matrix from 1000-unit glyph space -> image pixels (y down).
            let m = Matrix([kx * cr, kx * sr, -ky * sr, ky * cr, pen_x + kern_jit, base_y + dy]);
            placed_outlines.push((gp, m));
            pen_x += adv * em_px * h_scale * sx_jit + kern_jit * 0.4;
            synth_count += 1;
        }
    }

    let mut painted = 0usize;

    // Paint synthesized outlines with 8× morphological stroke matching + scanner blur + natural
    // pen-pressure ink compositing!
    if !placed_outlines.is_empty() {
        let placed: Vec<Placed> = placed_outlines.iter().map(|(g, m)| Placed { glyph: g, to_px: *m }).collect();
        let look = InkLook {
            blur: if is_typed { style.blur_sigma * 0.4 } else { style.blur_sigma },
            stroke: if is_typed { None } else { Some(style.stroke_px) },
            own: None,
            origin: [x0 as f64, base_y],
            up: [0.0, -1.0],
            band: (0.2 * style.x_height_px, 0.8 * style.x_height_px),
        };
        if let Some(grid) = ink::coverage(&placed, &look, r.w, r.h) {
            painted += lay_natural_pen_ink(r, &grid, style, !is_typed, rng);
        }
    }

    // Paint harvested same-page writer allographs with bilinear micro-warp & natural ink blend!
    for (hg, gx, gy, scale, rot) in harvested_draws {
        painted += lay_harvested_glyph(r, hg, gx, gy, scale, rot, style, rng);
    }

    Ok((face.family, harvested_count, synth_count, painted))
}

/// Composite glyph coverage onto `r` with natural ballpoint/pen pressure shading, ink grain,
/// and realistic ink-over-paper-and-ruled-line multiply-weighted blending.
fn lay_natural_pen_ink(r: &mut Raster, g: &ink::Grid, style: &HandwritingStyle, pressure_modulation: bool, rng: &mut Rng) -> usize {
    let n = r.n;
    let max = f32::from(r.max());
    let ink_channels = rgb_to_raw(style.ink_rgb, &r.model, n);
    let mut painted = 0usize;
    for gy in 0..g.h {
        for gx in 0..g.w {
            let c0 = g.v.get(gy * g.w + gx).copied().unwrap_or(0.0).clamp(0.0, 1.0);
            if c0 < 0.005 {
                continue;
            }
            let (x, y) = (g.x0 + gx as i64, g.y0 + gy as i64);
            if x < 0 || y < 0 || x as usize >= r.w || y as usize >= r.h {
                continue;
            }
            let pressure = if pressure_modulation {
                // Smooth spatial wave simulating natural hand pressure along the pen stroke.
                let w = ((x as f32 * 0.09).sin() * (y as f32 * 0.13).cos()) * 0.07 + 0.96;
                (c0 * w).clamp(0.0, 1.0)
            } else {
                c0
            };
            let p = (y as usize * r.w + x as usize) * n;
            let Some(dst) = r.data.get_mut(p..p + n) else { continue };
            let z = ((rng.next() % 1000) as f32 + (rng.next() % 1000) as f32 + (rng.next() % 1000) as f32) / 1000.0 - 1.5;
            for (k, d) in dst.iter_mut().enumerate() {
                let sd = style.ink_sd[k.min(2)];
                let ink_v = (ink_channels[k] + z * 1.4 * sd).clamp(0.0, max);
                // Blend ink naturally over paper AND darker underlying ruled lines (subtractive feel).
                let under = f32::from(*d);
                let alpha_blend = under * (1.0 - pressure) + ink_v * pressure;
                let multiply_feel = under.min(alpha_blend + 12.0 * (1.0 - pressure));
                let v = alpha_blend * 0.72 + multiply_feel * 0.28;
                *d = v.round().clamp(0.0, max) as u8;
            }
            painted += 1;
        }
    }
    painted
}

/// Composite one harvested same-page writer glyph with smooth bilinear resampling + micro-rotation.
#[allow(clippy::too_many_arguments)]
fn lay_harvested_glyph(
    r: &mut Raster,
    hg: &HarvestedGlyph,
    x_left: f64,
    base_y: f64,
    scale: f64,
    rot: f64,
    style: &HandwritingStyle,
    rng: &mut Rng,
) -> usize {
    let n = r.n;
    let max = f32::from(r.max());
    let ink_channels = rgb_to_raw(style.ink_rgb, &r.model, n);
    let dst_w = ((hg.w as f64 * scale).ceil() as usize).clamp(2, 240);
    let dst_h = ((hg.h as f64 * scale).ceil() as usize).clamp(2, 240);
    let y_top = base_y - f64::from(hg.baseline_y) * scale;
    let cx = dst_w as f64 * 0.5;
    let cy = dst_h as f64 * 0.5;
    let (sr, cr) = (-rot).sin_cos();
    let mut painted = 0usize;

    for dy in 0..dst_h {
        let py = (y_top + dy as f64).round() as i64;
        if py < 0 || py as usize >= r.h {
            continue;
        }
        for dx in 0..dst_w {
            let px = (x_left + dx as f64).round() as i64;
            if px < 0 || px as usize >= r.w {
                continue;
            }
            let rx = dx as f64 - cx;
            let ry = dy as f64 - cy;
            let sx = (rx * cr - ry * sr + cx) / scale.max(0.1);
            let sy = (rx * sr + ry * cr + cy) / scale.max(0.1);
            if sx < 0.0 || sy < 0.0 || sx >= hg.w as f64 - 1.0 || sy >= hg.h as f64 - 1.0 {
                continue;
            }
            let ix = sx.floor() as usize;
            let iy = sy.floor() as usize;
            let fx = (sx - sx.floor()) as f32;
            let fy = (sy - sy.floor()) as f32;
            let a00 = hg.alpha[iy * hg.w + ix];
            let a10 = hg.alpha[iy * hg.w + ix + 1];
            let a01 = hg.alpha[(iy + 1) * hg.w + ix];
            let a11 = hg.alpha[(iy + 1) * hg.w + ix + 1];
            let alpha = ((a00 * (1.0 - fx) + a10 * fx) * (1.0 - fy) + (a01 * (1.0 - fx) + a11 * fx) * fy).clamp(0.0, 1.0);
            if alpha < 0.02 {
                continue;
            }
            let p = (py as usize * r.w + px as usize) * n;
            let Some(dst) = r.data.get_mut(p..p + n) else { continue };
            let z = ((rng.next() % 1000) as f32 + (rng.next() % 1000) as f32 + (rng.next() % 1000) as f32) / 1000.0 - 1.5;
            for (k, d) in dst.iter_mut().enumerate() {
                let ink_v = (ink_channels[k] + z * 1.2 * style.ink_sd[k.min(2)]).clamp(0.0, max);
                let v = f32::from(*d) * (1.0 - alpha) + ink_v * alpha;
                *d = v.round().clamp(0.0, max) as u8;
            }
            painted += 1;
        }
    }
    painted
}

pub(crate) fn rgb_to_raw(rgb: [u8; 3], model: &crate::scan::raster::Model, n: usize) -> Vec<f32> {
    match model {
        crate::scan::raster::Model::Rgb => vec![f32::from(rgb[0]), f32::from(rgb[1]), f32::from(rgb[2])],
        crate::scan::raster::Model::Gray => {
            let l = 0.299 * f32::from(rgb[0]) + 0.587 * f32::from(rgb[1]) + 0.114 * f32::from(rgb[2]);
            vec![l]
        }
        crate::scan::raster::Model::Cmyk => {
            let (r, g, b) = (f32::from(rgb[0]) / 255.0, f32::from(rgb[1]) / 255.0, f32::from(rgb[2]) / 255.0);
            let k = 1.0 - r.max(g).max(b);
            if k >= 0.999 {
                vec![0.0, 0.0, 0.0, 255.0]
            } else {
                vec![((1.0 - r - k) / (1.0 - k)) * 255.0, ((1.0 - g - k) / (1.0 - k)) * 255.0, ((1.0 - b - k) / (1.0 - k)) * 255.0, k * 255.0]
            }
        }
        _ => vec![f32::from(rgb[0]); n],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::raster::{Codec, Model};

    #[test]
    fn analyzes_blue_handwriting_on_ruled_yellow_paper_and_preserves_rule() {
        let (w, h) = (320usize, 120usize);
        let mut data = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let p = (y * w + x) * 3;
                // Yellow legal pad
                data[p] = 248;
                data[p + 1] = 240;
                data[p + 2] = 192;
                // Teal ruled line at y = 80..=81
                if y == 80 || y == 81 {
                    data[p] = 75;
                    data[p + 1] = 135;
                    data[p + 2] = 185;
                }
                // Slanted blue ballpoint strokes crossing the ruled line
                if (90..=220).contains(&x) && (35..=88).contains(&y) && ((x + y / 3) % 18) < 3 {
                    data[p] = 35;
                    data[p + 1] = 60;
                    data[p + 2] = 168;
                }
            }
        }
        let r = Raster::for_tests(w, h, 3, 8, data, Model::Rgb, Codec::Lossless);
        let (style, rules, _, _) = measure_region_internal(&r, [80, 28, 230, 94]);
        assert_eq!(rules.len(), 1, "must detect the teal ruled line");
        // Blue pen ink must dominate blue channel over red channel!
        assert!(style.ink_rgb[2] > style.ink_rgb[0] + 60, "expected blue ink, got {:?}", style.ink_rgb);
        assert!(style.paper_rgb[0] > 235 && style.paper_rgb[2] < 210, "expected yellow paper, got {:?}", style.paper_rgb);
    }
}
