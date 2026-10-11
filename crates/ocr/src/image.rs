//! The page image recognition reads: 8-bit RGB, sampled with bilinear filtering.

/// An RGB image, row by row.
pub(crate) struct Rgb {
    width: usize,
    height: usize,
    px: Vec<u8>,
}

impl Rgb {
    /// An RGBA, RGB or grey image of `width` × `height` pixels (told apart by the buffer's size).
    pub fn new(pixels: &[u8], width: u32, height: u32) -> Option<Rgb> {
        let (w, h) = (width as usize, height as usize);
        let n = w.checked_mul(h).filter(|n| *n > 0)?;
        let px = if Some(pixels.len()) == n.checked_mul(4) {
            pixels.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect()
        } else if Some(pixels.len()) == n.checked_mul(3) {
            pixels.to_vec()
        } else if pixels.len() == n {
            pixels.iter().flat_map(|&g| [g, g, g]).collect()
        } else {
            return None;
        };
        Some(Rgb { width: w, height: h, px })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    fn at(&self, x: usize, y: usize) -> [f32; 3] {
        let i = (y.min(self.height - 1) * self.width + x.min(self.width - 1)) * 3;
        match self.px.get(i..i + 3) {
            Some(p) => [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])],
            None => [255.0; 3],
        }
    }

    /// The colour at (`x`, `y`) in pixel units (pixel centres at half-integers), interpolated
    /// between the four nearest pixels; points outside take the nearest edge pixel.
    pub fn sample(&self, x: f32, y: f32) -> [f32; 3] {
        let (fx, fy) = ((x - 0.5).clamp(0.0, (self.width - 1) as f32), (y - 0.5).clamp(0.0, (self.height - 1) as f32));
        if !fx.is_finite() || !fy.is_finite() {
            return self.at(0, 0);
        }
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let (a, b, c, d) = (self.at(x0, y0), self.at(x0 + 1, y0), self.at(x0, y0 + 1), self.at(x0 + 1, y0 + 1));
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
    }
}
