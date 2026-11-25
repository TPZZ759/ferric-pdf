//! System clipboard image exchange and drag-and-drop image placement helpers.
//!
//! Enables copying PDF images directly onto the OS clipboard (`Ctrl+C` into Word/Outlook/PowerPoint),
//! pasting clipboard screenshots directly onto PDF pages, and cleanly placing dropped image files.

use std::path::Path;

/// Supported raster image file extensions for drag-and-drop and file import.
pub const SUPPORTED_IMAGE_EXTENSIONS: [&str; 11] = ["png", "jpg", "jpeg", "webp", "tif", "tiff", "gif", "bmp", "jp2", "j2k", "jpx"];

/// Maximum fraction of page width or height a newly dropped/pasted image may occupy.
const DROP_MAX_PAGE_FRACTION: f64 = 0.60;

/// Encode tightly packed 8-bit `RGBA` pixels (`width * height * 4` bytes) into PNG bytes.
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    validate_rgba(width, height, rgba)?;
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| format!("couldn't write PNG header: {e}"))?;
    writer.write_image_data(rgba).map_err(|e| format!("couldn't encode PNG pixels: {e}"))?;
    writer.finish().map_err(|e| format!("couldn't finish PNG stream: {e}"))?;
    Ok(out)
}

fn validate_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<usize, String> {
    if width == 0 || height == 0 {
        return Err("image dimensions must be non-zero".to_owned());
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "image dimensions overflow memory size".to_owned())?;
    if rgba.len() != expected {
        return Err(format!("RGBA buffer length mismatch: expected {expected} bytes for {width}x{height}, got {}", rgba.len()));
    }
    Ok(expected)
}

/// Read an image from the system clipboard and encode it as PNG bytes (`Ok(Some((name, png)))`).
///
/// Returns `Ok(None)` when the clipboard currently holds no image (e.g. empty or plain text).
pub fn read_clipboard_image_png() -> Result<Option<(String, Vec<u8>)>, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("system clipboard unavailable: {e}"))?;
        match clipboard.get_image() {
            Ok(img) => {
                let width = u32::try_from(img.width).map_err(|_| "clipboard image width exceeds u32".to_owned())?;
                let height = u32::try_from(img.height).map_err(|_| "clipboard image height exceeds u32".to_owned())?;
                let png_bytes = encode_rgba_to_png(width, height, img.bytes.as_ref())?;
                Ok(Some(("Clipboard.png".to_owned(), png_bytes)))
            }
            Err(arboard::Error::ContentNotAvailable) => Ok(None),
            Err(e) => Err(format!("couldn't read clipboard image: {e}")),
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        Ok(None)
    }
}

/// Write an 8-bit `RGBA` bitmap directly onto the OS clipboard so the user can paste a PDF image
/// into external apps (Word, Outlook, PowerPoint, Slack, etc.).
pub fn write_clipboard_image_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    validate_rgba(width, height, rgba)?;
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("system clipboard unavailable: {e}"))?;
        let data = arboard::ImageData { width: width as usize, height: height as usize, bytes: std::borrow::Cow::Borrowed(rgba) };
        clipboard.set_image(data).map_err(|e| format!("couldn't copy image to clipboard: {e}"))
    }
    #[cfg(target_arch = "wasm32")]
    {
        Err("copying images to the system clipboard requires the desktop app".to_owned())
    }
}

/// Return `true` when `path` has a supported raster image file extension (case-insensitive).
pub fn is_supported_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| SUPPORTED_IMAGE_EXTENSIONS.iter().any(|allowed| ext.eq_ignore_ascii_case(allowed)))
}

/// Compute `[x0, y0, x1, y1]` in page points for a dropped or pasted image centred at `drop_view_pt`.
///
/// The placed rectangle fits cleanly within 60% of `page_w` and 60% of `page_h` while preserving the
/// exact aspect ratio of `img_w × img_h`, never upscales small images past 1 pt per pixel, and clamps
/// inside `[0, page_w] × [0, page_h]`.
pub fn fit_dropped_image_rect(img_w: u32, img_h: u32, drop_view_pt: [f64; 2], page_w: f64, page_h: f64) -> [f64; 4] {
    let pw = if page_w.is_finite() && page_w > 1.0 { page_w } else { 612.0 };
    let ph = if page_h.is_finite() && page_h > 1.0 { page_h } else { 792.0 };
    let max_w = (pw * DROP_MAX_PAGE_FRACTION).max(1.0);
    let max_h = (ph * DROP_MAX_PAGE_FRACTION).max(1.0);

    let (nat_w, nat_h) = if img_w > 0 && img_h > 0 { (f64::from(img_w), f64::from(img_h)) } else { (144.0, 144.0) };
    let scale = (max_w / nat_w).min(max_h / nat_h).min(1.0);
    let placed_w = (nat_w * scale).min(pw);
    let placed_h = (nat_h * scale).min(ph);

    let cx = if drop_view_pt[0].is_finite() { drop_view_pt[0] } else { pw * 0.5 };
    let cy = if drop_view_pt[1].is_finite() { drop_view_pt[1] } else { ph * 0.5 };

    let x0 = (cx - placed_w * 0.5).clamp(0.0, (pw - placed_w).max(0.0));
    let y0 = (cy - placed_h * 0.5).clamp(0.0, (ph - placed_h).max(0.0));
    [x0, y0, x0 + placed_w, y0 + placed_h]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_rgba_to_png_produces_valid_png_and_rejects_bad_buffers() {
        // 2x2 RGBA test pattern.
        let rgba: [u8; 16] = [
            255, 0, 0, 255, // red
            0, 255, 0, 255, // green
            0, 0, 255, 255, // blue
            255, 255, 255, 128, // translucent white
        ];
        let encoded = encode_rgba_to_png(2, 2, &rgba).expect("valid PNG");
        // Verify PNG magic signature.
        assert_eq!(&encoded[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);

        // Decode round-trip via `png` crate to verify exact pixels.
        let decoder = png::Decoder::new(std::io::Cursor::new(&encoded));
        let mut reader = decoder.read_info().expect("read PNG header");
        let mut buf = vec![0u8; reader.output_buffer_size().expect("output buffer size")];
        let info = reader.next_frame(&mut buf).expect("decode frame");
        assert_eq!((info.width, info.height), (2, 2));
        assert_eq!(&buf[..info.buffer_size()], &rgba);

        // Reject zero dimensions and wrong lengths.
        assert!(encode_rgba_to_png(0, 2, &[]).is_err());
        assert!(encode_rgba_to_png(2, 0, &[]).is_err());
        assert!(encode_rgba_to_png(2, 2, &[0u8; 12]).is_err());
        assert!(write_clipboard_image_rgba(0, 2, &[]).is_err());
        assert!(write_clipboard_image_rgba(2, 2, &[0u8; 8]).is_err());
    }

    #[test]
    fn supported_image_path_matches_all_formats_case_insensitively() {
        for name in [
            "photo.png",
            "SCAN.JPG",
            "Portrait.Jpeg",
            "diagram.WebP",
            "fax.tif",
            "archive.TIFF",
            "badge.gif",
            "bitmap.BMP",
            "medical.jp2",
            "stream.j2k",
            "extended.JPX",
        ] {
            assert!(is_supported_image_path(Path::new(name)), "expected {name} to be supported");
        }
        for rejected in ["document.pdf", "notes.txt", "vector.svg", "no_extension", ".png"] {
            assert!(!is_supported_image_path(Path::new(rejected)), "expected {rejected} to be rejected");
        }
    }

    #[test]
    fn fit_dropped_image_rect_scales_preserves_aspect_and_clamps_to_page() {
        let (pw, ph) = (612.0, 792.0); // US Letter

        // Large 16:9 image dropped at page centre -> fits within 60% width & height with exact 16:9 ratio.
        let r_wide = fit_dropped_image_rect(1920, 1080, [306.0, 396.0], pw, ph);
        let w = r_wide[2] - r_wide[0];
        let h = r_wide[3] - r_wide[1];
        assert!((w - pw * 0.60).abs() < 1e-6);
        assert!(h <= ph * 0.60 + 1e-6);
        assert!(((w / h) - (1920.0 / 1080.0)).abs() < 1e-6);
        assert!(((r_wide[0] + r_wide[2]) * 0.5 - 306.0).abs() < 1e-6);
        assert!(((r_wide[1] + r_wide[3]) * 0.5 - 396.0).abs() < 1e-6);

        // Tall portrait image -> constrained by 60% height.
        let r_tall = fit_dropped_image_rect(800, 2000, [306.0, 396.0], pw, ph);
        let tw = r_tall[2] - r_tall[0];
        let th = r_tall[3] - r_tall[1];
        assert!((th - ph * 0.60).abs() < 1e-6);
        assert!(((tw / th) - 0.4).abs() < 1e-6);

        // Small logo -> stays 1:1 (not upscaled) and clamps inside page when dropped near corner.
        let r_small = fit_dropped_image_rect(120, 80, [10.0, 15.0], pw, ph);
        assert!((r_small[2] - r_small[0] - 120.0).abs() < 1e-6);
        assert!((r_small[3] - r_small[1] - 80.0).abs() < 1e-6);
        assert!(r_small[0] >= 0.0 && r_small[1] >= 0.0 && r_small[2] <= pw && r_small[3] <= ph);

        // Drop near bottom-right clamps inside page without altering size.
        let r_br = fit_dropped_image_rect(120, 80, [610.0, 790.0], pw, ph);
        assert!((r_br[2] - pw).abs() < 1e-6);
        assert!((r_br[3] - ph).abs() < 1e-6);
        assert!((r_br[2] - r_br[0] - 120.0).abs() < 1e-6);
        assert!((r_br[3] - r_br[1] - 80.0).abs() < 1e-6);
    }
}
