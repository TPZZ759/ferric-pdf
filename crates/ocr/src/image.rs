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

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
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
