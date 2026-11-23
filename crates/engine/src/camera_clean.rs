//! Fast multi-threaded scan & camera image enhancement (Enhance ▸ Camera image and
//! Scan & OCR ▸ Enhance scanned file).
//!
//! Pure Rust, deterministic, `#![forbid(unsafe_code)]`, row-parallel across CPU cores via
//! `std::thread::scope`:
//! - Multi-scale per-channel illumination flattening (whitening paper, killing shadows & yellow casts
//!   while keeping colour ink, signatures and stamps vivid)
//! - Edge & book-gutter shadow cleanup (dark copier borders and spine shadows)
//! - Fast 2-stage coarse-to-fine auto-deskew (±10° at 0.2° precision)
//! - Adaptive 3×3 text edge sharpening (unsharp mask with noise floor)
//! - Integral-image Sauvola local adaptive binarization (O(1) per pixel) for razor-sharp Black & White
//! - Stroke-preserving despeckle

/// The strongest a level can be.
pub const MAX_LEVEL: u8 = 100;

/// How an enhanced page looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    /// The image as it was captured.
    Original,
    /// Cleaned up, colour ink kept.
    #[default]
    Colour,
    /// Cleaned up, in shades of grey.
    Greyscale,
    /// Black ink on white paper only, each pixel one or the other (Sauvola local adaptive).
    BlackWhite,
}

impl Look {
    pub const ALL: [Look; 4] = [Look::Original, Look::Colour, Look::Greyscale, Look::BlackWhite];

    /// The name tools use.
    pub fn name(self) -> &'static str {
        match self {
            Look::Original => "original",
            Look::Colour => "colour",
            Look::Greyscale => "greyscale",
            Look::BlackWhite => "bw",
        }
    }

    pub fn from_name(name: &str) -> Option<Look> {
        Look::ALL.into_iter().find(|l| l.name() == name)
    }
}

/// Options for [`clean_samples`] (Enhance scanned file & upgraded image cleanup).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanOptions {
    pub look: Look,
    /// Background whitening & contrast strength (`0..=100`).
    pub level: u8,
    /// Whiten dark scanner-lid borders and edge shadows around the outer margin.
    pub remove_edge_shadows: bool,
    /// Crisp up fuzzy scanned letters with a noise-gated 3×3 unsharp mask.
    pub sharpen: bool,
    /// Remove isolated dark specks without thinning text strokes.
    pub despeckle: bool,
    /// Straighten crooked pages (±10° at 0.2° precision).
    pub deskew: bool,
}

impl Default for CleanOptions {
    fn default() -> Self {
        Self { look: Look::Colour, level: 65, remove_edge_shadows: true, sharpen: true, despeckle: true, deskew: true }
    }
}

/// A page's pixels after [`apply`] or [`clean_samples`]: RGB8, or one grey byte per pixel.
#[derive(Clone, Debug, PartialEq)]
pub enum Pixels {
    Rgb(Vec<u8>),
    Grey(Vec<u8>),
}

/// Parallel worker count for large buffers (>200k pixels); 1 on tiny images or wasm32.
fn workers(pixels: usize) -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = pixels;
        1
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if pixels < 200_000 {
            return 1;
        }
        std::thread::available_parallelism().map(usize::from).unwrap_or(1).clamp(1, 8)
    }
}

/// Give a straightened photo (`rgb`, RGB8) the `look` at `level`. For black and white the level
/// sets the adaptive threshold bias: higher keeps fainter strokes black. `None` when the buffer
/// doesn't match the size.
pub fn apply(rgb: &[u8], width: u32, height: u32, look: Look, level: u8) -> Option<Pixels> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || w.checked_mul(h)?.checked_mul(3)? != rgb.len() {
        return None;
    }
    let lum = |p: &[u8; 3]| ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u8;
    Some(match look {
        Look::Original => Pixels::Rgb(rgb.to_vec()),
        Look::Colour => Pixels::Rgb(clean(rgb, width, height, level)?),
        Look::Greyscale => Pixels::Grey(clean(rgb, width, height, level)?.as_chunks::<3>().0.iter().map(lum).collect()),
        Look::BlackWhite => {
            // Even out lighting first, then apply O(1) Sauvola local adaptive binarization so
            // shadowed regions and faint strokes stay razor-sharp.
            let even = clean(rgb, width, height, 50)?;
            let grey_in: Vec<u8> = even.as_chunks::<3>().0.iter().map(lum).collect();
            let mut bw = sauvola_binarize(&grey_in, w, h, level.min(MAX_LEVEL));
            despeckle_grey(&mut bw, w, h);
            Pixels::Grey(bw)
        }
    })
}

/// Enhance decoded 8-bit grey (`channels == 1`) or RGB (`channels == 3`) scan samples according to
/// `opts`. Returns `None` if buffer dimensions are invalid.
pub fn clean_samples(samples: &[u8], channels: usize, width: u32, height: u32, opts: CleanOptions) -> Option<Pixels> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || !matches!(channels, 1 | 3) || w.checked_mul(h)?.checked_mul(channels)? != samples.len() {
        return None;
    }
    // Promote greyscale input to RGB only when needed; native greyscale stays 1-channel (3× faster!).
    let mut rgb = if channels == 3 {
        samples.to_vec()
    } else if opts.look == Look::Original && !opts.deskew && !opts.remove_edge_shadows && !opts.sharpen && !opts.despeckle {
        return Some(Pixels::Grey(samples.to_vec()));
    } else {
        let mut out = Vec::with_capacity(w.checked_mul(h)?.checked_mul(3)?);
        for &v in samples {
            out.extend_from_slice(&[v, v, v]);
        }
        out
    };

    if opts.deskew {
        let deg = detect_skew_rgb(&rgb, w, h);
        if deg.abs() >= 0.25 {
            rgb = rotate_same_size_rgb(&rgb, w, h, deg);
        }
    }

    if opts.remove_edge_shadows {
        remove_edge_shadows_rgb(&mut rgb, w, h);
    }

    let mut out = match opts.look {
        Look::Original => {
            if channels == 1 {
                Pixels::Grey(rgb.as_chunks::<3>().0.iter().map(|p| p[0]).collect())
            } else {
                Pixels::Rgb(rgb)
            }
        }
        Look::Colour => {
            let cleaned = clean_core(&rgb, w, h, opts.level.min(MAX_LEVEL), false)?;
            if channels == 1 { Pixels::Grey(cleaned.as_chunks::<3>().0.iter().map(|p| p[0]).collect()) } else { Pixels::Rgb(cleaned) }
        }
        Look::Greyscale => {
            let cleaned = clean_core(&rgb, w, h, opts.level.min(MAX_LEVEL), false)?;
            let grey = rgb_to_grey_parallel(&cleaned, w, h);
            Pixels::Grey(grey)
        }
        Look::BlackWhite => {
            let even = clean_core(&rgb, w, h, 50, false)?;
            let mut grey = rgb_to_grey_parallel(&even, w, h);
            if opts.sharpen {
                sharpen_grey(&mut grey, w, h, 0.45);
            }
            let mut bw = sauvola_binarize(&grey, w, h, opts.level.min(MAX_LEVEL));
            if opts.despeckle {
                despeckle_grey(&mut bw, w, h);
            }
            return Some(Pixels::Grey(bw));
        }
    };

    if opts.sharpen {
        match &mut out {
            Pixels::Rgb(buf) => sharpen_rgb(buf, w, h, 0.55),
            Pixels::Grey(buf) => sharpen_grey(buf, w, h, 0.55),
        }
    }
    if opts.despeckle {
        match &mut out {
            Pixels::Rgb(buf) => despeckle(buf, w, h),
            Pixels::Grey(buf) => despeckle_grey(buf, w, h),
        }
    }
    Some(out)
}

/// Clean `rgb` (RGB8, `width` × `height`) at `level` (0 = unchanged … 100 = strongest).
/// Returns `None` when the buffer doesn't match the size.
pub fn clean(rgb: &[u8], width: u32, height: u32, level: u8) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || w.checked_mul(h)?.checked_mul(3)? != rgb.len() {
        return None;
    }
    let level = level.min(MAX_LEVEL);
    clean_core(rgb, w, h, level, level >= 60)
}

fn clean_core(rgb: &[u8], w: usize, h: usize, level: u8, do_despeckle: bool) -> Option<Vec<u8>> {
    if level == 0 {
        return Some(rgb.to_vec());
    }
    let k = level as f32 / MAX_LEVEL as f32;
    let background = background(rgb, w, h);
    // Lighting is evened out fully from half strength on; contrast keeps growing to the top.
    let flatten = (2.0 * k).min(1.0);
    let white = 1.0 - 0.12 * k;
    let black = 0.30 * k;
    let inv_span = 1.0 / (white - black).max(0.05);
    let mut out = vec![0u8; rgb.len()];
    let threads = workers(w.saturating_mul(h));
    if threads == 1 {
        flatten_rows(rgb, &mut out, &background, w, 0, h, flatten, black, inv_span);
    } else {
        let rows_per = h.div_ceil(threads);
        let row_bytes = w * 3;
        let bg_ref = &background;
        std::thread::scope(|s| {
            for (stripe, (src_slice, dst_slice)) in rgb.chunks(rows_per * row_bytes).zip(out.chunks_mut(rows_per * row_bytes)).enumerate() {
                let y0 = stripe * rows_per;
                let rows_here = dst_slice.len() / row_bytes;
                s.spawn(move || flatten_rows(src_slice, dst_slice, bg_ref, w, y0, y0 + rows_here, flatten, black, inv_span));
            }
        });
    }
    if do_despeckle {
        despeckle(&mut out, w, h);
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn flatten_rows(src: &[u8], dst: &mut [u8], bg_map: &Background, w: usize, y0: usize, y1: usize, flatten: f32, black: f32, inv_span: f32) {
    let row_bytes = w * 3;
    for y in y0..y1 {
        let off = (y - y0) * row_bytes;
        let Some(srow) = src.get(off..off + row_bytes) else { break };
        let Some(drow) = dst.get_mut(off..off + row_bytes) else { break };
        for x in 0..w {
            let bg = bg_map.at(x, y);
            let i = x * 3;
            for c in 0..3 {
                let v = f32::from(srow[i + c]) / 255.0;
                let b = bg[c].max(0.05);
                let even = (v / b).min(1.0);
                let flat = v + (even - v) * flatten;
                let stretched = ((flat - black) * inv_span).clamp(0.0, 1.0);
                drow[i + c] = (stretched * 255.0).round() as u8;
            }
        }
    }
}

fn rgb_to_grey_parallel(rgb: &[u8], w: usize, h: usize) -> Vec<u8> {
    let n = w.saturating_mul(h);
    let mut out = vec![0u8; n];
    let threads = workers(n);
    if threads == 1 {
        for (dst, px) in out.iter_mut().zip(rgb.chunks_exact(3)) {
            *dst = ((u32::from(px[0]) * 299 + u32::from(px[1]) * 587 + u32::from(px[2]) * 114) / 1000) as u8;
        }
    } else {
        let chunk = n.div_ceil(threads);
        std::thread::scope(|s| {
            for (dst_c, src_c) in out.chunks_mut(chunk).zip(rgb.chunks(chunk * 3)) {
                s.spawn(move || {
                    for (dst, px) in dst_c.iter_mut().zip(src_c.chunks_exact(3)) {
                        *dst = ((u32::from(px[0]) * 299 + u32::from(px[1]) * 587 + u32::from(px[2]) * 114) / 1000) as u8;
                    }
                });
            }
        });
    }
    out
}

/// The paper's illumination: a grid of per-channel values, read back with bilinear interpolation.
struct Background {
    cols: usize,
    rows: usize,
    block: f32,
    cells: Vec<[f32; 3]>,
}

impl Background {
    fn cell(&self, cx: isize, cy: isize) -> [f32; 3] {
        let cx = cx.clamp(0, self.cols as isize - 1) as usize;
        let cy = cy.clamp(0, self.rows as isize - 1) as usize;
        self.cells.get(cy * self.cols + cx).copied().unwrap_or([1.0; 3])
    }

    fn at(&self, x: usize, y: usize) -> [f32; 3] {
        let fx = (x as f32 + 0.5) / self.block - 0.5;
        let fy = (y as f32 + 0.5) / self.block - 0.5;
        let (x0, y0) = (fx.floor(), fy.floor());
        let (ax, ay) = (fx - x0, fy - y0);
        let (x0, y0) = (x0 as isize, y0 as isize);
        let (a, b, c, d) = (self.cell(x0, y0), self.cell(x0 + 1, y0), self.cell(x0, y0 + 1), self.cell(x0 + 1, y0 + 1));
        std::array::from_fn(|i| {
            let top = a[i] * (1.0 - ax) + b[i] * ax;
            let bottom = c[i] * (1.0 - ax) + d[i] * ax;
            top * (1.0 - ay) + bottom * ay
        })
    }
}

/// Estimate the paper's illumination: per block, the 90th percentile of each channel (bright
/// paper, not dark ink); blocks that are mostly ink borrow from their neighbours; then smoothed.
fn background(rgb: &[u8], w: usize, h: usize) -> Background {
    let block = (w.min(h) / 16).clamp(8, 128);
    let (cols, rows) = (w.div_ceil(block), h.div_ceil(block));
    let mut cells = vec![[1.0f32; 3]; cols * rows];
    let compute_block = |bx: usize, by: usize| -> [f32; 3] {
        let mut hist = [[0u32; 256]; 3];
        let mut n = 0u32;
        let y_end = ((by + 1) * block).min(h);
        let x_end = ((bx + 1) * block).min(w);
        for y in by * block..y_end {
            let row_off = y * w * 3;
            for x in bx * block..x_end {
                let off = row_off + x * 3;
                if let Some(p) = rgb.get(off..off + 3) {
                    hist[0][usize::from(p[0])] += 1;
                    hist[1][usize::from(p[1])] += 1;
                    hist[2][usize::from(p[2])] += 1;
                    n += 1;
                }
            }
        }
        let want = (n as f32 * 0.9) as u32;
        std::array::from_fn(|c| {
            let mut seen = 0u32;
            let v = hist[c].iter().position(|&count| {
                seen += count;
                seen > want
            });
            v.unwrap_or(255) as f32 / 255.0
        })
    };

    let threads = workers(w.saturating_mul(h));
    if threads == 1 || rows < 4 {
        for by in 0..rows {
            for bx in 0..cols {
                cells[by * cols + bx] = compute_block(bx, by);
            }
        }
    } else {
        let brows_per = rows.div_ceil(threads);
        std::thread::scope(|s| {
            for (stripe, slice) in cells.chunks_mut(brows_per * cols).enumerate() {
                let by0 = stripe * brows_per;
                s.spawn(move || {
                    for (dy, row_cells) in slice.chunks_exact_mut(cols).enumerate() {
                        let by = by0 + dy;
                        for (bx, slot) in row_cells.iter_mut().enumerate() {
                            *slot = compute_block(bx, by);
                        }
                    }
                });
            }
        });
    }

    let get = |cells: &[[f32; 3]], x: isize, y: isize| -> [f32; 3] {
        let x = x.clamp(0, cols as isize - 1) as usize;
        let y = y.clamp(0, rows as isize - 1) as usize;
        cells.get(y * cols + x).copied().unwrap_or([1.0; 3])
    };
    let mut lifted = Vec::with_capacity(cells.len());
    for y in 0..rows as isize {
        for x in 0..cols as isize {
            let own = get(&cells, x, y);
            lifted.push(std::array::from_fn(|c| {
                let mut around = [0.0f32; 25];
                let mut idx = 0;
                for dy in -2..=2 {
                    for dx in -2..=2 {
                        around[idx] = get(&cells, x + dx, y + dy)[c];
                        idx += 1;
                    }
                }
                around.sort_by(f32::total_cmp);
                own[c].max(around[18])
            }));
        }
    }
    let mut cells = lifted;
    for _ in 0..2 {
        let mut next = Vec::with_capacity(cells.len());
        for y in 0..rows as isize {
            for x in 0..cols as isize {
                let mut sum = [0.0f32; 3];
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let v = get(&cells, x + dx, y + dy);
                        for c in 0..3 {
                            sum[c] += v[c] / 9.0;
                        }
                    }
                }
                next.push(sum);
            }
        }
        cells = next;
    }
    Background { cols, rows, block: block as f32, cells }
}

/// Integral-image Sauvola local adaptive binarization in O(1) per pixel.
/// Handles heavy uneven shadows and faint ink far better than a global threshold.
/// `level` (`0..=100`) smoothly adjusts sensitivity `k` (higher keeps fainter strokes black).
fn sauvola_binarize(grey: &[u8], w: usize, h: usize, level: u8) -> Vec<u8> {
    let n = w.saturating_mul(h);
    if n == 0 || grey.len() < n {
        return Vec::new();
    }
    // 2D prefix sums of intensity and squared intensity (stride w + 1).
    let sw = w + 1;
    let mut sum = vec![0u64; (h + 1) * sw];
    let mut sq = vec![0u64; (h + 1) * sw];
    for y in 0..h {
        let mut rs = 0u64;
        let mut rsq = 0u64;
        let row = &grey[y * w..(y + 1) * w];
        let prev_off = y * sw;
        let cur_off = (y + 1) * sw;
        for x in 0..w {
            let v = u64::from(row[x]);
            rs += v;
            rsq += v * v;
            sum[cur_off + x + 1] = sum[prev_off + x + 1] + rs;
            sq[cur_off + x + 1] = sq[prev_off + x + 1] + rsq;
        }
    }
    // Window radius scales gently with resolution (~15 px at 300 DPI).
    let rad = (w.min(h) / 48).clamp(7, 24);
    // Higher `level` -> smaller Sauvola k -> higher threshold -> keeps fainter strokes dark.
    // Level 0 => k = 0.42 (strictest), Level 50 => k = 0.22 (balanced), Level 100 => k = 0.04 (keeps faintest).
    let k_sauvola = (0.42 - 0.38 * (f64::from(level) / f64::from(MAX_LEVEL))).clamp(0.03, 0.48);
    // Floor threshold ensures pure-white blank paper blocks never trigger noise speckles.
    let paper_bias = 0.45 + 0.40 * (f64::from(level) / f64::from(MAX_LEVEL));
    let global_cut = paper_bias * 255.0;

    let mut out = vec![255u8; n];
    let run_rows = |dst: &mut [u8], y0: usize, y1: usize| {
        for y in y0..y1 {
            let ay0 = y.saturating_sub(rad);
            let ay1 = (y + rad + 1).min(h);
            let r0 = ay0 * sw;
            let r1 = ay1 * sw;
            let g_off = y * w;
            let d_off = (y - y0) * w;
            for x in 0..w {
                let ax0 = x.saturating_sub(rad);
                let ax1 = (x + rad + 1).min(w);
                let cnt = ((ay1 - ay0) * (ax1 - ax0)).max(1) as f64;
                let s = (sum[r1 + ax1] + sum[r0 + ax0] - sum[r1 + ax0] - sum[r0 + ax1]) as f64;
                let s2 = (sq[r1 + ax1] + sq[r0 + ax0] - sq[r1 + ax0] - sq[r0 + ax1]) as f64;
                let mean = s / cnt;
                let var = (s2 / cnt - mean * mean).max(0.0);
                let std = var.sqrt();
                // Standard Sauvola formula blended with paper protection on ultra-flat white paper.
                let sauvola_t = mean * (1.0 + k_sauvola * (std / 128.0 - 1.0));
                let thresh = if std < 6.0 && mean > 210.0 { global_cut.min(sauvola_t) } else { sauvola_t.max(global_cut * 0.55) };
                dst[d_off + x] = if f64::from(grey[g_off + x]) < thresh { 0 } else { 255 };
            }
        }
    };

    let threads = workers(n);
    if threads == 1 {
        run_rows(&mut out, 0, h);
    } else {
        let rows_per = h.div_ceil(threads);
        std::thread::scope(|s| {
            for (stripe, slice) in out.chunks_mut(rows_per * w).enumerate() {
                let y0 = stripe * rows_per;
                let y1 = (y0 + slice.len() / w).min(h);
                s.spawn(move || run_rows(slice, y0, y1));
            }
        });
    }
    out
}

/// Whiten solid dark copier/scanner borders around the outer edges (up to 6% of width/height)
/// whenever an edge strip is dramatically darker than the interior paper, stopping cleanly before
/// any bright margin or page text.
fn remove_edge_shadows_rgb(rgb: &mut [u8], w: usize, h: usize) {
    if w < 32 || h < 32 {
        return;
    }
    let lum_at = |buf: &[u8], x: usize, y: usize| -> u8 {
        let i = (y * w + x) * 3;
        ((u32::from(buf[i]) * 77 + u32::from(buf[i + 1]) * 150 + u32::from(buf[i + 2]) * 29) >> 8) as u8
    };
    let max_x = (w * 6 / 100).clamp(2, 160);
    let max_y = (h * 6 / 100).clamp(2, 160);

    // Measure interior bright-paper luma from a fast coarse sample.
    let mut interior = Vec::with_capacity(256);
    let sx = (w / 16).max(1);
    let sy = (h / 16).max(1);
    for y in (max_y..h - max_y).step_by(sy) {
        for x in (max_x..w - max_x).step_by(sx) {
            interior.push(lum_at(rgb, x, y));
        }
    }
    if interior.is_empty() {
        return;
    }
    interior.sort_unstable();
    let paper_luma = interior[interior.len() * 85 / 100];
    if paper_luma < 140 {
        return;
    }
    let dark_cut = paper_luma.saturating_sub(55);

    // Top & bottom border bands: whiten rows from outside inward while median row luma is dark.
    let row_is_dark_border = |buf: &[u8], y: usize| -> bool {
        let mut dark = 0usize;
        let mut total = 0usize;
        for x in (0..w).step_by((w / 128).max(1)) {
            if lum_at(buf, x, y) < dark_cut {
                dark += 1;
            }
            total += 1;
        }
        total > 0 && dark * 100 >= total * 72
    };
    for y in 0..max_y {
        if !row_is_dark_border(rgb, y) {
            break;
        }
        rgb[y * w * 3..(y + 1) * w * 3].fill(255);
    }
    for y in (h - max_y..h).rev() {
        if !row_is_dark_border(rgb, y) {
            break;
        }
        rgb[y * w * 3..(y + 1) * w * 3].fill(255);
    }

    // Left & right border bands (scanner lids, dark book edges).
    let col_is_dark_border = |buf: &[u8], x: usize| -> bool {
        let mut dark = 0usize;
        let mut total = 0usize;
        for y in (0..h).step_by((h / 128).max(1)) {
            if lum_at(buf, x, y) < dark_cut {
                dark += 1;
            }
            total += 1;
        }
        total > 0 && dark * 100 >= total * 72
    };
    for x in 0..max_x {
        if !col_is_dark_border(rgb, x) {
            break;
        }
        for y in 0..h {
            let i = (y * w + x) * 3;
            rgb[i] = 255;
            rgb[i + 1] = 255;
            rgb[i + 2] = 255;
        }
    }
    for x in (w - max_x..w).rev() {
        if !col_is_dark_border(rgb, x) {
            break;
        }
        for y in 0..h {
            let i = (y * w + x) * 3;
            rgb[i] = 255;
            rgb[i + 1] = 255;
            rgb[i + 2] = 255;
        }
    }
}

/// Noise-gated 3×3 unsharp mask on RGB8: sharpens text strokes while leaving smooth paper untouched.
fn sharpen_rgb(rgb: &mut [u8], w: usize, h: usize, amount: f32) {
    if w < 3 || h < 3 {
        return;
    }
    let src = rgb.to_vec();
    let row_bytes = w * 3;
    let run_rows = |dst: &mut [u8], y0: usize, y1: usize| {
        for y in y0..y1 {
            if y == 0 || y + 1 >= h {
                continue;
            }
            let prev = &src[(y - 1) * row_bytes..y * row_bytes];
            let curr = &src[y * row_bytes..(y + 1) * row_bytes];
            let next = &src[(y + 1) * row_bytes..(y + 2) * row_bytes];
            let drow = &mut dst[(y - y0) * row_bytes..(y - y0 + 1) * row_bytes];
            for x in 1..w - 1 {
                let i = x * 3;
                for c in 0..3 {
                    let center = i32::from(curr[i + c]);
                    let avg = (i32::from(prev[i - 3 + c])
                        + 2 * i32::from(prev[i + c])
                        + i32::from(prev[i + 3 + c])
                        + 2 * i32::from(curr[i - 3 + c])
                        + 4 * center
                        + 2 * i32::from(curr[i + 3 + c])
                        + i32::from(next[i - 3 + c])
                        + 2 * i32::from(next[i + c])
                        + i32::from(next[i + 3 + c])
                        + 8)
                        >> 4;
                    let diff = center - avg;
                    // Deadzone ignores subtle paper grain (< 6) while sharpening letter edges.
                    if diff.abs() > 6 {
                        let sharp = (center as f32 + diff as f32 * amount).round().clamp(0.0, 255.0) as u8;
                        drow[i + c] = sharp;
                    }
                }
            }
        }
    };
    let threads = workers(w.saturating_mul(h));
    if threads == 1 {
        run_rows(rgb, 0, h);
    } else {
        let rows_per = h.div_ceil(threads);
        std::thread::scope(|s| {
            for (stripe, slice) in rgb.chunks_mut(rows_per * row_bytes).enumerate() {
                let y0 = stripe * rows_per;
                let y1 = (y0 + slice.len() / row_bytes).min(h);
                s.spawn(move || run_rows(slice, y0, y1));
            }
        });
    }
}

/// Noise-gated 3×3 unsharp mask on 8-bit greyscale.
fn sharpen_grey(grey: &mut [u8], w: usize, h: usize, amount: f32) {
    if w < 3 || h < 3 {
        return;
    }
    let src = grey.to_vec();
    let run_rows = |dst: &mut [u8], y0: usize, y1: usize| {
        for y in y0..y1 {
            if y == 0 || y + 1 >= h {
                continue;
            }
            let prev = &src[(y - 1) * w..y * w];
            let curr = &src[y * w..(y + 1) * w];
            let next = &src[(y + 1) * w..(y + 2) * w];
            let drow = &mut dst[(y - y0) * w..(y - y0 + 1) * w];
            for x in 1..w - 1 {
                let center = i32::from(curr[x]);
                let avg = (i32::from(prev[x - 1])
                    + 2 * i32::from(prev[x])
                    + i32::from(prev[x + 1])
                    + 2 * i32::from(curr[x - 1])
                    + 4 * center
                    + 2 * i32::from(curr[x + 1])
                    + i32::from(next[x - 1])
                    + 2 * i32::from(next[x])
                    + i32::from(next[x + 1])
                    + 8)
                    >> 4;
                let diff = center - avg;
                if diff.abs() > 6 {
                    drow[x] = (center as f32 + diff as f32 * amount).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    };
    let threads = workers(w.saturating_mul(h));
    if threads == 1 {
        run_rows(grey, 0, h);
    } else {
        let rows_per = h.div_ceil(threads);
        std::thread::scope(|s| {
            for (stripe, slice) in grey.chunks_mut(rows_per * w).enumerate() {
                let y0 = stripe * rows_per;
                let y1 = (y0 + slice.len() / w).min(h);
                s.spawn(move || run_rows(slice, y0, y1));
            }
        });
    }
}

/// Fast 2-stage coarse-to-fine projection-profile skew estimator on RGB8 (±10°, 0.2° precision).
pub fn detect_skew_rgb(rgb: &[u8], w: usize, h: usize) -> f32 {
    if w < 32 || h < 32 || rgb.len() < w.saturating_mul(h).saturating_mul(3) {
        return 0.0;
    }
    let step_xy = w.max(h).div_ceil(900).max(1);
    let (sw, sh) = (w / step_xy, h / step_xy);
    // Estimate local threshold from sampled luma so yellowed/shadowed scans still find ink cleanly.
    let mut samples = Vec::with_capacity((sw * sh) / 4 + 1);
    for y in (0..sh).step_by(2) {
        let sy = y * step_xy;
        for x in (0..sw).step_by(2) {
            let i = (sy * w + x * step_xy) * 3;
            let l = ((u32::from(rgb[i]) * 77 + u32::from(rgb[i + 1]) * 150 + u32::from(rgb[i + 2]) * 29) >> 8) as u8;
            samples.push(l);
        }
    }
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_unstable();
    let paper = samples[samples.len() * 85 / 100];
    let thresh = paper.saturating_sub(42).max(40);

    let mut pts: Vec<(f32, f32)> = Vec::new();
    let (hx, hy) = (sw as f32 * 0.5, sh as f32 * 0.5);
    for y in 0..sh {
        let sy = y * step_xy;
        for x in 0..sw {
            let i = (sy * w + x * step_xy) * 3;
            let l = ((u32::from(rgb[i]) * 77 + u32::from(rgb[i + 1]) * 150 + u32::from(rgb[i + 2]) * 29) >> 8) as u8;
            if l < thresh {
                pts.push((x as f32 - hx, y as f32 - hy));
            }
        }
    }
    if pts.len() < 80 || pts.len() > sw * sh / 2 {
        return 0.0;
    }
    let pt_step = pts.len().div_ceil(120_000).max(1);
    let diag = ((sw * sw + sh * sh) as f32).sqrt().ceil() as usize + 4;
    let mut bins = vec![0u32; diag];
    let half_d = diag as f32 * 0.5;
    let mut score = |deg: f32| -> f64 {
        bins.fill(0);
        let (s, c) = deg.to_radians().sin_cos();
        for &(x, y) in pts.iter().step_by(pt_step) {
            let p = (y * c - x * s + half_d).round();
            if p >= 0.0
                && let Some(b) = bins.get_mut(p as usize)
            {
                *b += 1;
            }
        }
        bins.iter().map(|&b| f64::from(b) * f64::from(b)).sum()
    };

    let flat = score(0.0);
    let mut coarse: [(f32, f64); 21] = [(0.0, 0.0); 21];
    for (idx, d) in (-10..=10).enumerate() {
        let deg = d as f32;
        coarse[idx] = (deg, if d == 0 { flat } else { score(deg) });
    }
    coarse.sort_by(|a, b| b.1.total_cmp(&a.1));
    let (mut best, mut best_score) = (0.0f32, flat);
    for &(center, _) in coarse.iter().take(2) {
        for k in -5..=5 {
            let deg = (center + k as f32 * 0.2).clamp(-10.0, 10.0);
            let s = score(deg);
            if s > best_score {
                (best, best_score) = (deg, s);
            }
        }
    }
    if best_score > flat * 1.03 && best.abs() >= 0.25 { best } else { 0.0 }
}

/// Rotate an RGB8 image around its centre by `-deg` degrees (straightening lines sloping by `+deg`),
/// keeping the exact `(w, h)` canvas dimensions and filling uncovered corners with clean white.
fn rotate_same_size_rgb(src: &[u8], w: usize, h: usize, deg: f32) -> Vec<u8> {
    let (s, c) = deg.to_radians().sin_cos();
    let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.5);
    let mut out = vec![255u8; src.len()];
    let row_bytes = w * 3;
    let run_rows = |dst: &mut [u8], y0: usize, y1: usize| {
        for y in y0..y1 {
            let dy = y as f32 + 0.5 - cy;
            let drow = &mut dst[(y - y0) * row_bytes..(y - y0 + 1) * row_bytes];
            for x in 0..w {
                let dx = x as f32 + 0.5 - cx;
                let sx = dx * c - dy * s + cx - 0.5;
                let sy = dx * s + dy * c + cy - 0.5;
                if sx < 0.0 || sy < 0.0 || sx >= (w - 1) as f32 || sy >= (h - 1) as f32 {
                    let i = x * 3;
                    drow[i] = 255;
                    drow[i + 1] = 255;
                    drow[i + 2] = 255;
                    continue;
                }
                let (x0, y_lo) = (sx.floor() as usize, sy.floor() as usize);
                let (tx, ty) = (sx - x0 as f32, sy - y_lo as f32);
                let i00 = (y_lo * w + x0) * 3;
                let i10 = i00 + 3;
                let i01 = i00 + row_bytes;
                let i11 = i01 + 3;
                let d = x * 3;
                for ch in 0..3 {
                    let top = f32::from(src[i00 + ch]) * (1.0 - tx) + f32::from(src[i10 + ch]) * tx;
                    let bot = f32::from(src[i01 + ch]) * (1.0 - tx) + f32::from(src[i11 + ch]) * tx;
                    drow[d + ch] = (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    };
    let threads = workers(w.saturating_mul(h));
    if threads == 1 {
        run_rows(&mut out, 0, h);
    } else {
        let rows_per = h.div_ceil(threads);
        std::thread::scope(|sc| {
            for (stripe, slice) in out.chunks_mut(rows_per * row_bytes).enumerate() {
                let y0 = stripe * rows_per;
                let y1 = (y0 + slice.len() / row_bytes).min(h);
                sc.spawn(move || run_rows(slice, y0, y1));
            }
        });
    }
    out
}

/// [`despeckle`] for one grey byte per pixel, directly without allocating an RGB copy.
fn despeckle_grey(grey: &mut [u8], w: usize, h: usize) {
    if w < 3 || h < 3 || grey.len() < w.saturating_mul(h) {
        return;
    }
    let src = grey.to_vec();
    for y in 0..h {
        for x in 0..w {
            if src[y * w + x] >= 128 {
                continue;
            }
            let mut neighbours = 0u8;
            let y0 = y.saturating_sub(1);
            let y1 = (y + 1).min(h - 1);
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(w - 1);
            for ny in y0..=y1 {
                for nx in x0..=x1 {
                    if (nx != x || ny != y) && src[ny * w + nx] < 128 {
                        neighbours += 1;
                    }
                }
            }
            if neighbours <= 1 {
                grey[y * w + x] = 255;
            }
        }
    }
}

/// Lighten dark pixels with at most one dark neighbour (specks), in place.
fn despeckle(rgb: &mut [u8], w: usize, h: usize) {
    if w < 3 || h < 3 {
        return;
    }
    let lum = |p: &[u8; 3]| (p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000;
    let dark: Vec<bool> = rgb.as_chunks::<3>().0.iter().map(|p| lum(p) < 128).collect();
    for y in 0..h {
        let y0 = y.saturating_sub(1);
        let y1 = (y + 1).min(h - 1);
        for x in 0..w {
            if !dark[y * w + x] {
                continue;
            }
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(w - 1);
            let mut neighbours = 0u8;
            for ny in y0..=y1 {
                for nx in x0..=x1 {
                    if (nx != x || ny != y) && dark[ny * w + nx] {
                        neighbours += 1;
                    }
                }
            }
            if neighbours <= 1
                && let Some(p) = rgb.get_mut((y * w + x) * 3..(y * w + x) * 3 + 3)
            {
                p.fill(255);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic photo of a page: paper lit by `light(x, y)` (per channel, 0–1), with dark
    /// text bars, a blue stamp and a few specks.
    fn photo(w: usize, h: usize, light: impl Fn(usize, usize) -> [f32; 3]) -> Vec<u8> {
        let mut out = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let text = (y / 12) % 3 == 1 && x > w / 10 && x < 9 * w / 10 && (x / 9) % 6 != 0;
                let stamp = (x as isize - (3 * w / 4) as isize).pow(2) + (y as isize - (3 * h / 4) as isize).pow(2) < (h as isize / 12).pow(2);
                let speck = (x * 7919 + y * 104729) % 997 == 0;
                let ink: [f32; 3] = if text || speck {
                    [0.12, 0.12, 0.12]
                } else if stamp {
                    [0.15, 0.25, 0.75]
                } else {
                    [0.97, 0.97, 0.95]
                };
                let l = light(x, y);
                for c in 0..3 {
                    out.push((ink[c] * l[c] * 255.0).round().clamp(0.0, 255.0) as u8);
                }
            }
        }
        out
    }

    fn px(img: &[u8], w: usize, x: usize, y: usize) -> [u8; 3] {
        let i = (y * w + x) * 3;
        [img[i], img[i + 1], img[i + 2]]
    }

    /// A paper point (between text rows, away from the stamp).
    fn paper_points(w: usize, h: usize) -> Vec<(usize, usize)> {
        [(0.05, 0.03), (0.5, 0.03), (0.95, 0.03), (0.05, 0.53), (0.5, 0.53), (0.97, 0.98), (0.03, 0.98)]
            .iter()
            .map(|&(fx, fy)| ((fx * w as f64) as usize, (fy * h as f64) as usize))
            .map(|(x, y)| (x.min(w - 1), (y - y % 36 + 4).min(h - 1)))
            .collect()
    }

    #[test]
    fn a_shadow_and_a_yellow_cast_become_white_paper() {
        let (w, h) = (480, 640);
        let light = |x: usize, y: usize| {
            let f = 1.0 - 0.66 * ((x + y) as f32 / (w + h) as f32);
            [0.95 * f, 0.85 * f, 0.6 * f]
        };
        let img = photo(w, h, light);
        let out = clean(&img, w as u32, h as u32, 60).unwrap();
        for (x, y) in paper_points(w, h) {
            let before = px(&img, w, x, y);
            let after = px(&out, w, x, y);
            assert!(after.iter().all(|&v| v >= 235), "({x}, {y}) {before:?} → {after:?}");
        }
        for (x, y) in [(w / 2, 13), (w / 2, 3 * 12 + 13), (w * 8 / 10, h - 40 - (h - 40) % 36 + 13)] {
            let after = px(&out, w, x, y);
            if (x / 9) % 6 != 0 {
                assert!(after.iter().all(|&v| v <= 90), "text at ({x}, {y}): {after:?}");
            }
        }
    }

    #[test]
    fn a_blue_stamp_stays_blue() {
        let (w, h) = (480, 640);
        let img = photo(w, h, |_, _| [0.9, 0.85, 0.7]);
        let out = clean(&img, w as u32, h as u32, 100).unwrap();
        let [r, g, b] = px(&out, w, 3 * w / 4, 3 * h / 4 + 12);
        assert!(b as i32 - r as i32 > 60 && b as i32 - g as i32 > 40, "{:?}", [r, g, b]);
    }

    #[test]
    fn level_zero_changes_nothing_and_strength_grows_with_the_level() {
        let (w, h) = (240, 320);
        let img = photo(w, h, |x, _| [0.6 + 0.3 * x as f32 / w as f32; 3]);
        assert_eq!(clean(&img, w as u32, h as u32, 0).unwrap(), img);
        let mean = |v: &[u8]| v.iter().map(|&c| c as f64).sum::<f64>() / v.len() as f64;
        let (a, b, c) = (mean(&img), mean(&clean(&img, w as u32, h as u32, 30).unwrap()), mean(&clean(&img, w as u32, h as u32, 100).unwrap()));
        assert!(a < b && b < c, "{a} {b} {c}");
    }

    #[test]
    fn specks_go_at_high_levels_but_text_stays() {
        let (w, h) = (240, 320);
        let img = photo(w, h, |_, _| [1.0; 3]);
        let out = clean(&img, w as u32, h as u32, 100).unwrap();
        let specks: Vec<(usize, usize)> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| (x * 7919 + y * 104729) % 997 == 0 && (y / 12) % 3 == 0 && (2..10).contains(&(y % 12)))
            .collect();
        assert!(!specks.is_empty());
        for (x, y) in specks {
            assert!(px(&out, w, x, y).iter().all(|&v| v > 200), "speck at ({x}, {y})");
        }
        assert!(px(&out, w, w / 2 + 1, 13).iter().all(|&v| v < 60), "text");
    }

    #[test]
    fn the_looks() {
        let (w, h) = (240, 320);
        let img = photo(w, h, |x, _| [0.95 - 0.4 * x as f32 / w as f32, 0.85 - 0.4 * x as f32 / w as f32, 0.65]);
        assert_eq!(apply(&img, w as u32, h as u32, Look::Original, 80), Some(Pixels::Rgb(img.clone())));
        let Some(Pixels::Rgb(colour)) = apply(&img, w as u32, h as u32, Look::Colour, 80) else { panic!("colour") };
        assert_eq!(Some(colour), clean(&img, w as u32, h as u32, 80));
        let Some(Pixels::Grey(grey)) = apply(&img, w as u32, h as u32, Look::Greyscale, 80) else { panic!("grey") };
        assert_eq!(grey.len(), w * h);
        let Some(Pixels::Grey(bw)) = apply(&img, w as u32, h as u32, Look::BlackWhite, 50) else { panic!("bw") };
        assert!(bw.iter().all(|&v| v == 0 || v == 255), "only black and white");
        for x in [5, w / 2, w - 6] {
            assert_eq!(bw[3 * w + x], 255, "paper at x {x}");
        }
        assert_eq!(bw[13 * w + w / 2 + 1], 0, "text");
        let black = |level| match apply(&img, w as u32, h as u32, Look::BlackWhite, level) {
            Some(Pixels::Grey(g)) => g.iter().filter(|&&v| v == 0).count(),
            _ => 0,
        };
        assert!(black(0) <= black(50) && black(50) <= black(100), "{} {} {}", black(0), black(50), black(100));
        for look in Look::ALL {
            assert_eq!(Look::from_name(look.name()), Some(look));
        }
        assert_eq!(apply(&[0; 5], 2, 1, Look::BlackWhite, 50), None);
    }

    #[test]
    fn clean_samples_removes_dark_copier_edges_and_sharpens() {
        let (w, h) = (300, 400);
        let mut img = photo(w, h, |_, _| [0.92, 0.90, 0.85]);
        // Paint a dark 8-pixel copier border on the left & top edges.
        for y in 0..h {
            for x in 0..8 {
                let i = (y * w + x) * 3;
                img[i] = 25;
                img[i + 1] = 25;
                img[i + 2] = 25;
            }
        }
        let opts = CleanOptions { look: Look::Colour, level: 65, remove_edge_shadows: true, sharpen: true, despeckle: true, deskew: false };
        let Some(Pixels::Rgb(out)) = clean_samples(&img, 3, w as u32, h as u32, opts) else { panic!("rgb") };
        // Left dark border is whitened.
        assert!(px(&out, w, 2, h / 2).iter().all(|&v| v >= 245));
        // Text remains crisp & dark.
        assert!(px(&out, w, w / 2 + 1, 13).iter().all(|&v| v < 80));
    }

    #[test]
    fn bad_sizes_are_none_not_a_panic() {
        assert_eq!(clean(&[], 0, 0, 50), None);
        assert_eq!(clean(&[0; 12], 2, 3, 50), None);
        assert_eq!(clean(&[9; 3], 1, 1, 255).map(|v| v.len()), Some(3));
        assert_eq!(clean_samples(&[0; 10], 2, 2, 2, CleanOptions::default()), None);
    }
}
