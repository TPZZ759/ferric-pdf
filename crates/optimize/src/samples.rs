//! Direct decode/encode of 8-bit greyscale and RGB PDF image XObjects for in-place scan cleanup.
//! Preserves all other image dictionary entries (SMask, Interpolate, etc.) and page content streams
//! (including existing invisible OCR text layers, comments, links and form fields).

use pdfcraft_cos::{Document, ObjRef, Object, Stream};

use crate::Compression;
use crate::images::{components_of, image_stream_from, is_dct_stream, is_identity_decode_array, max_image_pixels, pixels_of};

/// A decoded 8-bit grey (`channels == 1`) or RGB (`channels == 3`) PDF image XObject.
#[derive(Clone, Debug)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub channels: usize,
    pub was_dct: bool,
    pub pixels: Vec<u8>,
}

/// Decode an 8-bit Grey or RGB image XObject (`obj`) in `doc`, or return `None` when the image
/// uses an unsupported colour space (CMYK, Indexed), compression (JPEG 2000, JBIG2, CCITT), mask,
/// non-identity decode array, or exceeds the pixel cap.
pub fn decode_samples(doc: &Document, obj: ObjRef) -> Option<DecodedImage> {
    let raw = doc.get(obj);
    let Object::Stream(s) = &*raw else { return None };
    let d = &s.dict;
    if d.name(b"Subtype") != Some(b"Image") {
        return None;
    }
    if d.int(b"BitsPerComponent") != Some(8) {
        return None;
    }
    let channels = components_of(doc, d.get(b"ColorSpace")?)?;
    if d.get(b"Decode").is_some_and(|a| !is_identity_decode_array(doc, a, channels))
        || d.contains(b"Mask")
        || d.name(b"ImageMask").is_some()
        || matches!(d.get(b"ImageMask"), Some(Object::Bool(true)))
    {
        return None;
    }
    let was_dct = is_dct_stream(s)?;
    let (width, height) = (u32::try_from(d.int(b"Width")?).ok()?, u32::try_from(d.int(b"Height")?).ok()?);
    if width == 0 || height == 0 || (width as u64).saturating_mul(height as u64) > max_image_pixels() {
        return None;
    }
    let pixels = pixels_of(s, channels)?;
    Some(DecodedImage { width, height, channels, was_dct, pixels })
}

/// Write cleaned 8-bit samples (`out_channels` = 1 or 3) back into image object `obj` in place.
/// JPEG inputs stay JPEG (quality 90) unless `lossless` is requested (e.g. crisp Black & White
/// scans where JPEG would introduce ringing); lossless inputs stay Flate.
pub fn encode_samples(
    doc: &mut Document,
    obj: ObjRef,
    width: u32,
    height: u32,
    pixels: &[u8],
    out_channels: usize,
    was_dct: bool,
    lossless: bool,
) -> Option<()> {
    if !matches!(out_channels, 1 | 3) || (width as usize).checked_mul(height as usize)?.checked_mul(out_channels)? != pixels.len() {
        return None;
    }
    let old_dict = {
        let raw = doc.get(obj);
        let Object::Stream(s) = &*raw else { return None };
        s.dict.clone()
    };
    let mut dict = old_dict;
    let old_channels = components_of(doc, dict.get(b"ColorSpace")?).unwrap_or(out_channels);
    if out_channels != old_channels {
        let cs = if out_channels == 1 { "DeviceGray" } else { "DeviceRGB" };
        dict.set(b"ColorSpace".to_vec(), Object::name(cs));
    }
    let compression = if lossless || !was_dct { Compression::Flate } else { Compression::Jpeg(90) };
    let stream: Stream = image_stream_from(&dict, pixels, out_channels, width, height, compression, was_dct)?;
    doc.set(obj, Object::Stream(stream));
    Some(())
}
