//! The decoded-image cache of the page renderer.
//!
//! Decoding an image XObject (JBIG2, CCITT, JPEG 2000, a large JPEG or Flate scan) costs far more
//! than drawing it, and a page is rendered again and again with nothing changed: on every zoom
//! step, scroll, tile and thumbnail, and after an unrelated edit. Decoded pixels therefore live
//! in one process-wide, bounded, least-recently-used store ([`ImageStore`]) that every
//! renderer and worker thread shares.
//!
//! A decoded image is keyed by the document it belongs to (a fingerprint of the file's bytes and
//! password), the stream's offset in the file, its dictionary (filters, `/Decode`, `/ColorSpace`,
//! `/SMask`, `/Mask`, ...), its object id, how it is decoded (mask or raster, interpolation,
//! decode resolution) and the render quality (preview or final). A document whose bytes change in
//! any way has another fingerprint, so an edit never sees stale pixels; its unchanged images
//! decode once more under the new fingerprint, and the old ones age out of the store.
//!
//! The store holds [`DEFAULT_IMAGE_CACHE_BYTES`] of pixels and [`DEFAULT_IMAGE_CACHE_ENTRIES`]
//! entries unless `PDFCRAFT_IMAGE_CACHE_MB` (0 switches the cache off) or
//! [`set_image_cache_limits`] says otherwise, so memory stays bounded however many pages and
//! documents are shown. A [`crate::RenderConfig`] can carry a store of its own.

use std::sync::{Arc, Mutex, OnceLock, Weak};

use hayro::hayro_interpret::{DecodedImageCache, ImageStore, content_fingerprint};

pub use hayro::hayro_interpret::ImageStoreStats;

/// Bytes of decoded pixels the shared store keeps by default (256 MB; 64 MB on the web).
#[cfg(not(target_arch = "wasm32"))]
pub const DEFAULT_IMAGE_CACHE_BYTES: usize = 256 << 20;
#[cfg(target_arch = "wasm32")]
pub const DEFAULT_IMAGE_CACHE_BYTES: usize = 64 << 20;
/// Entries the shared store keeps by default.
pub const DEFAULT_IMAGE_CACHE_ENTRIES: usize = 4096;
/// The environment variable that sets the shared store's budget in megabytes (0 = off).
pub const IMAGE_CACHE_ENV: &str = "PDFCRAFT_IMAGE_CACHE_MB";
/// The largest budget the environment variable can ask for (megabytes).
const MAX_ENV_MB: usize = 8192;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn env_budget() -> Option<usize> {
    let mb: usize = std::env::var(IMAGE_CACHE_ENV).ok()?.trim().parse().ok()?;
    Some(mb.min(MAX_ENV_MB) << 20)
}

/// The process-wide store every renderer without a store of its own uses.
pub fn shared_image_store() -> &'static Arc<ImageStore> {
    static STORE: OnceLock<Arc<ImageStore>> = OnceLock::new();
    STORE.get_or_init(|| ImageStore::new(env_budget().unwrap_or(DEFAULT_IMAGE_CACHE_BYTES), DEFAULT_IMAGE_CACHE_ENTRIES))
}

/// Set the shared store's limits (`max_bytes` of decoded pixels, `max_entries` entries). Entries
/// beyond them are evicted at once; zero for either switches the cache off.
pub fn set_image_cache_limits(max_bytes: usize, max_entries: usize) {
    shared_image_store().set_limits(max_bytes, max_entries);
}

/// What the shared store holds and its hit, miss and eviction counters.
pub fn image_cache_stats() -> ImageStoreStats {
    shared_image_store().stats()
}

/// Drop every decoded image from the shared store.
pub fn clear_image_cache() {
    shared_image_store().clear();
}

/// Fingerprints of the files seen lately, by allocation: a document is hashed once however
/// many renderers are made for it (the engine makes one per render in places).
fn file_fingerprint(bytes: &Arc<Vec<u8>>) -> u128 {
    const REMEMBERED: usize = 16;
    static SEEN: Mutex<Vec<(Weak<Vec<u8>>, u128)>> = Mutex::new(Vec::new());
    {
        let mut seen = lock(&SEEN);
        seen.retain(|(weak, _)| weak.strong_count() > 0);
        if let Some((_, fingerprint)) = seen.iter().find(|(weak, _)| weak.upgrade().is_some_and(|other| Arc::ptr_eq(&other, bytes))) {
            return *fingerprint;
        }
    }
    let fingerprint = content_fingerprint(&[bytes.as_slice()]);
    let mut seen = lock(&SEEN);
    if seen.len() >= REMEMBERED {
        seen.remove(0);
    }
    seen.push((Arc::downgrade(bytes), fingerprint));
    fingerprint
}

/// The handle through which renders of the document `bytes` (opened with `password`) reach
/// `store`. `None` for the shared store.
pub(crate) fn document_images(bytes: &Arc<Vec<u8>>, password: Option<&str>, store: Option<&Arc<ImageStore>>) -> DecodedImageCache {
    let store = store.unwrap_or_else(|| shared_image_store());
    let file = file_fingerprint(bytes).to_le_bytes();
    let fingerprint = content_fingerprint(&[&file, password.unwrap_or("").as_bytes()]);
    DecodedImageCache::for_document(store, fingerprint, bytes.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PageRenderer, RenderConfig, RenderRequest, RequestKind};

    const SIDE: usize = 64;

    /// An RGB test image of `SIDE` x `SIDE` pixels: a gradient shifted by `seed`.
    fn rgb(seed: u8) -> Vec<u8> {
        let mut data = Vec::with_capacity(SIDE * SIDE * 3);
        for y in 0..SIDE {
            for x in 0..SIDE {
                data.extend([(x * 4) as u8 ^ seed, (y * 4) as u8, seed.wrapping_mul(37).wrapping_add((x + y) as u8)]);
            }
        }
        data
    }

    fn gray(seed: u8) -> Vec<u8> {
        (0..SIDE * SIDE).map(|i| ((i * 7) as u8).wrapping_add(seed)).collect()
    }

    /// A page of `images` laid out in a grid (each `/Im<n>` an RGB image with a soft mask), with
    /// stream objects numbered from 5 (image, then its mask).
    fn page_of(images: &[(u8, u8)]) -> Vec<u8> {
        let mut content = String::new();
        let mut xobjects = String::new();
        for i in 0..images.len() {
            content.push_str(&format!("q 30 0 0 30 {} {} cm /Im{i} Do Q\n", 5 + (i % 4) * 32, 5 + (i / 4) * 32));
            xobjects.push_str(&format!("/Im{i} {} 0 R ", 5 + i * 2));
        }
        let mut pdf = format!(
            "%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
             3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 140 140] /Contents 4 0 R /Resources << /XObject << {xobjects} >> >> >> endobj\n\
             4 0 obj << /Length {} >> stream\n{content}\nendstream endobj\n",
            content.len()
        )
        .into_bytes();
        for (i, (color, mask)) in images.iter().enumerate() {
            let (n, m) = (5 + i * 2, 6 + i * 2);
            let image = rgb(*color);
            pdf.extend(
                format!(
                    "{n} 0 obj << /Type /XObject /Subtype /Image /Width {SIDE} /Height {SIDE} /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask {m} 0 R /Length {} >> stream\n",
                    image.len()
                )
                .bytes(),
            );
            pdf.extend(image);
            pdf.extend(b"\nendstream endobj\n");
            let alpha = gray(*mask);
            pdf.extend(
                format!(
                    "{m} 0 obj << /Type /XObject /Subtype /Image /Width {SIDE} /Height {SIDE} /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >> stream\n",
                    alpha.len()
                )
                .bytes(),
            );
            pdf.extend(alpha);
            pdf.extend(b"\nendstream endobj\n");
        }
        pdf.extend(b"trailer << /Root 1 0 R >>\n%%EOF");
        pdf
    }

    fn config(store: &Arc<ImageStore>) -> RenderConfig {
        RenderConfig { image_cache: Some(store.clone()), ..Default::default() }
    }

    fn render(bytes: &Arc<Vec<u8>>, store: &Arc<ImageStore>, preview: bool) -> Vec<u8> {
        let mut r = PageRenderer::new(bytes.clone(), config(store));
        let page = r.render(RenderRequest { page: 0, kind: RequestKind::Pixels, tile: None, scale: 2.0, tag: 0, preview });
        assert!(page.error.is_none(), "{:?}", page.error);
        page.rgba.to_vec()
    }

    /// The pixels of a render that decodes everything afresh.
    fn uncached(bytes: &Arc<Vec<u8>>, preview: bool) -> Vec<u8> {
        render(bytes, &ImageStore::new(0, 0), preview)
    }

    #[test]
    fn a_repeated_render_decodes_nothing_and_matches_an_uncached_one() {
        let bytes = Arc::new(page_of(&[(1, 0), (2, 90), (3, 200)]));
        let store = ImageStore::new(DEFAULT_IMAGE_CACHE_BYTES, DEFAULT_IMAGE_CACHE_ENTRIES);
        let first = render(&bytes, &store, false);
        let after_first = store.stats();
        assert_eq!(after_first.hits, 0);
        assert!(after_first.entries >= 3, "the page's images were kept: {after_first:?}");
        let second = render(&bytes, &store, false);
        let after_second = store.stats();
        assert_eq!(after_second.misses, after_first.misses, "the second render decoded nothing: {after_second:?}");
        assert!(after_second.hits >= 3);
        assert_eq!(after_second.bytes, after_first.bytes);
        let reference = uncached(&bytes, false);
        assert_eq!(first, reference, "the first render matches an uncached one");
        assert_eq!(second, reference, "a cached render is pixel-identical to an uncached one");
    }

    #[test]
    fn another_renderer_for_the_same_file_finds_the_images_decoded() {
        let bytes = Arc::new(page_of(&[(4, 10), (5, 20)]));
        let store = ImageStore::new(DEFAULT_IMAGE_CACHE_BYTES, DEFAULT_IMAGE_CACHE_ENTRIES);
        let first = render(&bytes, &store, false);
        let misses = store.stats().misses;
        // The same allocation, and a separate copy of the same bytes.
        let same = render(&bytes, &store, false);
        let copy = render(&Arc::new(bytes.as_ref().clone()), &store, false);
        assert_eq!(store.stats().misses, misses, "no further decode");
        assert_eq!(first, same);
        assert_eq!(first, copy);
        // A preview is its own quality: it decodes by itself and leaves the final entries alone.
        let preview = render(&bytes, &store, true);
        assert_eq!(preview, uncached(&bytes, true));
        assert_eq!(render(&bytes, &store, false), first);
    }

    #[test]
    fn a_changed_stream_is_never_served_stale_pixels() {
        let original = page_of(&[(1, 50), (2, 60)]);
        let store = ImageStore::new(DEFAULT_IMAGE_CACHE_BYTES, DEFAULT_IMAGE_CACHE_ENTRIES);
        let a = Arc::new(original.clone());
        let before = render(&a, &store, false);
        // One byte inside the first image's pixels, then one inside its soft mask.
        for needle in [&rgb(1)[..16], &gray(50)[..16]] {
            let at = original.windows(needle.len()).position(|w| w == needle).expect("the stream is in the file");
            let mut edited = original.clone();
            edited[at + 5] ^= 0xff;
            let b = Arc::new(edited);
            let after = render(&b, &store, false);
            assert_ne!(after, before, "the edit shows");
            assert_eq!(after, uncached(&b, false), "an edited file renders as if nothing were cached");
            // The original is still served from its own entries.
            assert_eq!(render(&a, &store, false), before);
        }
    }

    #[test]
    fn the_store_stays_within_its_limits() {
        let images: Vec<(u8, u8)> = (0..8).map(|i| (i as u8 * 11 + 1, i as u8 * 5)).collect();
        let bytes = Arc::new(page_of(&images));
        // Room for about four of the eight images with their masks, and never more than five entries.
        let (max_bytes, max_entries) = (4 * (SIDE * SIDE * 4) + 8 * 1024, 5);
        let store = ImageStore::new(max_bytes, max_entries);
        let reference = uncached(&bytes, false);
        for _ in 0..3 {
            assert_eq!(render(&bytes, &store, false), reference, "evictions never change the picture");
            let stats = store.stats();
            assert!(stats.bytes <= max_bytes, "{stats:?}");
            assert!(stats.entries <= max_entries, "{stats:?}");
        }
        assert!(store.stats().evictions > 0, "{:?}", store.stats());
        store.set_limits(0, 0);
        assert_eq!(store.stats().entries, 0);
        assert_eq!(store.stats().bytes, 0);
        assert_eq!(render(&bytes, &store, false), reference);
        assert_eq!(store.stats().entries, 0, "a store of no bytes keeps nothing");
    }

    #[test]
    fn renderers_on_several_threads_share_one_store() {
        let images: Vec<(u8, u8)> = (0..6).map(|i| (i as u8 * 13 + 3, i as u8 * 9)).collect();
        let bytes = Arc::new(page_of(&images));
        let store = ImageStore::new(DEFAULT_IMAGE_CACHE_BYTES, DEFAULT_IMAGE_CACHE_ENTRIES);
        let reference = uncached(&bytes, false);
        std::thread::scope(|scope| {
            let jobs: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        let mut last = Vec::new();
                        for _ in 0..3 {
                            last = render(&bytes, &store, false);
                        }
                        last
                    })
                })
                .collect();
            for job in jobs {
                assert_eq!(job.join().expect("the render thread finished"), reference);
            }
        });
        let stats = store.stats();
        assert!(stats.hits > 0, "{stats:?}");
        assert!(stats.entries <= 12, "one entry per decoded stream, whatever the threads: {stats:?}");
    }

    #[test]
    fn the_default_configuration_renders_through_the_shared_store() {
        let before = image_cache_stats();
        let bytes = Arc::new(page_of(&[(7, 7)]));
        let mut r = PageRenderer::new(bytes.clone(), RenderConfig::default());
        let req = RenderRequest { page: 0, kind: RequestKind::Pixels, tile: None, scale: 2.0, tag: 0, preview: false };
        let shared = r.render(req).rgba.to_vec();
        assert_eq!(shared, uncached(&bytes, false));
        assert!(image_cache_stats().misses > before.misses, "the shared store was used");
        assert!(image_cache_stats().bytes <= before.max_bytes);
    }

    /// The warnings an image's decode raises (here: an image over the size limit) are raised on
    /// every render, from the cache or not.
    #[test]
    fn decode_warnings_are_raised_again_by_a_cached_image() {
        use hayro::hayro_interpret::{InterpreterSettings, InterpreterWarning};
        use hayro::hayro_syntax::Pdf;
        use hayro::{RenderCache, RenderSettings, render_into, render_size};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let content = "q 50 0 0 50 10 10 cm /Im Do Q";
        let mut pdf = format!(
            "%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
             3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 70 70] /Contents 4 0 R /Resources << /XObject << /Im 5 0 R >> >> >> endobj\n\
             4 0 obj << /Length {} >> stream\n{content}\nendstream endobj\n\
             5 0 obj << /Type /XObject /Subtype /Image /Width 100000 /Height 100000 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 4 >> stream\nabcd\nendstream endobj\n",
            content.len()
        )
        .into_bytes();
        pdf.extend(b"trailer << /Root 1 0 R >>\n%%EOF");
        let bytes = Arc::new(pdf);
        let store = ImageStore::new(DEFAULT_IMAGE_CACHE_BYTES, DEFAULT_IMAGE_CACHE_ENTRIES);
        let parsed = Pdf::new(bytes.clone()).expect("parses");
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let settings = InterpreterSettings {
            warning_sink: Arc::new(move |warning| {
                if matches!(warning, InterpreterWarning::ImageDecodeFailure) {
                    seen.fetch_add(1, Ordering::Relaxed);
                }
            }),
            ..InterpreterSettings::default()
        };
        let pages = parsed.pages();
        let page = pages.first().expect("a page");
        let rs = RenderSettings::default();
        let (w, h) = render_size(page, &rs);
        let mut buffer = vec![0u8; w as usize * h as usize * 4];
        let mut per_render = Vec::new();
        for _ in 0..3 {
            let before = count.load(Ordering::Relaxed);
            let cache = RenderCache::with_document_images(document_images(&bytes, None, Some(&store)));
            render_into(page, &cache, &settings, &rs, &mut buffer);
            per_render.push(count.load(Ordering::Relaxed) - before);
        }
        assert!(per_render[0] > 0, "the oversized image warns: {per_render:?}");
        assert_eq!(per_render[0], per_render[1], "{per_render:?}");
        assert_eq!(per_render[0], per_render[2], "{per_render:?}");
        assert!(store.stats().hits > 0, "the second render used the store");
    }
}
