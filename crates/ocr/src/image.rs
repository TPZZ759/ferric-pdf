//! The page image recognition reads: 8-bit RGB or grey, sampled with bilinear filtering.

/// An RGB or grey image, row by row.
pub(crate) struct Rgb {
    width: usize,
    height: usize,
    /// 3 (RGB) or 1 (grey).
    channels: usize,
    px: Vec<u8>,
}

impl Rgb {
    /// An RGBA, RGB or grey image of `width` × `height` pixels (told apart by the buffer's size).
    pub fn new(pixels: &[u8], width: u32, height: u32) -> Option<Rgb> {
        let (w, h) = (width as usize, height as usize);
        let n = w.checked_mul(h).filter(|n| *n > 0)?;
        let (channels, px) = if Some(pixels.len()) == n.checked_mul(4) {
            (3, pixels.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect())
        } else if Some(pixels.len()) == n.checked_mul(3) {
            (3, pixels.to_vec())
        } else if pixels.len() == n {
            (1, pixels.to_vec())
        } else {
            return None;
        };
        Some(Rgb { width: w, height: h, channels, px })
    }

    /// A grey image `width` × `height` from its pixels, if their number matches.
    pub fn grey(px: Vec<u8>, width: usize, height: usize) -> Option<Rgb> {
        (width.checked_mul(height).filter(|n| *n > 0) == Some(px.len())).then_some(Rgb { width, height, channels: 1, px })
    }

    /// The image turned `quarter_turns` quarter turns clockwise (`None` when it holds more than
    /// `max_pixels` pixels).
    pub fn turned(&self, quarter_turns: u8, max_pixels: usize) -> Option<Rgb> {
        let (w, h, c) = (self.width, self.height, self.channels);
        let n = w.checked_mul(h).filter(|n| *n <= max_pixels)?;
        let k = quarter_turns % 4;
        let (nw, nh) = if k % 2 == 1 { (h, w) } else { (w, h) };
        let mut px = Vec::with_capacity(n.checked_mul(c)?);
        for y in 0..nh {
            for x in 0..nw {
                // The source pixel under (x, y) of the turned image.
                let (sx, sy) = match k {
                    1 => (y, h - 1 - x),
                    2 => (w - 1 - x, h - 1 - y),
                    3 => (w - 1 - y, x),
                    _ => (x, y),
                };
                let i = (sy * w + sx) * c;
                px.extend_from_slice(self.px.get(i..i + c).unwrap_or(&[255, 255, 255][..c.min(3)]));
            }
        }
        Some(Rgb { width: nw, height: nh, channels: c, px })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn bytes(&self) -> &[u8] {
        &self.px
    }

    /// The pixel at (`x`, `y`), clamped to the image.
    pub fn pixel(&self, x: usize, y: usize) -> [f32; 3] {
        let i = (y.min(self.height.saturating_sub(1)) * self.width + x.min(self.width.saturating_sub(1))) * self.channels;
        match self.px.get(i..i + self.channels) {
            Some(&[r, g, b]) => [f32::from(r), f32::from(g), f32::from(b)],
            Some(&[v]) => [f32::from(v); 3],
            _ => [255.0; 3],
        }
    }

    /// The colour at (`x`, `y`) in pixel units (pixel centres at half-integers), interpolated
    /// between the four nearest pixels; points outside take the nearest edge pixel.
    pub fn sample(&self, x: f32, y: f32) -> [f32; 3] {
        let (fx, fy) = ((x - 0.5).clamp(0.0, (self.width - 1) as f32), (y - 0.5).clamp(0.0, (self.height - 1) as f32));
        if !fx.is_finite() || !fy.is_finite() {
            return self.pixel(0, 0);
        }
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let (a, b, c, d) = (self.pixel(x0, y0), self.pixel(x0 + 1, y0), self.pixel(x0, y0 + 1), self.pixel(x0 + 1, y0 + 1));
        std::array::from_fn(|k| {
            let top = a[k] + (b[k] - a[k]) * tx;
            let bottom = c[k] + (d[k] - c[k]) * tx;
            top + (bottom - top) * ty
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_rgba_rgb_and_grey_and_refuses_other_sizes() {
        assert!(Rgb::new(&[0; 16], 2, 2).is_some());
        assert!(Rgb::new(&[0; 12], 2, 2).is_some());
        assert!(Rgb::new(&[0; 4], 2, 2).is_some());
        assert!(Rgb::new(&[0; 5], 2, 2).is_none());
        assert!(Rgb::new(&[], 0, 0).is_none());
        assert!(Rgb::new(&[0; 4], u32::MAX, u32::MAX).is_none());
        assert!(Rgb::grey(vec![0; 4], 2, 2).is_some());
        assert!(Rgb::grey(vec![0; 5], 2, 2).is_none());
        assert!(Rgb::grey(Vec::new(), 0, 0).is_none());
    }

    #[test]
    fn turns_by_quarter_turns_clockwise() {
        // 2 × 1: black, white.
        let img = Rgb::new(&[0, 255], 2, 1).unwrap();
        let cw = img.turned(1, 100).unwrap();
        assert_eq!((cw.width(), cw.height()), (1, 2));
        // Turned clockwise, the left (black) pixel is on top.
        assert_eq!((cw.pixel(0, 0), cw.pixel(0, 1)), ([0.0; 3], [255.0; 3]));
        let ccw = img.turned(3, 100).unwrap();
        assert_eq!((ccw.pixel(0, 0), ccw.pixel(0, 1)), ([255.0; 3], [0.0; 3]));
        let half = img.turned(2, 100).unwrap();
        assert_eq!((half.pixel(0, 0), half.pixel(1, 0)), ([255.0; 3], [0.0; 3]));
        assert_eq!(img.turned(4, 100).unwrap().pixel(0, 0), [0.0; 3]);
        assert!(img.turned(1, 1).is_none(), "too large");
    }

    #[test]
    fn samples_interpolate_and_clamp() {
        // Black, white / white, black.
        let img = Rgb::new(&[0, 255, 255, 0], 2, 2).unwrap();
        assert_eq!(img.sample(0.5, 0.5), [0.0; 3]);
        assert_eq!(img.sample(1.5, 0.5), [255.0; 3]);
        assert_eq!(img.sample(1.0, 0.5), [127.5; 3]);
        assert_eq!(img.sample(-10.0, -10.0), [0.0; 3]);
        assert_eq!(img.sample(f32::NAN, 1.0), [0.0; 3]);
        let rgb = Rgb::new(&[10, 20, 30], 1, 1).unwrap();
        assert_eq!(rgb.pixel(5, 5), [10.0, 20.0, 30.0]);
    }
}
