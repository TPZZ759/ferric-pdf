//! What scan edits keep between edits: decoding a page image (a 300 dpi page is 8.7 million
//! pixels, a JBIG2 or JPEG decode of tens of milliseconds) and weighing the page's lines
//! ([`super::page_weight`]: eight lines measured and drawn in a face) are done once per picture,
//! not once per edit. Entries are keyed by the image's object and a hash of its stream (raw bytes
//! and dictionary), so an edited or replaced image is never mistaken for the one decoded before,
//! and an undo finds the original again. Bounded: a few images (and at most [`MAX_CACHED_BYTES`]
//! of samples), a few dozen weighings; a poisoned lock only turns the cache off.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use pdfcraft_cos::{ObjRef, Stream};

use super::raster::Raster;

/// Most decoded images kept.
const MAX_IMAGES: usize = 3;
/// Most bytes of samples kept (the newest image is kept whatever its size).
const MAX_CACHED_BYTES: usize = 192 << 20;
/// Most page weighings kept.
const MAX_WEIGHTS: usize = 32;

/// Which picture: its object and a hash of its stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    obj: ObjRef,
    len: usize,
    hash: u64,
}

impl Key {
    pub fn of(obj: ObjRef, s: &Stream) -> Key {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.raw.as_ref().hash(&mut h);
        // `/Length` is written at save time: a saved and reopened image is the same picture.
        for (k, v) in s.dict.iter().filter(|(k, _)| k.as_slice() != b"Length") {
            k.hash(&mut h);
            format!("{v:?}").hash(&mut h);
        }
        Key { obj, len: s.raw.len(), hash: h.finish() }
    }
}

/// The weighing of a page's lines in one face: each weighed line's box and its strokes over the
/// face's (see [`super::page_weight`]).
pub(crate) type Weights = Arc<Vec<([f64; 4], f64)>>;

#[derive(Default)]
struct Cache {
    images: Vec<(Key, Arc<Raster>)>,
    weights: Vec<((Key, usize, String, bool), Weights)>,
}

#[cfg(not(test))]
static CACHE: Mutex<Cache> = Mutex::new(Cache { images: Vec::new(), weights: Vec::new() });

#[cfg(not(test))]
fn with<T>(f: impl FnOnce(&mut Cache) -> T) -> Option<T> {
    CACHE.lock().ok().map(|mut c| f(&mut c))
}

// Each test (its own thread) has a cache of its own: tests running in parallel would otherwise
// evict each other's pictures from a cache that holds three.
#[cfg(test)]
thread_local! {
    static CACHE: Mutex<Cache> = Mutex::new(Cache::default());
}

#[cfg(test)]
fn with<T>(f: impl FnOnce(&mut Cache) -> T) -> Option<T> {
    CACHE.with(|c| c.lock().ok().map(|mut c| f(&mut c)))
}

/// The decoded image `key`, when it was decoded before.
pub(crate) fn image(key: &Key) -> Option<Arc<Raster>> {
    with(|c| {
        let i = c.images.iter().position(|(k, _)| k == key)?;
        // Most recently used last.
        let e = c.images.remove(i);
        let r = e.1.clone();
        c.images.push(e);
        Some(r)
    })
    .flatten()
}

/// Keep decoded image `key`.
pub(crate) fn keep_image(key: Key, raster: Arc<Raster>) {
    with(|c| {
        c.images.retain(|(k, _)| *k != key);
        c.images.push((key, raster));
        let size = |c: &Cache| c.images.iter().map(|(_, r)| r.data.len()).sum::<usize>();
        while c.images.len() > 1 && (c.images.len() > MAX_IMAGES || size(c) > MAX_CACHED_BYTES) {
            c.images.remove(0);
        }
    });
}

/// The weighing of page `page`'s lines over picture `key` in face `face` (its family name and
/// slant), when done before.
pub(crate) fn weights(key: &Key, page: usize, face: &str, italic: bool) -> Option<Weights> {
    with(|c| c.weights.iter().find(|((k, p, f, i), _)| k == key && *p == page && f == face && *i == italic).map(|(_, w)| w.clone())).flatten()
}

pub(crate) fn keep_weights(key: Key, page: usize, face: &str, italic: bool, w: Weights) {
    with(|c| {
        c.weights.retain(|((k, p, f, i), _)| !(*k == key && *p == page && f == face && *i == italic));
        c.weights.push(((key, page, face.to_string(), italic), w));
        if c.weights.len() > MAX_WEIGHTS {
            c.weights.remove(0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::raster::{Codec, Model};
    use pdfcraft_cos::Dict;

    fn picture(num: u32) -> (Key, Arc<Raster>) {
        let s = Stream::flate(Dict::new(), &[num as u8; 16]);
        let r = Raster::for_tests(4, 4, 1, 8, vec![num as u8; 16], Model::Gray, Codec::Lossless);
        (Key::of(ObjRef { num, generation: 0 }, &s), Arc::new(r))
    }

    #[test]
    fn pictures_kept_by_other_tests_never_evict_this_one_s() {
        // Another test (thread) keeping more pictures than the cache holds leaves this one's.
        let (key, r) = picture(1);
        keep_image(key, r);
        std::thread::spawn(|| {
            for n in 10..20 {
                let (k, r) = picture(n);
                keep_image(k, r);
            }
        })
        .join()
        .unwrap();
        assert!(image(&key).is_some());
        // Its own pictures still evict the oldest past three.
        for n in 2..=4 {
            let (k, r) = picture(n);
            keep_image(k, r);
        }
        assert!(image(&key).is_none());
        assert!(image(&picture(4).0).is_some());
    }
}
