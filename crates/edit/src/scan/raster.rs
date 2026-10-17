//! A page image's samples, for editing the text of a scan: an image XObject decoded to one
//! byte per sample (its raw values, so writing them back keeps the colour space, the `/Decode`
//! array and the masks as they were), the colour each pixel shows, and the image encoded again
//! (a JPEG stays a JPEG, at quality 90; anything else becomes Flate, with a PNG predictor at 8
//! bits a sample; a JPEG 2000 image becomes a JPEG at quality 90 when it is photographic, else
//! Flate; CMYK and palette JPEGs become Flate, as no lossy step should touch them twice).

use pdfcraft_cos::{Dict, Document, Object, Stream};

use crate::EditError;

/// Most pixels an image may have to be edited: the renderer's limit for one page.
pub(crate) const MAX_PIXELS: u64 = 64_000_000;
/// Most bytes its samples may take (64 Mpx of RGB fits; CMYK at that size does not).
pub(crate) const MAX_BYTES: u64 = 256 << 20;
/// The quality an edited JPEG is written at.
const JPEG_QUALITY: u8 = 90;

/// How a pixel's samples become a colour.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Model {
    Gray,
    Rgb,
    Cmyk,
    /// One colorant (a Separation): 0 is paper, 1 full ink.
    Tint,
    /// Palette indexes; the palette as RGB.
    Indexed(Vec<[u8; 3]>),
    /// An image mask: samples equal to `paint` are painted (in black, as scans are).
    Stencil {
        paint: u8,
    },
}

/// How the samples were stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
    Jpeg,
    /// JPEG 2000 (`JPXDecode`): decoded here, written back as JPEG or Flate.
    Jpx,
    /// Flate, LZW, RunLength, ASCII filters, or none: written back as Flate.
    Lossless,
}

/// A decoded image: `w × h` pixels of `n` samples, each one byte holding the raw value
/// (0 ..= `max`).
#[derive(Clone, Debug)]
pub(crate) struct Raster {
    pub w: usize,
    pub h: usize,
    pub n: usize,
    /// Bits per sample as written back (16-bit images are reduced to 8).
    pub bpc: u8,
    pub data: Vec<u8>,
    pub model: Model,
    pub codec: Codec,
    /// Per channel: the raw value → component (0–1, or a palette index) table, `/Decode` applied.
    lut: Vec<Vec<f32>>,
}

fn unsupported(what: &str) -> EditError {
    EditError::Invalid(format!("the scanned page's image can't be edited: {what}"))
}

/// The filters of a stream, as names.
fn filter_names(doc: &Document, d: &Dict) -> Vec<Vec<u8>> {
    match d.get(b"Filter").map(|f| doc.resolve(f)) {
        Some(f) => match &*f {
            Object::Name(n) => vec![n.clone()],
            Object::Array(a) => a.iter().filter_map(|o| doc.resolve(o).as_name().map(<[u8]>::to_vec)).collect(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    }
}

/// The colour model and samples per pixel of colour space `cs`.
fn model_of(doc: &Document, cs: &Object, depth: usize) -> Result<(Model, usize), EditError> {
    if depth > 4 {
        return Err(unsupported("its colour space nests too deeply"));
    }
    let cs = doc.resolve(cs);
    if let Some(name) = cs.as_name() {
        return match name {
            b"DeviceGray" | b"G" | b"CalGray" => Ok((Model::Gray, 1)),
            b"DeviceRGB" | b"RGB" | b"CalRGB" => Ok((Model::Rgb, 3)),
            b"DeviceCMYK" | b"CMYK" => Ok((Model::Cmyk, 4)),
            other => Err(unsupported(&format!("colour space {}", String::from_utf8_lossy(other)))),
        };
    }
    let Some(a) = cs.as_array() else { return Err(unsupported("its colour space is missing")) };
    let family = a.first().map(|f| doc.resolve(f)).and_then(|f| f.as_name().map(<[u8]>::to_vec)).unwrap_or_default();
    match family.as_slice() {
        b"CalGray" => Ok((Model::Gray, 1)),
        b"CalRGB" => Ok((Model::Rgb, 3)),
        b"ICCBased" => {
            let n = a.get(1).map(|s| doc.resolve(s)).and_then(|s| match &*s {
                Object::Stream(s) => s.dict.int(b"N"),
                _ => None,
            });
            match n {
                Some(1) => Ok((Model::Gray, 1)),
                Some(3) => Ok((Model::Rgb, 3)),
                Some(4) => Ok((Model::Cmyk, 4)),
                _ => Err(unsupported("an ICC colour space with an unusual number of components")),
            }
        }
        b"Separation" => Ok((Model::Tint, 1)),
        b"Indexed" | b"I" => {
            let base = a.get(1).ok_or_else(|| unsupported("an indexed colour space without a base"))?;
            let (base, bn) = model_of(doc, base, depth + 1)?;
            let hival = a.get(2).map(|h| doc.resolve(h)).and_then(|h| h.as_int()).unwrap_or(0).clamp(0, 255) as usize;
            let lookup: Vec<u8> = match a.get(3).map(|l| doc.resolve(l)).as_deref() {
                Some(Object::String(s)) => s.bytes.clone(),
                Some(Object::Stream(s)) => s.decoded_within(4096).map_err(|_| unsupported("its palette can't be read"))?,
                _ => return Err(unsupported("an indexed colour space without a palette")),
            };
            let mut palette = Vec::with_capacity(hival + 1);
            for i in 0..=hival {
                let at = |k: usize| f32::from(lookup.get(i * bn + k).copied().unwrap_or(0)) / 255.0;
                let rgb = match base {
                    Model::Gray => [at(0); 3],
                    Model::Rgb => [at(0), at(1), at(2)],
                    Model::Cmyk => cmyk_rgb(at(0), at(1), at(2), at(3)),
                    Model::Tint => [1.0 - at(0); 3],
                    _ => return Err(unsupported("an indexed colour space over another indexed one")),
                };
                palette.push(rgb.map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8));
            }
            Ok((Model::Indexed(palette), 1))
        }
        other => Err(unsupported(&format!("colour space {}", String::from_utf8_lossy(other)))),
    }
}

fn cmyk_rgb(c: f32, m: f32, y: f32, k: f32) -> [f32; 3] {
    [(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)]
}

/// Read `bpc`-bit samples (1, 2, 4, 8 or 16; 16 keeps the high byte) of a `w`-pixel-wide image
/// with `n` samples a pixel, rows padded to a byte.
fn unpack(data: &[u8], w: usize, h: usize, n: usize, bpc: usize) -> Option<Vec<u8>> {
    let per_row = w.checked_mul(n)?;
    let stride = per_row.checked_mul(bpc)?.div_ceil(8);
    if data.len() < stride.checked_mul(h)? {
        return None;
    }
    if bpc == 8 {
        let mut out = Vec::with_capacity(per_row * h);
        for row in data.chunks(stride).take(h) {
            out.extend_from_slice(row.get(..per_row)?);
        }
        return Some(out);
    }
    let mut out = vec![0u8; per_row * h];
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

/// Write samples back at `bpc` bits (1, 2, 4 or 8), rows padded to a byte.
fn pack(data: &[u8], w: usize, h: usize, n: usize, bpc: usize) -> Vec<u8> {
    if bpc == 8 {
        return data.to_vec();
    }
    let per_row = w * n;
    let stride = (per_row * bpc).div_ceil(8);
    let mut out = vec![0u8; stride * h];
    for (y, row) in data.chunks(per_row.max(1)).take(h).enumerate() {
        for (i, v) in row.iter().enumerate() {
            let bit = i * bpc;
            let shift = 8 - bpc - bit % 8;
            if let Some(b) = out.get_mut(y * stride + bit / 8) {
                *b |= (v & ((1u8 << bpc) - 1)) << shift;
            }
        }
    }
    out
}

impl Raster {
    /// Decode image XObject `s`.
    pub fn load(doc: &Document, s: &Stream) -> Result<Raster, EditError> {
        let d = &s.dict;
        let int = |k: &[u8]| d.get(k).map(|v| doc.resolve(v)).and_then(|v| v.as_int());
        let (w, h) = (int(b"Width").unwrap_or(0), int(b"Height").unwrap_or(0));
        if w <= 0 || h <= 0 {
            return Err(unsupported("it has no size"));
        }
        let (w, h) = (w as u64, h as u64);
        if w.saturating_mul(h) > MAX_PIXELS {
            return Err(unsupported(&format!("it is {w} × {h} pixels, more than {} million", MAX_PIXELS / 1_000_000)));
        }
        let (w, h) = (w as usize, h as usize);
        let mask = matches!(d.get(b"ImageMask").map(|v| doc.resolve(v)).as_deref(), Some(Object::Bool(true)));
        let filters = filter_names(doc, d);
        if matches!(filters.as_slice(), [f] if f.as_slice() == b"JPXDecode") && !mask {
            return Self::load_jpx(doc, s, w, h);
        }
        let (model, n) = if mask {
            (Model::Stencil { paint: 0 }, 1)
        } else {
            model_of(doc, d.get(b"ColorSpace").ok_or_else(|| unsupported("it has no colour space"))?, 0)?
        };
        if (w as u64).saturating_mul(h as u64).saturating_mul(n as u64) > MAX_BYTES {
            return Err(unsupported("it is too large"));
        }
        let bpc = if mask { 1 } else { int(b"BitsPerComponent").unwrap_or(8) };
        if !matches!(bpc, 1 | 2 | 4 | 8 | 16) {
            return Err(unsupported(&format!("{bpc} bits per sample")));
        }
        let codec_of = |f: &[u8]| match f {
            b"DCTDecode" | b"DCT" => Some(Codec::Jpeg),
            b"FlateDecode" | b"Fl" | b"LZWDecode" | b"LZW" | b"RunLengthDecode" | b"RL" | b"ASCII85Decode" | b"A85" | b"ASCIIHexDecode" | b"AHx"
            | b"Crypt" => Some(Codec::Lossless),
            _ => None,
        };
        // Bi-level codecs (CCITT fax, JBIG2): decoded here, written back losslessly.
        let bilevel = match filters.as_slice() {
            [f] if matches!(f.as_slice(), b"CCITTFaxDecode" | b"CCF" | b"JBIG2Decode") => Some(f.clone()),
            _ => None,
        };
        if bilevel.is_none()
            && let Some(f) = filters.iter().find(|f| codec_of(f).is_none())
        {
            let what = match f.as_slice() {
                b"JPXDecode" => "a JPEG 2000 image behind another filter".to_string(),
                b"JBIG2Decode" | b"CCITTFaxDecode" | b"CCF" => "a bi-level image behind another filter".to_string(),
                other => format!("filter {} isn't supported", String::from_utf8_lossy(other)),
            };
            return Err(unsupported(&what));
        }
        if bilevel.is_some() && (bpc != 1 || n != 1) {
            return Err(unsupported("a bi-level codec on an image that isn't one bit per pixel"));
        }
        let codec = if filters.iter().any(|f| codec_of(f) == Some(Codec::Jpeg)) { Codec::Jpeg } else { Codec::Lossless };
        let data = match codec {
            _ if bilevel.as_deref() == Some(b"JBIG2Decode") => decode_jbig2(doc, d, &s.raw, w, h)?,
            _ if bilevel.is_some() => decode_ccitt(doc, d, &s.raw, w, h)?,
            Codec::Jpeg => {
                if filters.len() != 1 {
                    return Err(unsupported("a JPEG behind another filter"));
                }
                if n == 4 { decode_cmyk_jpeg(&s.raw, w, h)? } else { decode_jpeg(&s.raw, w, h, n)? }
            }
            Codec::Jpx | Codec::Lossless => {
                let bytes = (w * n * bpc as usize).div_ceil(8) * h;
                let raw = s.decoded_within(bytes.saturating_add(1 << 16)).map_err(|e| unsupported(&e.to_string()))?;
                unpack(&raw, w, h, n, bpc as usize).ok_or_else(|| unsupported("its data is incomplete"))?
            }
        };
        let bpc: u8 = if codec == Codec::Jpeg || bpc == 16 { 8 } else { bpc as u8 };
        Ok(Self::with_decode(doc, d, w, h, n, bpc, data, model, codec))
    }

    /// The raster of decoded samples, with `d`'s `/Decode` array (when it fits) giving what each
    /// raw value stands for.
    #[allow(clippy::too_many_arguments)]
    fn with_decode(doc: &Document, d: &Dict, w: usize, h: usize, n: usize, bpc: u8, data: Vec<u8>, model: Model, codec: Codec) -> Raster {
        let max = f32::from(((1u16 << bpc) - 1) as u8);
        // The decode array: per channel, the value raw 0 and raw max stand for.
        let default = if matches!(model, Model::Indexed(_)) { (0.0, max) } else { (0.0, 1.0) };
        let decode: Vec<f32> = d
            .get(b"Decode")
            .map(|v| doc.resolve(v))
            .and_then(|v| v.as_array().map(|a| a.iter().filter_map(|x| doc.resolve(x).as_f64()).map(|x| x as f32).collect()))
            .unwrap_or_default();
        let lut: Vec<Vec<f32>> = (0..n)
            .map(|c| {
                let (lo, hi) = match (decode.get(2 * c), decode.get(2 * c + 1)) {
                    (Some(lo), Some(hi)) if lo.is_finite() && hi.is_finite() && decode.len() == 2 * n => (*lo, *hi),
                    _ => default,
                };
                (0..=max as usize).map(|v| lo + v as f32 / max.max(1.0) * (hi - lo)).collect()
            })
            .collect();
        let model = match model {
            // Decode [1 0] makes 1 the painting value of a mask.
            Model::Stencil { .. } => Model::Stencil { paint: if lut.first().and_then(|l| l.first()).is_some_and(|v| *v > 0.5) { 1 } else { 0 } },
            m => m,
        };
        Raster { w, h, n, bpc, data, model, codec, lut }
    }

    /// Decode a JPEG 2000 image XObject (ISO 32000-2 §7.4.9): its colour space is the
    /// dictionary's when it has one, else the codestream's; a palette is resolved to colours
    /// unless the dictionary's colour space is the palette (`/Indexed`).
    fn load_jpx(doc: &Document, s: &Stream, w: usize, h: usize) -> Result<Raster, EditError> {
        let d = &s.dict;
        let given = d.get(b"ColorSpace").map(|cs| model_of(doc, cs, 0)).transpose()?;
        let indexed = matches!(given, Some((Model::Indexed(_), _)));
        let settings = hayro_jpeg2000::DecodeSettings { resolve_palette_indices: !indexed, ..Default::default() };
        let image = hayro_jpeg2000::Image::new(&s.raw, &settings).map_err(|e| unsupported(&format!("its JPEG 2000 data can't be read ({e:?})")))?;
        if image.width() as usize != w || image.height() as usize != h {
            return Err(unsupported("its JPEG 2000 data is a different size than the image says"));
        }
        let channels = usize::from(image.color_space().num_channels());
        let alpha = image.has_alpha();
        let smask_in_data = d.get(b"SMaskInData").map(|v| doc.resolve(v)).and_then(|v| v.as_int()).unwrap_or(0);
        if alpha && smask_in_data != 0 {
            return Err(unsupported("a JPEG 2000 image whose transparency is in its own data"));
        }
        let own = match image.color_space() {
            hayro_jpeg2000::ColorSpace::Gray => Some(Model::Gray),
            hayro_jpeg2000::ColorSpace::RGB => Some(Model::Rgb),
            hayro_jpeg2000::ColorSpace::CMYK => Some(Model::Cmyk),
            other => match other.num_channels() {
                1 => Some(Model::Gray),
                3 => Some(Model::Rgb),
                4 => Some(Model::Cmyk),
                _ => None,
            },
        };
        let (model, n) = match given {
            Some((m, n)) if n == channels => (m, n),
            Some(_) => return Err(unsupported("its JPEG 2000 data has a different number of colours than its colour space")),
            None => (own.ok_or_else(|| unsupported("its JPEG 2000 colour space"))?, channels),
        };
        let stride = channels + usize::from(alpha);
        if (w as u64).saturating_mul(h as u64).saturating_mul(stride as u64) > MAX_BYTES {
            return Err(unsupported("it is too large"));
        }
        let decoded = image.decode().map_err(|e| unsupported(&format!("its JPEG 2000 data can't be read ({e:?})")))?;
        let mut data: Vec<u8> = if alpha { decoded.chunks(stride).flat_map(|px| px.iter().take(channels).copied()).collect() } else { decoded };
        // Samples come scaled to 8 bits; palette indexes of fewer bits are indexes again.
        let depth = image.original_bit_depth();
        if indexed && (1..8).contains(&depth) {
            let top = f32::from((1u16 << depth) as u8 - 1);
            for v in &mut data {
                *v = (f32::from(*v) * top / 255.0).round() as u8;
            }
        }
        if data.len() != w * h * n {
            return Err(unsupported("its JPEG 2000 data is incomplete"));
        }
        Ok(Self::with_decode(doc, d, w, h, n, 8, data, model, Codec::Jpx))
    }

    /// Whether the image looks photographic (many lightness levels), so a lossy codec suits it.
    fn photographic(&self) -> bool {
        let mut seen = [false; 256];
        let every = (self.w * self.h / 65_536).max(1);
        for p in (0..self.w * self.h).step_by(every) {
            seen[self.lum(p).round().clamp(0.0, 255.0) as usize] = true;
        }
        seen.iter().filter(|s| **s).count() >= 64
    }

    /// A raster from samples, with the default decode array.
    #[cfg(test)]
    pub fn for_tests(w: usize, h: usize, n: usize, bpc: u8, data: Vec<u8>, model: Model, codec: Codec) -> Raster {
        let max = ((1u16 << bpc) - 1) as usize;
        let indexed = matches!(model, Model::Indexed(_));
        let lut = (0..n).map(|_| (0..=max).map(|v| if indexed { v as f32 } else { v as f32 / max as f32 }).collect()).collect();
        Raster { w, h, n, bpc, data, model, codec, lut }
    }

    fn component(&self, c: usize, raw: u8) -> f32 {
        self.lut.get(c).and_then(|l| l.get(usize::from(raw))).copied().unwrap_or(0.0)
    }

    /// The colour of pixel `p` (`y * w + x`) as RGB 0–255.
    pub fn rgb(&self, p: usize) -> [f32; 3] {
        let at = p * self.n;
        let raw = |c: usize| self.data.get(at + c).copied().unwrap_or(0);
        let unit = |c: usize| self.component(c, raw(c)).clamp(0.0, 1.0);
        let v = match &self.model {
            Model::Gray => [unit(0); 3],
            Model::Rgb => [unit(0), unit(1), unit(2)],
            Model::Cmyk => cmyk_rgb(unit(0), unit(1), unit(2), unit(3)),
            Model::Tint => [1.0 - unit(0); 3],
            Model::Indexed(palette) => {
                let i = self.component(0, raw(0)).round().max(0.0) as usize;
                return palette.get(i).or(palette.last()).map_or([0.0; 3], |c| c.map(f32::from));
            }
            Model::Stencil { paint } => {
                if raw(0) == *paint {
                    [0.0; 3]
                } else {
                    [1.0; 3]
                }
            }
        };
        v.map(|x| x * 255.0)
    }

    /// The raw samples that come closest to colour `rgb` (0–255), for ink no pixel shows any
    /// more: per channel the sample whose decoded value is nearest (CMYK from the colour's
    /// complement and black), the palette entry nearest, or the mask's painted value for a dark
    /// colour.
    pub fn raw_for(&self, rgb: [f32; 3]) -> Vec<u8> {
        let unit = rgb.map(|v| (v / 255.0).clamp(0.0, 1.0));
        let lum = 0.299 * unit[0] + 0.587 * unit[1] + 0.114 * unit[2];
        let nearest = |c: usize, target: f32| -> u8 {
            (0..=self.max()).min_by(|a, b| (self.component(c, *a) - target).abs().total_cmp(&(self.component(c, *b) - target).abs())).unwrap_or(0)
        };
        match &self.model {
            Model::Gray => vec![nearest(0, lum)],
            Model::Rgb => (0..3).map(|c| nearest(c, unit[c])).collect(),
            Model::Tint => vec![nearest(0, 1.0 - lum)],
            Model::Cmyk => {
                let k = 1.0 - unit.iter().copied().fold(0.0, f32::max);
                let ink = |v: f32| if k < 0.999 { (1.0 - v - k) / (1.0 - k) } else { 0.0 };
                [ink(unit[0]), ink(unit[1]), ink(unit[2]), k].iter().enumerate().map(|(c, t)| nearest(c, *t)).collect()
            }
            Model::Indexed(palette) => {
                let dist = |v: u8| {
                    let i = self.component(0, v).round().max(0.0) as usize;
                    palette.get(i).map_or(f32::MAX, |p| (0..3).map(|k| (f32::from(p[k]) - rgb[k]).powi(2)).sum())
                };
                vec![(0..=self.max()).min_by(|a, b| dist(*a).total_cmp(&dist(*b))).unwrap_or(0)]
            }
            Model::Stencil { paint } => vec![if lum < 0.5 { *paint } else { u8::from(*paint == 0) }],
        }
    }

    /// The lightness (luma, 0–255) of pixel `p`.
    pub fn lum(&self, p: usize) -> f32 {
        let [r, g, b] = self.rgb(p);
        0.299 * r + 0.587 * g + 0.114 * b
    }

    /// Whether samples are amounts on a scale (so averaging them makes sense), not palette
    /// indexes or mask bits.
    pub fn continuous(&self) -> bool {
        !matches!(self.model, Model::Indexed(_) | Model::Stencil { .. }) && self.bpc >= 4
    }

    /// The largest raw sample value.
    pub fn max(&self) -> u8 {
        ((1u16 << self.bpc) - 1) as u8
    }

    /// The image encoded again, with `old`'s dictionary (size, colour space, `/Decode`, masks
    /// and every other entry kept) and a new filter.
    pub fn encode(&self, old: &Dict) -> Result<Stream, EditError> {
        let mut d = old.clone();
        for k in [&b"Filter"[..], b"DecodeParms", b"Length", b"DL"] {
            d.remove(k);
        }
        d.set(b"BitsPerComponent".to_vec(), Object::Int(i64::from(self.bpc)));
        d.remove(b"SMaskInData");
        // A JPEG 2000 image may leave its colour space to the codestream; the new data can't.
        if d.get(b"ColorSpace").is_none() && !matches!(self.model, Model::Stencil { .. }) {
            let cs = match self.model {
                Model::Rgb => "DeviceRGB",
                Model::Cmyk => "DeviceCMYK",
                _ => "DeviceGray",
            };
            d.set(b"ColorSpace".to_vec(), Object::name(cs));
        }
        let lossy = match self.codec {
            Codec::Jpeg => matches!(self.model, Model::Gray | Model::Rgb | Model::Tint),
            Codec::Jpx => matches!(self.model, Model::Gray | Model::Rgb) && self.photographic(),
            Codec::Lossless => false,
        };
        if lossy && matches!(self.n, 1 | 3) {
            let mut out = Vec::new();
            let ty = if self.n == 1 { image::ExtendedColorType::L8 } else { image::ExtendedColorType::Rgb8 };
            let (w, h) = (
                u32::try_from(self.w).map_err(|_| unsupported("it is too wide"))?,
                u32::try_from(self.h).map_err(|_| unsupported("it is too tall"))?,
            );
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
                .encode(&self.data, w, h, ty)
                .map_err(|e| EditError::Invalid(format!("the edited image could not be written: {e}")))?;
            d.set(b"Filter".to_vec(), Object::name("DCTDecode"));
            return Ok(Stream::from_raw(d, out));
        }
        let packed = pack(&self.data, self.w, self.h, self.n, usize::from(self.bpc));
        // Bi-level and other packed samples gain nothing from a PNG predictor (the row filters
        // work on bytes of eight pixels): plain Flate is as small, and quicker to write and to
        // draw (a 300 dpi page renders in 82 ms instead of 108).
        if self.bpc < 8 {
            d.set(b"Filter".to_vec(), Object::name("FlateDecode"));
            return Ok(Stream::from_raw(d, pdfcraft_filters::encode_flate(&packed)));
        }
        let params = pdfcraft_filters::Params {
            predictor: 15,
            colors: self.n as i64,
            bits_per_component: i64::from(self.bpc),
            columns: self.w as i64,
            early_change: 1,
        };
        let raw = pdfcraft_filters::encode(&pdfcraft_filters::Filter::Flate, &params, &packed)
            .map_err(|e| EditError::Invalid(format!("the edited image could not be written: {e}")))?;
        let mut parms = Dict::new();
        parms.set(b"Predictor".to_vec(), Object::Int(15));
        parms.set(b"Colors".to_vec(), Object::Int(self.n as i64));
        parms.set(b"BitsPerComponent".to_vec(), Object::Int(i64::from(self.bpc)));
        parms.set(b"Columns".to_vec(), Object::Int(self.w as i64));
        d.set(b"Filter".to_vec(), Object::name("FlateDecode"));
        d.set(b"DecodeParms".to_vec(), Object::Dict(parms));
        Ok(Stream::from_raw(d, raw))
    }
}

/// Collects decoded bi-level pixels as samples (one byte each, 0 or 1).
struct Bits {
    out: Vec<u8>,
    /// The sample a white pixel becomes.
    white: u8,
    row: usize,
    w: usize,
    h: usize,
}

impl Bits {
    fn new(w: usize, h: usize, white: u8) -> Bits {
        Bits { out: Vec::with_capacity(w.saturating_mul(h)), white, row: 0, w, h }
    }

    fn push(&mut self, white: bool, count: usize) {
        // Rows are padded or cut to the image's width; rows past its height are dropped.
        let room = (self.row + 1).saturating_mul(self.w).saturating_sub(self.out.len());
        if self.row >= self.h {
            return;
        }
        let v = if white { self.white } else { 1 - self.white };
        self.out.extend(std::iter::repeat_n(v, count.min(room)));
    }

    fn end_row(&mut self) {
        if self.row >= self.h {
            return;
        }
        let want = (self.row + 1) * self.w;
        if self.out.len() < want {
            let v = self.white;
            self.out.resize(want, v);
        }
        self.row += 1;
    }

    /// The image, when every row was decoded.
    fn finish(self) -> Option<Vec<u8>> {
        (self.out.len() == self.w * self.h).then_some(self.out)
    }
}

impl hayro_ccitt::Decoder for Bits {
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

/// JBIG2 pixels are pushed as black or not.
struct Jbig2Bits(Bits);

impl hayro_jbig2::Decoder for Jbig2Bits {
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

/// The `/DecodeParms` of a stream with one filter.
fn parms(doc: &Document, d: &Dict) -> Dict {
    let p = d.get(b"DecodeParms").map(|p| doc.resolve(p));
    match p.as_deref() {
        Some(Object::Dict(p)) => p.clone(),
        Some(Object::Array(a)) => a.first().map(|p| doc.resolve(p)).and_then(|p| p.as_dict().cloned()).unwrap_or_default(),
        _ => Dict::new(),
    }
}

/// Decode CCITT fax data (ISO 32000-2 §7.4.6): samples 1 for white, unless `/BlackIs1`.
fn decode_ccitt(doc: &Document, d: &Dict, raw: &[u8], w: usize, h: usize) -> Result<Vec<u8>, EditError> {
    let p = parms(doc, d);
    let int = |k: &[u8], default: i64| p.get(k).map(|v| doc.resolve(v)).and_then(|v| v.as_int()).unwrap_or(default);
    let flag = |k: &[u8], default: bool| match p.get(k).map(|v| doc.resolve(v)).as_deref() {
        Some(Object::Bool(b)) => *b,
        _ => default,
    };
    let k = int(b"K", 0);
    let columns = int(b"Columns", 1728);
    if usize::try_from(columns).ok() != Some(w) {
        return Err(unsupported("its CCITT data is a different width than the image"));
    }
    let settings = hayro_ccitt::DecodeSettings {
        columns: u32::try_from(w).map_err(|_| unsupported("it is too wide"))?,
        rows: u32::try_from(h).map_err(|_| unsupported("it is too tall"))?,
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
    let mut bits = Bits::new(w, h, white);
    let mut ctx = hayro_ccitt::DecoderContext::new(settings);
    hayro_ccitt::decode(raw, &mut bits, &mut ctx).map_err(|e| unsupported(&format!("its CCITT data can't be read ({e})")))?;
    bits.finish().ok_or_else(|| unsupported("its CCITT data is incomplete"))
}

/// Decode JBIG2 data (ISO 32000-2 §7.4.7), with its global segments: samples 1 for white.
fn decode_jbig2(doc: &Document, d: &Dict, raw: &[u8], w: usize, h: usize) -> Result<Vec<u8>, EditError> {
    let p = parms(doc, d);
    let globals = match p.get(b"JBIG2Globals").map(|g| doc.resolve(g)).as_deref() {
        Some(Object::Stream(s)) => Some(s.decoded_within(MAX_BYTES as usize).map_err(|_| unsupported("its JBIG2 globals can't be read"))?),
        _ => None,
    };
    let image =
        hayro_jbig2::Image::new_embedded(raw, globals.as_deref()).map_err(|e| unsupported(&format!("its JBIG2 data can't be read ({e:?})")))?;
    if image.width() as usize != w || (image.height() as usize) < h {
        return Err(unsupported("its JBIG2 data is a different size than the image says"));
    }
    let mut bits = Jbig2Bits(Bits::new(w, h, 1));
    image.decode(&mut bits).map_err(|e| unsupported(&format!("its JBIG2 data can't be read ({e:?})")))?;
    bits.0.finish().ok_or_else(|| unsupported("its JBIG2 data is incomplete"))
}

/// Decode a CMYK JPEG to its raw CMYK samples (as stored; `/Decode` says what they mean, as
/// Adobe's inverted CMYK JPEGs need).
fn decode_cmyk_jpeg(raw: &[u8], w: usize, h: usize) -> Result<Vec<u8>, EditError> {
    let options = zune_core::options::DecoderOptions::default()
        .jpeg_set_out_colorspace(zune_core::colorspace::ColorSpace::CMYK)
        .set_max_width(w)
        .set_max_height(h);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(raw), options);
    let data = dec.decode().map_err(|e| unsupported(&format!("its JPEG data can't be read ({e:?})")))?;
    if dec.output_colorspace() != Some(zune_core::colorspace::ColorSpace::CMYK) || data.len() != w * h * 4 {
        return Err(unsupported("its JPEG data is not CMYK as its colour space says"));
    }
    Ok(data)
}

fn decode_jpeg(raw: &[u8], w: usize, h: usize, n: usize) -> Result<Vec<u8>, EditError> {
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(raw), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_BYTES.saturating_mul(2));
    limits.max_image_width = u32::try_from(w).ok();
    limits.max_image_height = u32::try_from(h).ok();
    reader.limits(limits);
    let img = reader.decode().map_err(|e| unsupported(&format!("its JPEG data can't be read ({e})")))?;
    if img.width() as usize != w || img.height() as usize != h {
        return Err(unsupported("its JPEG data is a different size than the image says"));
    }
    Ok(if n == 1 { img.into_luma8().into_raw() } else { img.into_rgb8().into_raw() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_unpack_and_pack_at_every_depth() {
        for bpc in [1usize, 2, 4, 8] {
            let (w, h, n) = (5, 3, 1);
            let max = ((1u16 << bpc) - 1) as u8;
            let samples: Vec<u8> = (0..w * h * n).map(|i| (i as u8 * 7) % (max.max(1))).collect();
            let packed = pack(&samples, w, h, n, bpc);
            assert_eq!(packed.len(), (w * n * bpc).div_ceil(8) * h);
            assert_eq!(unpack(&packed, w, h, n, bpc).unwrap(), samples, "{bpc}");
        }
        // Short data is refused, not padded.
        assert!(unpack(&[0u8; 3], 4, 4, 1, 8).is_none());
        // 16-bit keeps the high byte.
        assert_eq!(unpack(&[0x12, 0x34, 0xAB, 0xCD], 2, 1, 1, 16).unwrap(), [0x12, 0xAB]);
    }
}
