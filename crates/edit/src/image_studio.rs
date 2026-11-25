//! Pure-Rust real-time Image Studio for PDF raster XObjects.
//!
//! Provides zero-unsafe RGBA pixel processing (tone, clarity, auto-levels, Rec.709 greyscale,
//! integral-image Sauvola adaptive B&W, invert, edge-flood or global background removal with
//! feathered alpha, antialiased rounded corners / circle-oval masks, and premultiplied-alpha
//! area downscaling), DPI quality inspection, lossless RGB + `/SMask` or JPEG XObject embedding,
//! and general PDF Image XObject RGBA decoding (including `/SMask`, `/Matte`, stencil `/Mask`,
//! and colour-key `/Mask`).

use std::collections::VecDeque;

use pdfcraft_cos::{Dict, Document, ObjRef, Object, Stream};

use crate::EditError;

/// Maximum decoded image pixels processed or embedded (guards against malformed huge streams).
const MAX_PIXELS: u64 = 64_000_000;
/// Maximum decoded sample buffer bytes.
const MAX_BYTES: u64 = 256 << 20;

/// Options for converting a background colour to feathered alpha transparency.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RemoveBgOptions {
    /// Target background RGB colour (e.g. `[255, 255, 255]` for white).
    pub target_rgb: [u8; 3],
    /// Normalized colour-distance tolerance (`0.0..=1.0`); pixels within this distance become
    /// fully transparent.
    pub tolerance: f32,
    /// Normalized transition band (`0.0..=1.0`) beyond `tolerance` over which alpha smoothly
    /// ramps from `0.0` to `1.0`.
    pub feather: f32,
    /// When `true`, flood-fill inward from the four image borders so enclosed interior areas
    /// matching `target_rgb` (white text, eyes, counters) stay opaque. When `false`, remove
    /// matching pixels globally.
    pub border_flood: bool,
}

impl Default for RemoveBgOptions {
    fn default() -> Self {
        Self { target_rgb: [255, 255, 255], tolerance: 0.15, feather: 0.08, border_flood: true }
    }
}

/// Real-time image adjustments applied by [`process_rgba`].
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImageAdjustments {
    /// Additive brightness offset (`-1.0..=1.0`, default `0.0`).
    pub brightness: f32,
    /// Contrast curve adjustment (`-1.0..=1.0`, default `0.0`).
    pub contrast: f32,
    /// Colour saturation adjustment (`-1.0..=1.0`, default `0.0`).
    pub saturation: f32,
    /// Photographic exposure adjustment in EV-scaled stops (`-1.0..=1.0`, default `0.0`).
    pub exposure: f32,
    /// Unsharp-mask sharpening amount (`0.0..=1.0`, default `0.0`).
    pub sharpen: f32,
    /// 1st–99th percentile histogram auto-levels plus mild clarity boost.
    pub auto_enhance: bool,
    /// Convert to Rec.709 luminance greyscale.
    pub greyscale: bool,
    /// Fast integral-image Sauvola adaptive B&W for crisp scanned logos/diagrams.
    pub bw_sauvola: bool,
    /// Invert RGB channels while preserving alpha.
    pub invert: bool,
    /// Optional background removal to smooth feathered alpha transparency.
    pub remove_bg: Option<RemoveBgOptions>,
    /// Rounded corner radius as a percentage of dimensions (`0.0..=50.0`; `50.0` produces an
    /// antialiased circle/oval alpha mask).
    pub corner_radius_pct: f32,
    /// Optional target maximum DPI for area downscaling when `placed_rect_pt` is provided.
    pub target_max_dpi: Option<u32>,
}

fn clean_f32(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

impl ImageAdjustments {
    /// Returns `true` when applying these adjustments would leave pixels unchanged.
    pub fn is_identity(&self) -> bool {
        clean_f32(self.brightness).abs() < 1e-4
            && clean_f32(self.contrast).abs() < 1e-4
            && clean_f32(self.saturation).abs() < 1e-4
            && clean_f32(self.exposure).abs() < 1e-4
            && clean_f32(self.sharpen) <= 1e-4
            && !self.auto_enhance
            && !self.greyscale
            && !self.bw_sauvola
            && !self.invert
            && self.remove_bg.is_none()
            && clean_f32(self.corner_radius_pct) <= 1e-4
            && self.target_max_dpi.is_none()
    }
}

/// Quality bucket for an image's effective placed DPI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DpiRating {
    Sharp,
    Acceptable,
    LowRes,
    Oversized,
}

/// Effective resolution metrics for a placed raster image.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImageQualityInfo {
    pub pixel_w: u32,
    pub pixel_h: u32,
    pub width_pt: f64,
    pub height_pt: f64,
    pub dpi_x: f64,
    pub dpi_y: f64,
    pub min_dpi: f64,
    pub rating: DpiRating,
}

/// Compute effective placed DPI and quality rating (`LowRes < 120`, `Acceptable 120..220`,
/// `Sharp 220..=450`, `Oversized > 450`) from pixel dimensions and a PDF point rectangle.
pub fn effective_dpi(pixel_w: u32, pixel_h: u32, rect_pt: [f64; 4]) -> ImageQualityInfo {
    let width_pt = if rect_pt[0].is_finite() && rect_pt[2].is_finite() { (rect_pt[2] - rect_pt[0]).abs() } else { 0.0 };
    let height_pt = if rect_pt[1].is_finite() && rect_pt[3].is_finite() { (rect_pt[3] - rect_pt[1]).abs() } else { 0.0 };
    let dpi_x = if width_pt > 1e-6 { f64::from(pixel_w) * 72.0 / width_pt } else { 0.0 };
    let dpi_y = if height_pt > 1e-6 { f64::from(pixel_h) * 72.0 / height_pt } else { 0.0 };
    let min_dpi = dpi_x.min(dpi_y);
    let rating = if min_dpi < 120.0 {
        DpiRating::LowRes
    } else if min_dpi < 220.0 {
        DpiRating::Acceptable
    } else if min_dpi <= 450.0 {
        DpiRating::Sharp
    } else {
        DpiRating::Oversized
    };
    ImageQualityInfo { pixel_w, pixel_h, width_pt, height_pt, dpi_x, dpi_y, min_dpi, rating }
}

/// Apply [`ImageAdjustments`] to an 8-bit straight-alpha RGBA buffer.
///
/// Pure Rust, panic-free on degenerate inputs, and preserves straight-alpha semantics.
pub fn process_rgba(width: u32, height: u32, rgba: &[u8], adj: &ImageAdjustments, placed_rect_pt: Option<[f64; 4]>) -> (u32, u32, Vec<u8>) {
    if width == 0 || height == 0 {
        return (0, 0, Vec::new());
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_PIXELS {
        return (width, height, rgba.to_vec());
    }
    let Some(expected) = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)) else {
        return (0, 0, Vec::new());
    };
    let mut buf = vec![0u8; expected];
    let copy_len = rgba.len().min(expected);
    if let (Some(dst), Some(src)) = (buf.get_mut(..copy_len), rgba.get(..copy_len)) {
        dst.copy_from_slice(src);
    }
    if adj.is_identity() {
        return (width, height, buf);
    }

    // 1. Optional DPI-aware premultiplied-alpha area downscale (never upscales).
    let (mut w, mut h) = (width, height);
    if let (Some(max_dpi), Some(rect)) = (adj.target_max_dpi.filter(|&d| d > 0), placed_rect_pt) {
        let info = effective_dpi(w, h, rect);
        if info.width_pt > 1e-3 && info.height_pt > 1e-3 && (info.dpi_x > f64::from(max_dpi) + 0.5 || info.dpi_y > f64::from(max_dpi) + 0.5) {
            let target_w = ((info.width_pt * f64::from(max_dpi) / 72.0).round() as u32).clamp(1, w);
            let target_h = ((info.height_pt * f64::from(max_dpi) / 72.0).round() as u32).clamp(1, h);
            if target_w < w || target_h < h {
                buf = downscale_rgba_area(w, h, &buf, target_w, target_h);
                w = target_w;
                h = target_h;
            }
        }
    }

    // 2. Auto-enhance: 1st–99th percentile histogram auto-levels.
    if adj.auto_enhance {
        apply_auto_levels(&mut buf);
    }

    // 3. Exposure, brightness, contrast, saturation.
    let exposure = clean_f32(adj.exposure).clamp(-1.0, 1.0);
    let brightness = clean_f32(adj.brightness).clamp(-1.0, 1.0);
    let contrast = clean_f32(adj.contrast).clamp(-1.0, 1.0);
    let saturation = clean_f32(adj.saturation).clamp(-1.0, 1.0);
    if exposure.abs() >= 1e-4 || brightness.abs() >= 1e-4 || contrast.abs() >= 1e-4 || saturation.abs() >= 1e-4 {
        let exp_mul = 2.0_f32.powf(exposure * 2.0);
        let bright_add = brightness * 0.5;
        let contrast_mul = (1.0 + contrast) * (1.0 + contrast);
        let sat_mul = 1.0 + saturation;
        for px in buf.as_chunks_mut::<4>().0 {
            let mut r = f32::from(px[0]) / 255.0;
            let mut g = f32::from(px[1]) / 255.0;
            let mut b = f32::from(px[2]) / 255.0;

            if exposure.abs() >= 1e-4 {
                r *= exp_mul;
                g *= exp_mul;
                b *= exp_mul;
            }
            if brightness.abs() >= 1e-4 {
                r += bright_add;
                g += bright_add;
                b += bright_add;
            }
            if contrast.abs() >= 1e-4 {
                r = (r - 0.5) * contrast_mul + 0.5;
                g = (g - 0.5) * contrast_mul + 0.5;
                b = (b - 0.5) * contrast_mul + 0.5;
            }
            if saturation.abs() >= 1e-4 {
                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                r = luma + (r - luma) * sat_mul;
                g = luma + (g - luma) * sat_mul;
                b = luma + (b - luma) * sat_mul;
            }

            px[0] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
            px[1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
            px[2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }

    // 4. Sharpen (unsharp mask) + mild clarity when auto_enhance is on.
    let sharpen = clean_f32(adj.sharpen).clamp(0.0, 1.0);
    let sharp_amount = sharpen * 2.0 + if adj.auto_enhance { 0.25 } else { 0.0 };
    if sharp_amount > 1e-4 {
        apply_unsharp_mask(w as usize, h as usize, &mut buf, sharp_amount);
    }

    // 5. Rec.709 luminance greyscale.
    if adj.greyscale {
        for px in buf.as_chunks_mut::<4>().0 {
            let y = (0.2126 * f32::from(px[0]) + 0.7152 * f32::from(px[1]) + 0.0722 * f32::from(px[2])).round().clamp(0.0, 255.0) as u8;
            px[0] = y;
            px[1] = y;
            px[2] = y;
        }
    }

    // 6. Fast integral-image Sauvola adaptive B&W.
    if adj.bw_sauvola {
        apply_sauvola_bw(w as usize, h as usize, &mut buf);
    }

    // 7. Invert RGB (preserving alpha).
    if adj.invert {
        for px in buf.as_chunks_mut::<4>().0 {
            px[0] = 255 - px[0];
            px[1] = 255 - px[1];
            px[2] = 255 - px[2];
        }
    }

    // 8. Background removal (border flood or global) with smooth feathered alpha.
    if let Some(ref bg) = adj.remove_bg {
        apply_remove_bg(w as usize, h as usize, &mut buf, bg);
    }

    // 9. Antialiased rounded-corner / circle-oval alpha mask.
    let radius_pct = clean_f32(adj.corner_radius_pct).clamp(0.0, 50.0);
    if radius_pct > 1e-4 {
        apply_rounded_corners(w as usize, h as usize, &mut buf, radius_pct);
    }

    (w, h, buf)
}

/// Premultiplied-alpha area-box downscaler (`dst_w <= src_w`, `dst_h <= src_h`).
fn downscale_rgba_area(src_w: u32, src_h: u32, src: &[u8], dst_w: u32, dst_h: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (src_w as usize, src_h as usize, dst_w as usize, dst_h as usize);
    let mut out = vec![0u8; dw * dh * 4];
    let scale_x = sw as f64 / dw as f64;
    let scale_y = sh as f64 / dh as f64;
    for dy in 0..dh {
        let sy0 = dy as f64 * scale_y;
        let sy1 = ((dy + 1) as f64 * scale_y).min(sh as f64);
        let iy0 = sy0.floor() as usize;
        let iy1 = (sy1.ceil() as usize).min(sh);
        for dx in 0..dw {
            let sx0 = dx as f64 * scale_x;
            let sx1 = ((dx + 1) as f64 * scale_x).min(sw as f64);
            let ix0 = sx0.floor() as usize;
            let ix1 = (sx1.ceil() as usize).min(sw);
            let mut sum_r = 0.0_f64;
            let mut sum_g = 0.0_f64;
            let mut sum_b = 0.0_f64;
            let mut sum_a = 0.0_f64;
            let mut sum_w = 0.0_f64;
            for sy in iy0..iy1 {
                let wy = ((sy + 1) as f64).min(sy1) - (sy as f64).max(sy0);
                if wy <= 0.0 {
                    continue;
                }
                let row_base = sy * sw;
                for sx in ix0..ix1 {
                    let wx = ((sx + 1) as f64).min(sx1) - (sx as f64).max(sx0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let wgt = wx * wy;
                    let idx = (row_base + sx) * 4;
                    let Some(px) = src.get(idx..idx + 4) else { continue };
                    let a = f64::from(px[3]) / 255.0;
                    let wa = wgt * a;
                    sum_r += f64::from(px[0]) * wa;
                    sum_g += f64::from(px[1]) * wa;
                    sum_b += f64::from(px[2]) * wa;
                    sum_a += wa;
                    sum_w += wgt;
                }
            }
            let out_idx = (dy * dw + dx) * 4;
            if let Some(dst) = out.get_mut(out_idx..out_idx + 4) {
                if sum_w > 0.0 && sum_a > 1e-9 {
                    let alpha = (sum_a / sum_w).clamp(0.0, 1.0);
                    dst[0] = (sum_r / sum_a).round().clamp(0.0, 255.0) as u8;
                    dst[1] = (sum_g / sum_a).round().clamp(0.0, 255.0) as u8;
                    dst[2] = (sum_b / sum_a).round().clamp(0.0, 255.0) as u8;
                    dst[3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
                } else {
                    dst.copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
    }
    out
}

/// 1st–99th percentile luminance histogram stretch (preserves colour balance).
fn apply_auto_levels(buf: &mut [u8]) {
    let mut hist = [0u64; 256];
    let mut total = 0u64;
    for px in buf.as_chunks::<4>().0 {
        if px[3] == 0 {
            continue;
        }
        let luma = (0.2126 * f32::from(px[0]) + 0.7152 * f32::from(px[1]) + 0.0722 * f32::from(px[2])).round().clamp(0.0, 255.0) as usize;
        hist[luma] += 1;
        total += 1;
    }
    if total == 0 {
        return;
    }
    let lo_target = total / 100;
    let hi_target = total.saturating_sub(total / 100).max(1);
    let mut acc = 0u64;
    let mut lo = 0usize;
    let mut hi = 255usize;
    let mut found_lo = false;
    for (bin, &count) in hist.iter().enumerate() {
        acc += count;
        if !found_lo && acc > lo_target {
            lo = bin;
            found_lo = true;
        }
        if acc >= hi_target {
            hi = bin;
            break;
        }
    }
    if hi <= lo + 2 {
        return;
    }
    let lo_f = lo as f32;
    let scale = 255.0 / (hi - lo) as f32;
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = ((i as f32 - lo_f) * scale).round().clamp(0.0, 255.0) as u8;
    }
    for px in buf.as_chunks_mut::<4>().0 {
        px[0] = lut[usize::from(px[0])];
        px[1] = lut[usize::from(px[1])];
        px[2] = lut[usize::from(px[2])];
    }
}

/// 3×3 Gaussian unsharp mask on RGB channels (alpha unchanged).
fn apply_unsharp_mask(w: usize, h: usize, buf: &mut [u8], amount: f32) {
    if w < 2 || h < 2 {
        return;
    }
    let src = buf.to_vec();
    for y in 0..h {
        let ym1 = y.saturating_sub(1);
        let yp1 = (y + 1).min(h - 1);
        for x in 0..w {
            let xm1 = x.saturating_sub(1);
            let xp1 = (x + 1).min(w - 1);
            let center = (y * w + x) * 4;
            let Some(dst) = buf.get_mut(center..center + 3) else { continue };
            let i00 = (ym1 * w + xm1) * 4;
            let i01 = (ym1 * w + x) * 4;
            let i02 = (ym1 * w + xp1) * 4;
            let i10 = (y * w + xm1) * 4;
            let i12 = (y * w + xp1) * 4;
            let i20 = (yp1 * w + xm1) * 4;
            let i21 = (yp1 * w + x) * 4;
            let i22 = (yp1 * w + xp1) * 4;
            for (c, out_ch) in dst.iter_mut().enumerate() {
                let s = |i: usize| f32::from(src.get(i + c).copied().unwrap_or(0));
                let orig = s(center);
                let blur = (s(i00) + 2.0 * s(i01) + s(i02) + 2.0 * s(i10) + 4.0 * orig + 2.0 * s(i12) + s(i20) + 2.0 * s(i21) + s(i22)) / 16.0;
                *out_ch = (orig + amount * (orig - blur)).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// O(W×H) integral-image Sauvola adaptive thresholding for crisp B&W scans/diagrams.
fn apply_sauvola_bw(w: usize, h: usize, buf: &mut [u8]) {
    if w == 0 || h == 0 {
        return;
    }
    let stride = w + 1;
    let mut sat = vec![0.0_f64; stride * (h + 1)];
    let mut sat_sq = vec![0.0_f64; stride * (h + 1)];
    let mut luma = vec![0.0_f64; w * h];

    for y in 0..h {
        let mut row_sum = 0.0_f64;
        let mut row_sq = 0.0_f64;
        for x in 0..w {
            let idx = (y * w + x) * 4;
            let yv = match buf.get(idx..idx + 3) {
                Some(rgb) => 0.2126 * f64::from(rgb[0]) + 0.7152 * f64::from(rgb[1]) + 0.0722 * f64::from(rgb[2]),
                None => 255.0,
            };
            if let Some(slot) = luma.get_mut(y * w + x) {
                *slot = yv;
            }
            row_sum += yv;
            row_sq += yv * yv;
            let cur = (y + 1) * stride + (x + 1);
            let above = y * stride + (x + 1);
            let prev_s = sat.get(above).copied().unwrap_or(0.0);
            let prev_sq = sat_sq.get(above).copied().unwrap_or(0.0);
            if let Some(slot) = sat.get_mut(cur) {
                *slot = prev_s + row_sum;
            }
            if let Some(slot) = sat_sq.get_mut(cur) {
                *slot = prev_sq + row_sq;
            }
        }
    }

    let radius = (w.min(h) / 16).clamp(3, 21);
    const K: f64 = 0.22;
    const R: f64 = 128.0;

    for y in 0..h {
        let y0 = y.saturating_sub(radius);
        let y1 = (y + radius + 1).min(h);
        for x in 0..w {
            let x0 = x.saturating_sub(radius);
            let x1 = (x + radius + 1).min(w);
            let count = ((x1 - x0) * (y1 - y0)).max(1) as f64;
            let box_sum = |table: &[f64]| {
                let a = table.get(y0 * stride + x0).copied().unwrap_or(0.0);
                let b = table.get(y0 * stride + x1).copied().unwrap_or(0.0);
                let c = table.get(y1 * stride + x0).copied().unwrap_or(0.0);
                let d = table.get(y1 * stride + x1).copied().unwrap_or(0.0);
                d - b - c + a
            };
            let mean = box_sum(&sat) / count;
            let var = (box_sum(&sat_sq) / count - mean * mean).max(0.0);
            let std_dev = var.sqrt();
            let mut threshold = mean * (1.0 + K * (std_dev / R - 1.0));
            // Keep solid dark regions (thick logo fills) solid black rather than hollowing them.
            if mean < 90.0 && std_dev < 12.0 {
                threshold = threshold.max(mean + 1.0);
            }
            let val = luma.get(y * w + x).copied().unwrap_or(255.0);
            let out = if val <= threshold { 0u8 } else { 255u8 };
            let idx = (y * w + x) * 4;
            if let Some(px) = buf.get_mut(idx..idx + 3) {
                px[0] = out;
                px[1] = out;
                px[2] = out;
            }
        }
    }
}

/// Normalized RMS RGB colour distance in `0.0..=1.0`.
fn color_dist(rgb: &[u8], target: [u8; 3]) -> f32 {
    let dr = (f32::from(rgb[0]) - f32::from(target[0])) / 255.0;
    let dg = (f32::from(rgb[1]) - f32::from(target[1])) / 255.0;
    let db = (f32::from(rgb[2]) - f32::from(target[2])) / 255.0;
    ((dr * dr + dg * dg + db * db) / 3.0).sqrt()
}

/// Smoothstep alpha retention factor (`0.0` = removed, `1.0` = fully kept).
fn bg_alpha_factor(dist: f32, tol: f32, feather: f32) -> f32 {
    if dist <= tol {
        0.0
    } else if feather > 1e-5 && dist < tol + feather {
        let t = ((dist - tol) / feather).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    } else {
        1.0
    }
}

/// Remove background pixels globally or by border-seeded flood-fill, with smooth feathered alpha.
fn apply_remove_bg(w: usize, h: usize, buf: &mut [u8], opts: &RemoveBgOptions) {
    if w == 0 || h == 0 {
        return;
    }
    let tol = clean_f32(opts.tolerance).clamp(0.0, 1.0);
    let feather = clean_f32(opts.feather).clamp(0.0, 1.0);
    let limit = tol + feather;
    let target = opts.target_rgb;

    let apply_pixel = |px: &mut [u8], factor: f32| {
        if factor <= 0.0 {
            px[3] = 0;
        } else if factor < 1.0 {
            let new_a = (f32::from(px[3]) * factor).round().clamp(0.0, 255.0) as u8;
            // Gentle matte decontamination on semi-transparent fringe pixels to reduce halos.
            if factor > 0.1 {
                for c in 0..3 {
                    let dematted = (f32::from(px[c]) - f32::from(target[c]) * (1.0 - factor)) / factor;
                    px[c] = dematted.round().clamp(0.0, 255.0) as u8;
                }
            }
            px[3] = new_a;
        }
    };

    if !opts.border_flood {
        for px in buf.as_chunks_mut::<4>().0 {
            if px[3] == 0 {
                continue;
            }
            let dist = color_dist(px, target);
            let factor = bg_alpha_factor(dist, tol, feather);
            apply_pixel(px, factor);
        }
        return;
    }

    let total = w * h;
    let mut visited = vec![false; total];
    let mut queue = VecDeque::new();

    let is_floodable = |buf: &[u8], idx: usize| -> bool {
        let base = idx * 4;
        let Some(px) = buf.get(base..base + 4) else { return false };
        px[3] == 0 || color_dist(px, target) < limit || (feather <= 1e-5 && color_dist(px, target) <= tol)
    };

    let mut try_seed = |x: usize, y: usize| {
        let idx = y * w + x;
        if visited.get(idx).copied() == Some(false) && is_floodable(buf, idx) {
            if let Some(v) = visited.get_mut(idx) {
                *v = true;
            }
            queue.push_back((x, y));
        }
    };

    for x in 0..w {
        try_seed(x, 0);
        if h > 1 {
            try_seed(x, h - 1);
        }
    }
    for y in 1..h.saturating_sub(1) {
        try_seed(0, y);
        if w > 1 {
            try_seed(w - 1, y);
        }
    }

    while let Some((x, y)) = queue.pop_front() {
        let idx = y * w + x;
        let base = idx * 4;
        if let Some(px) = buf.get_mut(base..base + 4)
            && px[3] > 0
        {
            let dist = color_dist(px, target);
            let factor = bg_alpha_factor(dist, tol, feather);
            apply_pixel(px, factor);
        }
        // Only expand across pixels whose colour is close to the background (or already transparent).
        let neighbors = [
            x.checked_sub(1).map(|nx| (nx, y)),
            (x + 1 < w).then_some((x + 1, y)),
            y.checked_sub(1).map(|ny| (x, ny)),
            (y + 1 < h).then_some((x, y + 1)),
        ];
        for (nx, ny) in neighbors.into_iter().flatten() {
            let nidx = ny * w + nx;
            if visited.get(nidx).copied() == Some(false) && is_floodable(buf, nidx) {
                if let Some(v) = visited.get_mut(nidx) {
                    *v = true;
                }
                queue.push_back((nx, ny));
            }
        }
    }
}

/// Apply an antialiased rounded-rectangle / ellipse alpha mask (`50%` = circle/oval).
fn apply_rounded_corners(w: usize, h: usize, buf: &mut [u8], pct: f32) {
    if w == 0 || h == 0 {
        return;
    }
    let wf = w as f32;
    let hf = h as f32;
    let rx = (pct / 100.0) * wf;
    let ry = (pct / 100.0) * hf;
    if rx <= 1e-4 || ry <= 1e-4 {
        return;
    }
    let hx = wf * 0.5;
    let hy = hf * 0.5;
    let ix = (hx - rx).max(0.0);
    let iy = (hy - ry).max(0.0);

    for y in 0..h {
        let ay = ((y as f32 + 0.5) - hy).abs();
        if ay <= iy {
            continue;
        }
        let dy = ay - iy;
        let uy = dy / ry;
        let gy = uy / ry;
        for x in 0..w {
            let ax = ((x as f32 + 0.5) - hx).abs();
            if ax <= ix {
                continue;
            }
            let dx = ax - ix;
            let ux = dx / rx;
            let gx = ux / rx;
            let k0 = (ux * ux + uy * uy).sqrt();
            let grad = (gx * gx + gy * gy).sqrt();
            let sd = if grad > 1e-6 { (k0 - 1.0) * k0 / grad } else { k0 - 1.0 };
            let cov = (0.5 - sd).clamp(0.0, 1.0);
            if cov < 1.0 {
                let idx = (y * w + x) * 4 + 3;
                if let Some(a) = buf.get_mut(idx) {
                    *a = (f32::from(*a) * cov).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

/// Embed an 8-bit straight-alpha RGBA image into `doc` as a PDF Image XObject.
///
/// - If any pixel has `alpha < 255`: writes a Flate-compressed `/DeviceRGB` Image XObject paired
///   with a matching 8-bit Flate `/DeviceGray` `/SMask` soft mask Image XObject.
/// - If completely opaque: writes a `/DCTDecode` JPEG Image XObject when `jpeg_quality` is
///   `Some(q)`, otherwise a Flate-compressed `/DeviceRGB` Image XObject.
pub fn embed_rgba_xobject(doc: &mut Document, width: u32, height: u32, rgba: &[u8], jpeg_quality: Option<u8>) -> Result<ObjRef, EditError> {
    if width == 0 || height == 0 {
        return Err(EditError::Invalid("the image has zero width or height".into()));
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_PIXELS {
        return Err(EditError::Invalid(format!("the image ({width} × {height}) exceeds the maximum pixel budget")));
    }
    let expected = (pixels as usize).checked_mul(4).ok_or_else(|| EditError::Invalid("the image is too large".into()))?;
    if rgba.len() != expected {
        return Err(EditError::Invalid(format!("expected {expected} RGBA bytes for {width} × {height}, got {}", rgba.len())));
    }

    let has_alpha = rgba.as_chunks::<4>().0.iter().any(|px| px[3] < 255);
    let mut rgb = Vec::with_capacity(pixels as usize * 3);
    if has_alpha {
        let mut alpha = Vec::with_capacity(pixels as usize);
        for px in rgba.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[px[0], px[1], px[2]]);
            alpha.push(px[3]);
        }
        let mut smask = Dict::new();
        smask.set(b"Type".to_vec(), Object::name("XObject"));
        smask.set(b"Subtype".to_vec(), Object::name("Image"));
        smask.set(b"Width".to_vec(), Object::Int(i64::from(width)));
        smask.set(b"Height".to_vec(), Object::Int(i64::from(height)));
        smask.set(b"ColorSpace".to_vec(), Object::name("DeviceGray"));
        smask.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        let smask_ref = doc.add(Object::Stream(Stream::flate(smask, &alpha)));

        let mut dict = Dict::new();
        dict.set(b"Type".to_vec(), Object::name("XObject"));
        dict.set(b"Subtype".to_vec(), Object::name("Image"));
        dict.set(b"Width".to_vec(), Object::Int(i64::from(width)));
        dict.set(b"Height".to_vec(), Object::Int(i64::from(height)));
        dict.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
        dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        dict.set(b"SMask".to_vec(), Object::Ref(smask_ref));
        return Ok(doc.add(Object::Stream(Stream::flate(dict, &rgb))));
    }

    for px in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&[px[0], px[1], px[2]]);
    }

    let mut dict = Dict::new();
    dict.set(b"Type".to_vec(), Object::name("XObject"));
    dict.set(b"Subtype".to_vec(), Object::name("Image"));
    dict.set(b"Width".to_vec(), Object::Int(i64::from(width)));
    dict.set(b"Height".to_vec(), Object::Int(i64::from(height)));
    dict.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
    dict.set(b"BitsPerComponent".to_vec(), Object::Int(8));

    if let Some(q) = jpeg_quality {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, q.clamp(1, 100))
            .encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
            .map_err(|e| EditError::Invalid(format!("the image could not be encoded as JPEG: {e}")))?;
        dict.set(b"Filter".to_vec(), Object::name("DCTDecode"));
        Ok(doc.add(Object::Stream(Stream::from_raw(dict, jpeg))))
    } else {
        Ok(doc.add(Object::Stream(Stream::flate(dict, &rgb))))
    }
}

// ── PDF Image XObject -> RGBA decoder ───────────────────────────────────────────────────────

#[derive(Clone, Debug)]
enum ColorModel {
    Gray,
    Rgb,
    Cmyk,
    Tint,
    Indexed(Vec<[u8; 3]>),
    Stencil { paint: u8 },
}

fn cmyk_to_rgb(c: f32, m: f32, y: f32, k: f32) -> [f32; 3] {
    [(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)]
}

fn stream_filters(doc: &Document, d: &Dict) -> Vec<Vec<u8>> {
    match d.get(b"Filter").map(|f| doc.resolve(f)) {
        Some(f) => match &*f {
            Object::Name(n) => vec![n.clone()],
            Object::Array(a) => a.iter().filter_map(|o| doc.resolve(o).as_name().map(<[u8]>::to_vec)).collect(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    }
}

fn color_model_of(doc: &Document, cs: &Object, depth: usize) -> Result<(ColorModel, usize), EditError> {
    if depth > 4 {
        return Err(EditError::Invalid("the image colour space nests too deeply".into()));
    }
    let cs = doc.resolve(cs);
    if let Some(name) = cs.as_name() {
        return match name {
            b"DeviceGray" | b"G" | b"CalGray" => Ok((ColorModel::Gray, 1)),
            b"DeviceRGB" | b"RGB" | b"CalRGB" => Ok((ColorModel::Rgb, 3)),
            b"DeviceCMYK" | b"CMYK" => Ok((ColorModel::Cmyk, 4)),
            other => Err(EditError::Invalid(format!("unsupported image colour space {}", String::from_utf8_lossy(other)))),
        };
    }
    let Some(a) = cs.as_array() else {
        return Err(EditError::Invalid("the image has a damaged colour space".into()));
    };
    let family = a.first().map(|f| doc.resolve(f)).and_then(|f| f.as_name().map(<[u8]>::to_vec)).unwrap_or_default();
    match family.as_slice() {
        b"CalGray" => Ok((ColorModel::Gray, 1)),
        b"CalRGB" => Ok((ColorModel::Rgb, 3)),
        b"ICCBased" => {
            let n = a.get(1).map(|s| doc.resolve(s)).and_then(|s| match &*s {
                Object::Stream(s) => s.dict.int(b"N"),
                _ => None,
            });
            match n {
                Some(1) => Ok((ColorModel::Gray, 1)),
                Some(3) => Ok((ColorModel::Rgb, 3)),
                Some(4) => Ok((ColorModel::Cmyk, 4)),
                _ => Err(EditError::Invalid("an ICC colour space with an unsupported number of components".into())),
            }
        }
        b"Separation" => Ok((ColorModel::Tint, 1)),
        b"Indexed" | b"I" => {
            let base_obj = a.get(1).ok_or_else(|| EditError::Invalid("an indexed colour space without a base".into()))?;
            let (base, bn) = color_model_of(doc, base_obj, depth + 1)?;
            let hival = a.get(2).map(|h| doc.resolve(h)).and_then(|h| h.as_int()).unwrap_or(0).clamp(0, 255) as usize;
            let lookup: Vec<u8> = match a.get(3).map(|l| doc.resolve(l)).as_deref() {
                Some(Object::String(s)) => s.bytes.clone(),
                Some(Object::Stream(s)) => s.decoded_within(4096).map_err(|_| EditError::Invalid("the indexed palette cannot be decoded".into()))?,
                _ => return Err(EditError::Invalid("an indexed colour space without a lookup table".into())),
            };
            let mut palette = Vec::with_capacity(hival + 1);
            for i in 0..=hival {
                let at = |k: usize| f32::from(lookup.get(i * bn + k).copied().unwrap_or(0)) / 255.0;
                let rgb = match base {
                    ColorModel::Gray => [at(0); 3],
                    ColorModel::Rgb => [at(0), at(1), at(2)],
                    ColorModel::Cmyk => cmyk_to_rgb(at(0), at(1), at(2), at(3)),
                    ColorModel::Tint => [1.0 - at(0); 3],
                    _ => return Err(EditError::Invalid("nested indexed colour spaces are invalid".into())),
                };
                palette.push(rgb.map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8));
            }
            Ok((ColorModel::Indexed(palette), 1))
        }
        other => Err(EditError::Invalid(format!("unsupported image colour space {}", String::from_utf8_lossy(other)))),
    }
}

fn unpack_samples(data: &[u8], w: usize, h: usize, n: usize, bpc: usize) -> Option<Vec<u8>> {
    let per_row = w.checked_mul(n)?;
    let stride = per_row.checked_mul(bpc)?.div_ceil(8);
    if data.len() < stride.checked_mul(h)? {
        return None;
    }
    if bpc == 8 {
        let mut out = Vec::with_capacity(per_row.checked_mul(h)?);
        for row in data.chunks(stride).take(h) {
            out.extend_from_slice(row.get(..per_row)?);
        }
        return Some(out);
    }
    let mut out = vec![0u8; per_row.checked_mul(h)?];
    for (y, row) in data.chunks(stride).take(h).enumerate() {
        let dst = out.get_mut(y * per_row..(y + 1) * per_row)?;
        for (i, v) in dst.iter_mut().enumerate() {
            *v = match bpc {
                16 => *row.get(i * 2)?,
                1 | 2 | 4 => {
                    let bit = i * bpc;
                    let byte = *row.get(bit / 8)?;
                    let shift = 8 - bpc - bit % 8;
                    (byte >> shift) & ((1u8 << bpc) - 1)
                }
                _ => return None,
            };
        }
    }
    Some(out)
}

fn decode_lut(doc: &Document, d: &Dict, n: usize, bpc: u8, indexed: bool) -> Vec<Vec<f32>> {
    let max = f32::from(((1u16 << bpc) - 1) as u8);
    let default = if indexed { (0.0, max) } else { (0.0, 1.0) };
    let decode: Vec<f32> = d
        .get(b"Decode")
        .map(|v| doc.resolve(v))
        .and_then(|v| v.as_array().map(|a| a.iter().filter_map(|x| doc.resolve(x).as_f64()).map(|x| x as f32).collect()))
        .unwrap_or_default();
    (0..n)
        .map(|c| {
            let (lo, hi) = match (decode.get(2 * c), decode.get(2 * c + 1)) {
                (Some(lo), Some(hi)) if lo.is_finite() && hi.is_finite() && decode.len() == 2 * n => (*lo, *hi),
                _ => default,
            };
            (0..=max as usize).map(|v| lo + v as f32 / max.max(1.0) * (hi - lo)).collect()
        })
        .collect()
}

struct BitRows {
    out: Vec<u8>,
    white: u8,
    row: usize,
    w: usize,
    h: usize,
}

impl BitRows {
    fn new(w: usize, h: usize, white: u8) -> Self {
        Self { out: Vec::with_capacity(w.saturating_mul(h)), white, row: 0, w, h }
    }

    fn push(&mut self, white: bool, count: usize) {
        if self.row >= self.h {
            return;
        }
        let room = (self.row + 1).saturating_mul(self.w).saturating_sub(self.out.len());
        let v = if white { self.white } else { 1 - self.white };
        self.out.extend(std::iter::repeat_n(v, count.min(room)));
    }

    fn end_row(&mut self) {
        if self.row >= self.h {
            return;
        }
        let want = (self.row + 1) * self.w;
        if self.out.len() < want {
            self.out.resize(want, self.white);
        }
        self.row += 1;
    }

    fn finish(self) -> Option<Vec<u8>> {
        (self.out.len() == self.w * self.h).then_some(self.out)
    }
}

impl hayro_ccitt::Decoder for BitRows {
    fn push_pixel(&mut self, white: bool) {
        self.push(white, 1);
    }
    fn push_pixel_chunk(&mut self, white: bool, chunk_count: u32) {
        self.push(white, chunk_count as usize * 8);
    }
    fn next_line(&mut self) {
        self.end_row();
    }
}

struct Jbig2BitRows(BitRows);

impl hayro_jbig2::Decoder for Jbig2BitRows {
    fn push_pixel(&mut self, black: bool) {
        self.0.push(!black, 1);
    }
    fn push_pixel_chunk(&mut self, black: bool, chunk_count: u32) {
        self.0.push(!black, chunk_count as usize * 8);
    }
    fn next_line(&mut self) {
        self.0.end_row();
    }
}

fn first_decode_parms(doc: &Document, d: &Dict) -> Dict {
    match d.get(b"DecodeParms").map(|p| doc.resolve(p)).as_deref() {
        Some(Object::Dict(p)) => p.clone(),
        Some(Object::Array(a)) => a.first().map(|p| doc.resolve(p)).and_then(|p| p.as_dict().cloned()).unwrap_or_default(),
        _ => Dict::new(),
    }
}

fn decode_ccitt_samples(doc: &Document, d: &Dict, raw: &[u8], w: usize, h: usize) -> Result<Vec<u8>, EditError> {
    let p = first_decode_parms(doc, d);
    let int = |k: &[u8], default: i64| p.get(k).map(|v| doc.resolve(v)).and_then(|v| v.as_int()).unwrap_or(default);
    let flag = |k: &[u8], default: bool| match p.get(k).map(|v| doc.resolve(v)).as_deref() {
        Some(Object::Bool(b)) => *b,
        _ => default,
    };
    let k = int(b"K", 0);
    let columns = int(b"Columns", 1728);
    if usize::try_from(columns).ok() != Some(w) {
        return Err(EditError::Invalid("the image CCITT data width does not match".into()));
    }
    let settings = hayro_ccitt::DecodeSettings {
        columns: u32::try_from(w).map_err(|_| EditError::Invalid("the image is too wide".into()))?,
        rows: u32::try_from(h).map_err(|_| EditError::Invalid("the image is too tall".into()))?,
        end_of_block: flag(b"EndOfBlock", true),
        end_of_line: flag(b"EndOfLine", false),
        rows_are_byte_aligned: flag(b"EncodedByteAlign", false),
        encoding: match k {
            k if k < 0 => hayro_ccitt::EncodingMode::Group4,
            0 => hayro_ccitt::EncodingMode::Group3_1D,
            k => hayro_ccitt::EncodingMode::Group3_2D { k: u32::try_from(k).unwrap_or(u32::MAX) },
        },
        invert_black: false,
    };
    let white = if flag(b"BlackIs1", false) { 0 } else { 1 };
    let mut bits = BitRows::new(w, h, white);
    let mut ctx = hayro_ccitt::DecoderContext::new(settings);
    hayro_ccitt::decode(raw, &mut bits, &mut ctx).map_err(|e| EditError::Invalid(format!("the image CCITT data cannot be decoded ({e})")))?;
    bits.finish().ok_or_else(|| EditError::Invalid("the image CCITT data is incomplete".into()))
}

fn decode_jbig2_samples(doc: &Document, d: &Dict, raw: &[u8], w: usize, h: usize) -> Result<Vec<u8>, EditError> {
    let p = first_decode_parms(doc, d);
    let globals = match p.get(b"JBIG2Globals").map(|g| doc.resolve(g)).as_deref() {
        Some(Object::Stream(s)) => {
            Some(s.decoded_within(MAX_BYTES as usize).map_err(|_| EditError::Invalid("the image JBIG2 globals cannot be decoded".into()))?)
        }
        _ => None,
    };
    let image = hayro_jbig2::Image::new_embedded(raw, globals.as_deref())
        .map_err(|e| EditError::Invalid(format!("the image JBIG2 data cannot be decoded ({e:?})")))?;
    if image.width() as usize != w || (image.height() as usize) < h {
        return Err(EditError::Invalid("the image JBIG2 dimensions do not match".into()));
    }
    let mut bits = Jbig2BitRows(BitRows::new(w, h, 1));
    image.decode(&mut bits).map_err(|e| EditError::Invalid(format!("the image JBIG2 data cannot be decoded ({e:?})")))?;
    bits.0.finish().ok_or_else(|| EditError::Invalid("the image JBIG2 data is incomplete".into()))
}

fn decode_jpeg_samples(raw: &[u8], w: usize, h: usize, n: usize) -> Result<Vec<u8>, EditError> {
    if n == 4 {
        let options = zune_core::options::DecoderOptions::default()
            .jpeg_set_out_colorspace(zune_core::colorspace::ColorSpace::CMYK)
            .set_max_width(w)
            .set_max_height(h);
        let mut dec = zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(raw), options);
        let data = dec.decode().map_err(|e| EditError::Invalid(format!("the CMYK JPEG image cannot be decoded ({e:?})")))?;
        if dec.output_colorspace() != Some(zune_core::colorspace::ColorSpace::CMYK) || data.len() != w * h * 4 {
            return Err(EditError::Invalid("the CMYK JPEG image has unexpected channel data".into()));
        }
        return Ok(data);
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(raw), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_BYTES.saturating_mul(2));
    limits.max_image_width = u32::try_from(w).ok();
    limits.max_image_height = u32::try_from(h).ok();
    reader.limits(limits);
    let img = reader.decode().map_err(|e| EditError::Invalid(format!("the JPEG image cannot be decoded ({e})")))?;
    if img.width() as usize != w || img.height() as usize != h {
        return Err(EditError::Invalid("the JPEG dimensions do not match the image dictionary".into()));
    }
    Ok(if n == 1 { img.into_luma8().into_raw() } else { img.into_rgb8().into_raw() })
}

struct DecodedBase {
    w: usize,
    h: usize,
    n: usize,
    raw_bpc: u8,
    samples: Vec<u8>,
    model: ColorModel,
    lut: Vec<Vec<f32>>,
    embedded_alpha: Option<Vec<u8>>,
}

fn decode_stream_base(doc: &Document, s: &Stream, force_gray_if_missing_cs: bool) -> Result<DecodedBase, EditError> {
    let d = &s.dict;
    let int = |k: &[u8]| d.get(k).map(|v| doc.resolve(v)).and_then(|v| v.as_int());
    let (w, h) = (int(b"Width").unwrap_or(0), int(b"Height").unwrap_or(0));
    if w <= 0 || h <= 0 {
        return Err(EditError::Invalid("the image has no dimensions".into()));
    }
    let (w, h) = (w as u64, h as u64);
    if w.saturating_mul(h) > MAX_PIXELS {
        return Err(EditError::Invalid(format!("the image ({w} × {h}) is too large to decode")));
    }
    let (w, h) = (w as usize, h as usize);
    let mask = matches!(d.get(b"ImageMask").map(|v| doc.resolve(v)).as_deref(), Some(Object::Bool(true)));
    let filters = stream_filters(doc, d);

    if matches!(filters.as_slice(), [f] if f.as_slice() == b"JPXDecode") && !mask {
        let given = d.get(b"ColorSpace").map(|cs| color_model_of(doc, cs, 0)).transpose()?;
        let indexed = matches!(given, Some((ColorModel::Indexed(_), _)));
        let settings = hayro_jpeg2000::DecodeSettings { resolve_palette_indices: !indexed, ..Default::default() };
        let image = hayro_jpeg2000::Image::new(&s.raw, &settings)
            .map_err(|e| EditError::Invalid(format!("the JPEG 2000 image cannot be decoded ({e:?})")))?;
        if image.width() as usize != w || image.height() as usize != h {
            return Err(EditError::Invalid("the JPEG 2000 dimensions do not match".into()));
        }
        let channels = usize::from(image.color_space().num_channels());
        let has_alpha = image.has_alpha();
        let smask_in_data = int(b"SMaskInData").unwrap_or(0);
        let own = match image.color_space() {
            hayro_jpeg2000::ColorSpace::Gray => Some(ColorModel::Gray),
            hayro_jpeg2000::ColorSpace::RGB => Some(ColorModel::Rgb),
            hayro_jpeg2000::ColorSpace::CMYK => Some(ColorModel::Cmyk),
            other => match other.num_channels() {
                1 => Some(ColorModel::Gray),
                3 => Some(ColorModel::Rgb),
                4 => Some(ColorModel::Cmyk),
                _ => None,
            },
        };
        let (model, n) = match given {
            Some((m, n)) if n == channels => (m, n),
            Some(_) => return Err(EditError::Invalid("the JPEG 2000 channel count does not match its colour space".into())),
            None => (own.ok_or_else(|| EditError::Invalid("unsupported JPEG 2000 colour space".into()))?, channels),
        };
        let stride = channels + usize::from(has_alpha);
        if (w as u64).saturating_mul(h as u64).saturating_mul(stride as u64) > MAX_BYTES {
            return Err(EditError::Invalid("the image is too large".into()));
        }
        let decoded = image.decode().map_err(|e| EditError::Invalid(format!("the JPEG 2000 image cannot be decoded ({e:?})")))?;
        let mut samples = Vec::with_capacity(w * h * n);
        let mut embedded_alpha = (has_alpha && smask_in_data != 0).then(|| Vec::with_capacity(w * h));
        for px in decoded.chunks_exact(stride) {
            samples.extend_from_slice(&px[..n]);
            if let Some(ref mut a) = embedded_alpha {
                a.push(px.get(n).copied().unwrap_or(255));
            }
        }
        let depth = image.original_bit_depth();
        if indexed && (1..8).contains(&depth) {
            let top = f32::from((1u16 << depth) as u8 - 1);
            for v in &mut samples {
                *v = (f32::from(*v) * top / 255.0).round() as u8;
            }
        }
        if samples.len() != w * h * n {
            return Err(EditError::Invalid("the JPEG 2000 data is incomplete".into()));
        }
        let lut = decode_lut(doc, d, n, 8, matches!(model, ColorModel::Indexed(_)));
        return Ok(DecodedBase { w, h, n, raw_bpc: 8, samples, model, lut, embedded_alpha });
    }

    let (mut model, n) = if mask {
        (ColorModel::Stencil { paint: 0 }, 1)
    } else if let Some(cs) = d.get(b"ColorSpace") {
        color_model_of(doc, cs, 0)?
    } else if force_gray_if_missing_cs {
        (ColorModel::Gray, 1)
    } else {
        return Err(EditError::Invalid("the image has no colour space".into()));
    };

    if (w as u64).saturating_mul(h as u64).saturating_mul(n as u64) > MAX_BYTES {
        return Err(EditError::Invalid("the image is too large".into()));
    }
    let raw_bpc = if mask { 1 } else { int(b"BitsPerComponent").unwrap_or(8) };
    if !matches!(raw_bpc, 1 | 2 | 4 | 8 | 16) {
        return Err(EditError::Invalid(format!("unsupported image bit depth: {raw_bpc}")));
    }

    let is_jpeg = filters.iter().any(|f| matches!(f.as_slice(), b"DCTDecode" | b"DCT"));
    let is_ccitt = matches!(filters.as_slice(), [f] if matches!(f.as_slice(), b"CCITTFaxDecode" | b"CCF"));
    let is_jbig2 = matches!(filters.as_slice(), [f] if f.as_slice() == b"JBIG2Decode");

    let samples = if is_jbig2 {
        if raw_bpc != 1 || n != 1 {
            return Err(EditError::Invalid("JBIG2 requires 1-bit single-component samples".into()));
        }
        decode_jbig2_samples(doc, d, &s.raw, w, h)?
    } else if is_ccitt {
        if raw_bpc != 1 || n != 1 {
            return Err(EditError::Invalid("CCITT requires 1-bit single-component samples".into()));
        }
        decode_ccitt_samples(doc, d, &s.raw, w, h)?
    } else if is_jpeg {
        if filters.len() != 1 {
            return Err(EditError::Invalid("a JPEG behind another filter is not supported".into()));
        }
        decode_jpeg_samples(&s.raw, w, h, n)?
    } else {
        let need_bytes = (w * n * raw_bpc as usize).div_ceil(8) * h;
        let raw = s.decoded_within(need_bytes.saturating_add(1 << 16)).map_err(|e| EditError::Invalid(format!("cannot decode image stream: {e}")))?;
        unpack_samples(&raw, w, h, n, raw_bpc as usize).ok_or_else(|| EditError::Invalid("the image data is incomplete".into()))?
    };

    let bpc = if is_jpeg || raw_bpc == 16 { 8 } else { raw_bpc as u8 };
    let lut = decode_lut(doc, d, n, bpc, matches!(model, ColorModel::Indexed(_)));
    if let ColorModel::Stencil { .. } = model {
        let paint = if lut.first().and_then(|l| l.first()).is_some_and(|v| *v > 0.5) { 1 } else { 0 };
        model = ColorModel::Stencil { paint };
    }
    Ok(DecodedBase { w, h, n, raw_bpc: raw_bpc as u8, samples, model, lut, embedded_alpha: None })
}

fn resample_gray_bilinear(src_w: usize, src_h: usize, src: &[u8], dst_w: usize, dst_h: usize) -> Vec<u8> {
    if src_w == dst_w && src_h == dst_h {
        return src.to_vec();
    }
    let mut out = vec![255u8; dst_w * dst_h];
    if src_w == 0 || src_h == 0 {
        return out;
    }
    for dy in 0..dst_h {
        let fy = (dy as f64 + 0.5) * src_h as f64 / dst_h as f64 - 0.5;
        let y0 = (fy.floor().max(0.0) as usize).min(src_h - 1);
        let y1 = (y0 + 1).min(src_h - 1);
        let ty = (fy - y0 as f64).clamp(0.0, 1.0);
        for dx in 0..dst_w {
            let fx = (dx as f64 + 0.5) * src_w as f64 / dst_w as f64 - 0.5;
            let x0 = (fx.floor().max(0.0) as usize).min(src_w - 1);
            let x1 = (x0 + 1).min(src_w - 1);
            let tx = (fx - x0 as f64).clamp(0.0, 1.0);
            let at = |x: usize, y: usize| f64::from(src.get(y * src_w + x).copied().unwrap_or(255));
            let top = at(x0, y0) * (1.0 - tx) + at(x1, y0) * tx;
            let bot = at(x0, y1) * (1.0 - tx) + at(x1, y1) * tx;
            let v = top * (1.0 - ty) + bot * ty;
            if let Some(slot) = out.get_mut(dy * dst_w + dx) {
                *slot = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn decode_mask_plane(doc: &Document, m: &Stream, target_w: usize, target_h: usize, stencil_invert: bool) -> Option<Vec<u8>> {
    let base = decode_stream_base(doc, m, true).ok()?;
    let mut plane = Vec::with_capacity(base.w * base.h);
    for p in 0..base.w * base.h {
        let raw = base.samples.get(p * base.n).copied().unwrap_or(0);
        let val = match &base.model {
            ColorModel::Stencil { paint } => {
                // In PDF §8.9.6.2, `paint` means painted (opaque) and the other bit means masked.
                if raw == *paint { 255u8 } else { 0u8 }
            }
            _ => {
                let comp = base.lut.first().and_then(|l| l.get(usize::from(raw))).copied().unwrap_or(1.0).clamp(0.0, 1.0);
                let byte = (comp * 255.0).round().clamp(0.0, 255.0) as u8;
                if stencil_invert { 255 - byte } else { byte }
            }
        };
        plane.push(val);
    }
    Some(resample_gray_bilinear(base.w, base.h, &plane, target_w, target_h))
}

fn smask_matte_rgb(doc: &Document, smask: &Stream, model: &ColorModel) -> Option<[f32; 3]> {
    let arr = doc.resolve(smask.dict.get(b"Matte")?);
    let vals: Vec<f32> = arr.as_array()?.iter().map(|o| doc.resolve(o).as_f64().map(|f| f.clamp(0.0, 1.0) as f32)).collect::<Option<_>>()?;
    match (model, vals.as_slice()) {
        (ColorModel::Gray, [g]) => Some([g * 255.0; 3]),
        (ColorModel::Rgb, [r, g, b]) => Some([r * 255.0, g * 255.0, b * 255.0]),
        (ColorModel::Cmyk, [c, m, y, k]) => Some(cmyk_to_rgb(*c, *m, *y, *k).map(|v| v * 255.0)),
        _ => None,
    }
}

fn colour_key_alpha(doc: &Document, s: &Stream, base: &DecodedBase) -> Option<Vec<u8>> {
    let mask_obj = doc.resolve(s.dict.get(b"Mask")?);
    let arr = mask_obj.as_array()?;
    let nums: Vec<u32> = arr.iter().map(|o| doc.resolve(o).as_f64().map(|f| f.clamp(0.0, 65_535.0) as u32)).collect::<Option<_>>()?;
    if nums.len() != base.n * 2 {
        return None;
    }
    let shift = if base.raw_bpc == 16 { 8 } else { 0 };
    let mut alpha = Vec::with_capacity(base.w * base.h);
    for px in base.samples.chunks_exact(base.n) {
        let mut hidden = true;
        for (c, &sample) in px.iter().enumerate() {
            let lo = nums.get(c * 2).copied().unwrap_or(0) >> shift;
            let hi = nums.get(c * 2 + 1).copied().unwrap_or(0) >> shift;
            let v = u32::from(sample);
            if v < lo || v > hi {
                hidden = false;
                break;
            }
        }
        alpha.push(if hidden { 0 } else { 255 });
    }
    Some(alpha)
}

/// Decode any supported embedded PDF Image XObject (RGB, Gray, CMYK, ICCBased, Indexed,
/// Separation, ImageMask; Flate, LZW, RunLength, JPEG, CMYK JPEG, JPEG 2000, CCITT, JBIG2) —
/// compositing its `/SMask` (with `/Matte` un-premultiplication), explicit stencil `/Mask`, or
/// colour-key `/Mask` — into an 8-bit straight-alpha RGBA buffer.
pub fn decode_image_xobject_rgba(doc: &Document, img_ref: ObjRef) -> Result<(u32, u32, Vec<u8>), EditError> {
    let obj = doc.get(img_ref);
    let Object::Stream(s) = &*obj else {
        return Err(EditError::Invalid("the target object is not an image stream".into()));
    };
    if s.dict.name(b"Subtype") != Some(b"Image") {
        return Err(EditError::Invalid("the target XObject is not an Image".into()));
    }

    let base = decode_stream_base(doc, s, false)?;
    let (w, h) = (base.w, base.h);

    let (alpha_plane, matte) = if matches!(base.model, ColorModel::Stencil { .. }) {
        (None, None)
    } else if let Some(smask_obj) = s.dict.get(b"SMask") {
        let resolved = doc.resolve(smask_obj);
        match &*resolved {
            Object::Stream(m) => {
                let plane = decode_mask_plane(doc, m, w, h, false);
                let matte = smask_matte_rgb(doc, m, &base.model);
                (plane, matte)
            }
            _ => (None, None),
        }
    } else if let Some(ref embedded) = base.embedded_alpha {
        (Some(embedded.clone()), None)
    } else if let Some(mask_obj) = s.dict.get(b"Mask") {
        let resolved = doc.resolve(mask_obj);
        match &*resolved {
            Object::Stream(m) => (decode_mask_plane(doc, m, w, h, true), None),
            Object::Array(_) => (colour_key_alpha(doc, s, &base), None),
            _ => (None, None),
        }
    } else {
        (None, None)
    };

    let mut rgba = Vec::with_capacity(w * h * 4);
    for p in 0..w * h {
        let at = p * base.n;
        let raw = |c: usize| base.samples.get(at + c).copied().unwrap_or(0);
        let comp = |c: usize| base.lut.get(c).and_then(|l| l.get(usize::from(raw(c)))).copied().unwrap_or(0.0);
        let unit = |c: usize| comp(c).clamp(0.0, 1.0);

        let (mut rgb, mut a) = match &base.model {
            ColorModel::Gray => ([unit(0) * 255.0; 3], 255u8),
            ColorModel::Rgb => ([unit(0) * 255.0, unit(1) * 255.0, unit(2) * 255.0], 255u8),
            ColorModel::Cmyk => (cmyk_to_rgb(unit(0), unit(1), unit(2), unit(3)).map(|v| v * 255.0), 255u8),
            ColorModel::Tint => ([(1.0 - unit(0)) * 255.0; 3], 255u8),
            ColorModel::Indexed(palette) => {
                let i = comp(0).round().max(0.0) as usize;
                let c = palette.get(i).or_else(|| palette.last()).copied().unwrap_or([0, 0, 0]);
                (c.map(f32::from), 255u8)
            }
            ColorModel::Stencil { paint } => {
                if raw(0) == *paint {
                    ([0.0, 0.0, 0.0], 255u8)
                } else {
                    ([0.0, 0.0, 0.0], 0u8)
                }
            }
        };

        if let Some(ref ap) = alpha_plane {
            a = ap.get(p).copied().unwrap_or(255);
            if let Some(m) = matte
                && a > 0
            {
                let af = f32::from(a) / 255.0;
                for c in 0..3 {
                    rgb[c] = (m[c] + (rgb[c] - m[c]) / af).clamp(0.0, 255.0);
                }
            }
        }

        rgba.push(rgb[0].round().clamp(0.0, 255.0) as u8);
        rgba.push(rgb[1].round().clamp(0.0, 255.0) as u8);
        rgba.push(rgb[2].round().clamp(0.0, 255.0) as u8);
        rgba.push(a);
    }

    Ok((w as u32, h as u32, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_rgba(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            out.extend_from_slice(&px);
        }
        out
    }

    #[test]
    fn identity_and_empty_inputs_never_panic() {
        let adj = ImageAdjustments::default();
        assert!(adj.is_identity());
        assert_eq!(process_rgba(0, 0, &[], &adj, None), (0, 0, Vec::new()));
        let px = solid_rgba(4, 4, [120, 80, 40, 255]);
        assert_eq!(process_rgba(4, 4, &px, &adj, None), (4, 4, px.clone()));
        // NaN fields are sanitized without panicking.
        let nan_adj = ImageAdjustments { brightness: f32::NAN, contrast: f32::INFINITY, corner_radius_pct: f32::NAN, ..Default::default() };
        assert!(nan_adj.is_identity());
        assert_eq!(process_rgba(4, 4, &px, &nan_adj, None), (4, 4, px));
    }

    #[test]
    fn effective_dpi_buckets_match_spec() {
        // 1 inch = 72 pt.
        let low = effective_dpi(100, 100, [0.0, 0.0, 72.0, 72.0]);
        assert_eq!(low.rating, DpiRating::LowRes);
        assert!((low.min_dpi - 100.0).abs() < 1e-6);

        let acc = effective_dpi(150, 300, [0.0, 0.0, 72.0, 72.0]);
        assert_eq!(acc.rating, DpiRating::Acceptable);
        assert!((acc.min_dpi - 150.0).abs() < 1e-6);

        let sharp = effective_dpi(300, 300, [10.0, 20.0, 82.0, 92.0]);
        assert_eq!(sharp.rating, DpiRating::Sharp);
        assert!((sharp.min_dpi - 300.0).abs() < 1e-6);

        let over = effective_dpi(600, 600, [0.0, 0.0, 72.0, 72.0]);
        assert_eq!(over.rating, DpiRating::Oversized);
        assert!((over.min_dpi - 600.0).abs() < 1e-6);
    }

    #[test]
    fn tone_color_sharpen_greyscale_invert_and_auto_enhance_work() {
        // Brightness & exposure.
        let gray = solid_rgba(4, 4, [100, 100, 100, 200]);
        let (_, _, brighter) = process_rgba(4, 4, &gray, &ImageAdjustments { brightness: 0.4, ..Default::default() }, None);
        assert!(brighter[0] > 140 && brighter[3] == 200);
        let (_, _, darker) = process_rgba(4, 4, &gray, &ImageAdjustments { exposure: -0.5, ..Default::default() }, None);
        assert!(darker[0] < 60 && darker[3] == 200);

        // Contrast stretches values away from mid-grey.
        let mut two_tone = Vec::new();
        for i in 0..16 {
            let v = if i < 8 { 90 } else { 170 };
            two_tone.extend_from_slice(&[v, v, v, 255]);
        }
        let (_, _, contrasted) = process_rgba(4, 4, &two_tone, &ImageAdjustments { contrast: 0.5, ..Default::default() }, None);
        assert!(contrasted[0] < 60 && contrasted[8 * 4] > 200);

        // Saturation -1.0 desaturates to Rec.709 luminance; +1.0 increases chroma.
        let red = solid_rgba(2, 2, [200, 60, 60, 255]);
        let (_, _, desat) = process_rgba(2, 2, &red, &ImageAdjustments { saturation: -1.0, ..Default::default() }, None);
        assert_eq!(desat[0], desat[1]);
        assert_eq!(desat[1], desat[2]);
        let (_, _, vivid) = process_rgba(2, 2, &red, &ImageAdjustments { saturation: 0.8, ..Default::default() }, None);
        assert!(vivid[0] > 200 && vivid[1] < 60);

        // Greyscale Rec.709.
        let (_, _, gs) = process_rgba(2, 2, &red, &ImageAdjustments { greyscale: true, ..Default::default() }, None);
        assert_eq!((gs[0], gs[1], gs[2]), (90, 90, 90));

        // Invert preserves alpha.
        let (_, _, inv) = process_rgba(2, 2, &solid_rgba(2, 2, [10, 50, 200, 128]), &ImageAdjustments { invert: true, ..Default::default() }, None);
        assert_eq!(&inv[..4], &[245, 205, 55, 128]);

        // Sharpen boosts local edge contrast.
        let mut edge = vec![0u8; 6 * 6 * 4];
        for y in 0..6 {
            for x in 0..6 {
                let v = if x < 3 { 80 } else { 180 };
                let i = (y * 6 + x) * 4;
                edge[i..i + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let (_, _, sharp) = process_rgba(6, 6, &edge, &ImageAdjustments { sharpen: 0.8, ..Default::default() }, None);
        let left_edge = sharp[(3 * 6 + 2) * 4];
        let right_edge = sharp[(3 * 6 + 3) * 4];
        assert!(left_edge < 80 && right_edge > 180, "left={left_edge} right={right_edge}");

        // Auto-enhance expands narrow [90..170] histogram to near [0..255].
        let mut grad = Vec::with_capacity(20 * 20 * 4);
        for y in 0..20 {
            for x in 0..20 {
                let v = 90 + ((x + y) * 2).min(80) as u8;
                grad.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let (_, _, auto) = process_rgba(20, 20, &grad, &ImageAdjustments { auto_enhance: true, ..Default::default() }, None);
        let min_v = auto.chunks_exact(4).map(|p| p[0]).min().unwrap();
        let max_v = auto.chunks_exact(4).map(|p| p[0]).max().unwrap();
        assert!(min_v <= 10 && max_v >= 245, "min={min_v} max={max_v}");
    }

    #[test]
    fn sauvola_bw_separates_dark_ink_from_shaded_paper() {
        let (w, h) = (32, 32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                // Shaded paper gradient from 170 to 235 with a crisp dark ring in the middle.
                let paper = (170 + x * 2) as u8;
                let ink = (10..22).contains(&x) && (12..20).contains(&y);
                let v = if ink { 35 } else { paper };
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let (_, _, out) = process_rgba(w, h, &rgba, &ImageAdjustments { bw_sauvola: true, ..Default::default() }, None);
        // Every output pixel is pure 0 or 255.
        assert!(out.chunks_exact(4).all(|p| (p[0] == 0 || p[0] == 255) && p[0] == p[1] && p[1] == p[2]));
        // Corners (shaded paper) are white; centre ink is black.
        assert_eq!(out[0], 255);
        assert_eq!(out[(15 * w + 15) as usize * 4], 0);
    }

    #[test]
    fn remove_bg_border_flood_protects_interior_white_while_global_removes_all() {
        // 16×16 image: white border, thick black square ring [3..13), white interior [6..10).
        let (w, h) = (16, 16);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let in_ring = (3..13).contains(&x) && (3..13).contains(&y);
                let in_hole = (6..10).contains(&x) && (6..10).contains(&y);
                let c = if in_ring && !in_hole { [10, 10, 10, 255] } else { [255, 255, 255, 255] };
                rgba.extend_from_slice(&c);
            }
        }
        let flood_adj = ImageAdjustments {
            remove_bg: Some(RemoveBgOptions { target_rgb: [255, 255, 255], tolerance: 0.15, feather: 0.05, border_flood: true }),
            ..Default::default()
        };
        let (_, _, flooded) = process_rgba(w, h, &rgba, &flood_adj, None);
        // Outside border white is transparent.
        assert_eq!(flooded[3], 0);
        // Black ring is opaque.
        assert_eq!(flooded[(4 * w + 4) as usize * 4 + 3], 255);
        // Enclosed white centre stays 100% opaque!
        assert_eq!(flooded[(8 * w + 8) as usize * 4 + 3], 255);

        let global_adj = ImageAdjustments {
            remove_bg: Some(RemoveBgOptions { target_rgb: [255, 255, 255], tolerance: 0.15, feather: 0.05, border_flood: false }),
            ..Default::default()
        };
        let (_, _, global) = process_rgba(w, h, &rgba, &global_adj, None);
        assert_eq!(global[3], 0);
        assert_eq!(global[(4 * w + 4) as usize * 4 + 3], 255);
        // Global mode removes the interior white as well.
        assert_eq!(global[(8 * w + 8) as usize * 4 + 3], 0);
    }

    #[test]
    fn rounded_corners_and_dpi_downscale_work() {
        let px = solid_rgba(40, 40, [20, 120, 220, 255]);
        let (_, _, circle) = process_rgba(40, 40, &px, &ImageAdjustments { corner_radius_pct: 50.0, ..Default::default() }, None);
        // Corner (0, 0) is transparent, centre (20, 20) is fully opaque.
        assert_eq!(circle[3], 0);
        assert_eq!(circle[(20 * 40 + 20) * 4 + 3], 255);
        // Boundary has antialiased semi-transparent pixels.
        assert!(circle.chunks_exact(4).any(|p| p[3] > 0 && p[3] < 255));

        // 600×300 placed in 72×36 pt (600 DPI) downscaled to 150 DPI -> 150×75.
        let big = solid_rgba(600, 300, [50, 150, 250, 255]);
        let (nw, nh, small) =
            process_rgba(600, 300, &big, &ImageAdjustments { target_max_dpi: Some(150), ..Default::default() }, Some([0.0, 0.0, 72.0, 36.0]));
        assert_eq!((nw, nh), (150, 75));
        assert_eq!(small.len(), (150 * 75 * 4) as usize);
        assert_eq!(&small[..4], &[50, 150, 250, 255]);
    }

    #[test]
    fn embed_and_decode_round_trips_opaque_and_transparent_smask_xobjects() {
        let mut doc = Document::new_empty();
        // Transparent image -> Flate RGB + /SMask.
        let rgba = vec![255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 0, 255, 255, 0, 200];
        let r = embed_rgba_xobject(&mut doc, 2, 2, &rgba, Some(90)).unwrap();
        let obj = doc.get(r);
        let Object::Stream(s) = &*obj else { panic!("expected stream") };
        assert!(s.dict.get(b"SMask").is_some(), "transparent image must carry /SMask");
        let (dw, dh, decoded) = decode_image_xobject_rgba(&doc, r).unwrap();
        assert_eq!((dw, dh), (2, 2));
        assert_eq!(decoded, rgba);

        // Opaque image -> JPEG when quality given, Flate when None.
        let opaque = solid_rgba(8, 8, [40, 120, 200, 255]);
        let r_jpg = embed_rgba_xobject(&mut doc, 8, 8, &opaque, Some(92)).unwrap();
        let Object::Stream(sj) = &*doc.get(r_jpg) else { panic!() };
        assert_eq!(sj.dict.name(b"Filter"), Some(&b"DCTDecode"[..]));
        assert!(sj.dict.get(b"SMask").is_none());
        let (jw, jh, jdec) = decode_image_xobject_rgba(&doc, r_jpg).unwrap();
        assert_eq!((jw, jh), (8, 8));
        assert!((i32::from(jdec[0]) - 40).abs() <= 5 && jdec[3] == 255);

        let r_flate = embed_rgba_xobject(&mut doc, 8, 8, &opaque, None).unwrap();
        let Object::Stream(sf) = &*doc.get(r_flate) else { panic!() };
        assert_eq!(sf.dict.name(b"Filter"), Some(&b"FlateDecode"[..]));
        assert_eq!(decode_image_xobject_rgba(&doc, r_flate).unwrap(), (8, 8, opaque));
    }
}
