use crate::interpret::{InterpreterWarning, WarningSinkFn};
use crate::util::hash128;
use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Null, ObjRef, Object, Stream};
use kurbo::Affine;
use siphasher::sip128::{Hasher128, SipHasher13};
use std::any::Any;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

type CacheMap = HashMap<u128, Option<Box<dyn Any + Send + Sync>>>;
#[derive(Clone)]
pub(crate) struct Cache(Arc<Mutex<CacheMap>>);
impl Default for Cache {
    fn default() -> Self {
        Self::new()
    }
}

impl Cache {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(HashMap::new())))
    }

    pub(crate) fn get_or_insert_with<T: Clone + Send + Sync + 'static>(
        &self,
        id: u128,
        f: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        let mut locked = self.0.lock().unwrap();

        // We can't use `get_or_insert_with` here, because if the closure makes another access to the
        // cache, we end up with a deadlock.
        match locked.entry(id) {
            Entry::Occupied(o) => o
                .get()
                .as_ref()
                .and_then(|val| val.downcast_ref::<T>().cloned()),
            Entry::Vacant(_) => {
                drop(locked);
                let val = f();
                self.0.lock().unwrap().insert(
                    id,
                    val.clone()
                        .map(|val| Box::new(val) as Box<dyn Any + Send + Sync>),
                );

                val
            }
        }
    }
}

/// PdfCraft patch: the default budget of an [`ImageStore`] in bytes of decoded pixels.
pub const DEFAULT_IMAGE_STORE_BYTES: usize = 256 << 20;
/// PdfCraft patch: the default cap on the entries of an [`ImageStore`].
pub const DEFAULT_IMAGE_STORE_ENTRIES: usize = 4096;
/// PdfCraft patch: bookkeeping bytes charged to every entry on top of its pixels, so that a
/// flood of tiny images (or remembered decode failures) is bounded by memory too.
const IMAGE_ENTRY_OVERHEAD: usize = 512;
/// PdfCraft patch: decode warnings kept with one entry (replayed on every hit).
const MAX_RECORDED_WARNINGS: usize = 16;

/// PdfCraft patch: a bounded, thread-safe, least-recently-used store of decoded images, shared by
/// every render, tile, scale and worker thread that holds a handle to it
/// ([`DecodedImageCache`]). Page images (JBIG2, CCITT, JPEG 2000, large JPEG/Flate scans)
/// are decoded once and then served from here until evicted.
///
/// The store is bounded by bytes of pixels (`max_bytes`) and by entries (`max_entries`); the
/// least recently used entries go first. An image larger than the whole byte budget is never
/// kept. Both limits can change at any time ([`ImageStore::set_limits`]); a budget of zero
/// switches the store off. A poisoned lock decodes without the store.
pub struct ImageStore {
    inner: Mutex<StoreInner>,
    max_bytes: AtomicUsize,
    max_entries: AtomicUsize,
    hits: AtomicU64,
    misses: AtomicU64,
    evictions: AtomicU64,
}

impl std::fmt::Debug for ImageStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageStore")
            .field("stats", &self.stats())
            .finish()
    }
}

/// PdfCraft patch: what an [`ImageStore`] holds and has done so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageStoreStats {
    /// Bytes charged to the entries (pixels plus bookkeeping).
    pub bytes: usize,
    /// Entries held.
    pub entries: usize,
    /// Lookups served from the store.
    pub hits: u64,
    /// Lookups that decoded.
    pub misses: u64,
    /// Entries dropped to stay within the limits.
    pub evictions: u64,
    /// The byte budget.
    pub max_bytes: usize,
    /// The entry cap.
    pub max_entries: usize,
}

struct StoreSlot {
    value: Arc<dyn Any + Send + Sync>,
    size: usize,
    tick: u64,
}

#[derive(Default)]
struct StoreInner {
    map: HashMap<DecodedImageKey, StoreSlot>,
    /// Entries by last use, oldest first.
    order: BTreeMap<u64, DecodedImageKey>,
    bytes: usize,
    tick: u64,
}

/// What a store entry holds: the decoded value (`None` for a decode that failed, remembered
/// too) and the warnings the decode raised, which a hit raises again.
struct Cached<T> {
    val: Option<T>,
    warnings: Vec<InterpreterWarning>,
}

impl ImageStore {
    /// A store bounded by `max_bytes` of pixels and `max_entries` entries.
    pub fn new(max_bytes: usize, max_entries: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(StoreInner::default()),
            max_bytes: AtomicUsize::new(max_bytes),
            max_entries: AtomicUsize::new(max_entries),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        })
    }

    /// Change the limits. Entries beyond the new limits are evicted at once.
    pub fn set_limits(&self, max_bytes: usize, max_entries: usize) {
        self.max_bytes.store(max_bytes, Ordering::Relaxed);
        self.max_entries.store(max_entries, Ordering::Relaxed);
        if let Ok(mut locked) = self.inner.lock() {
            self.evict(&mut locked);
        }
    }

    /// Drop every entry.
    pub fn clear(&self) {
        if let Ok(mut locked) = self.inner.lock() {
            locked.map.clear();
            locked.order.clear();
            locked.bytes = 0;
        }
    }

    /// What the store holds now and its counters.
    pub fn stats(&self) -> ImageStoreStats {
        let (bytes, entries) = match self.inner.lock() {
            Ok(locked) => (locked.bytes, locked.map.len()),
            Err(_) => (0, 0),
        };
        ImageStoreStats {
            bytes,
            entries,
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            max_bytes: self.max_bytes.load(Ordering::Relaxed),
            max_entries: self.max_entries.load(Ordering::Relaxed),
        }
    }

    fn get<T: Send + Sync + 'static>(&self, key: &DecodedImageKey) -> Option<Arc<Cached<T>>> {
        let mut locked = self.inner.lock().ok()?;
        let inner = &mut *locked;
        let slot = inner.map.get_mut(key)?;
        let value = slot.value.clone().downcast::<Cached<T>>().ok()?;
        // Touch: the entry becomes the most recently used.
        inner.order.remove(&slot.tick);
        inner.tick = inner.tick.wrapping_add(1);
        slot.tick = inner.tick;
        inner.order.insert(slot.tick, *key);
        Some(value)
    }

    fn insert(&self, key: DecodedImageKey, value: Arc<dyn Any + Send + Sync>, size: usize) {
        if size > self.max_bytes.load(Ordering::Relaxed) {
            return;
        }
        let Ok(mut locked) = self.inner.lock() else {
            return;
        };
        let inner = &mut *locked;
        // Another thread may have decoded it meanwhile: keep the first copy.
        if inner.map.contains_key(&key) {
            return;
        }
        inner.tick = inner.tick.wrapping_add(1);
        let tick = inner.tick;
        inner.order.insert(tick, key);
        inner.map.insert(key, StoreSlot { value, size, tick });
        inner.bytes = inner.bytes.saturating_add(size);
        self.evict(inner);
    }

    fn evict(&self, inner: &mut StoreInner) {
        let max_bytes = self.max_bytes.load(Ordering::Relaxed);
        let max_entries = self.max_entries.load(Ordering::Relaxed);
        while inner.bytes > max_bytes || inner.map.len() > max_entries {
            let Some((_, key)) = inner.order.pop_first() else {
                inner.map.clear();
                inner.bytes = 0;
                break;
            };
            if let Some(slot) = inner.map.remove(&key) {
                inner.bytes = inner.bytes.saturating_sub(slot.size);
                self.evictions.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// PdfCraft patch: a document's handle to an [`ImageStore`]: the store, the document's identity
/// (part of every key, so documents never see each other's pixels) and where the document's
/// bytes lie (so a key names a stream by its offset in the file and not by an address that
/// differs between two copies of the same file).
#[derive(Clone)]
pub struct DecodedImageCache {
    store: Arc<ImageStore>,
    doc: u128,
    /// Address and length of the document's data, when the document's identity is its content.
    /// `None`: the cache serves one document only and keys streams by their address.
    data: Option<(usize, usize)>,
    /// Whether the render this handle serves is a preview (`InterpreterSettings::preview`).
    /// Part of every key, so a preview's entries are never handed to a final render.
    pub(crate) preview: bool,
}

/// PdfCraft patch: what a decoded image depends on. Two images share an entry only when all of
/// it is equal:
/// - the document (`doc`: a fingerprint of its bytes and password, or the private store of one
///   interpreter cache), so an edit that changes any byte starts from an empty cache and a
///   stream whose bytes change is never served stale pixels, nor are the colour space, `/SMask`
///   or `/Mask` objects the decode reads through references;
/// - where the stream's dictionary lies in the document's data (`dict_at`, `dict_len`), which
///   tells apart streams whose dictionaries are byte for byte the same;
/// - the dictionary's bytes (`dict_hash`: `/Decode`, `/ColorSpace`, `/SMask`, `/Mask`,
///   `/BitsPerComponent`, filters, ...) and its object (`obj`: the decryption key depends on it);
/// - whether it is decoded as a mask, a stencil mask, raster or mask output, interpolation,
///   the decode target size (decoding can depend on the resolution), and preview or final
///   quality.
///
/// A transfer function (graphics state `/TR`) also changes the pixels and has no cheap key, so
/// an image drawn under one is not cached; neither is an inline image, whose dictionary lives in
/// a content stream and whose colour space can be a name resolved through the resources.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DecodedImageKey {
    pub(crate) doc: u128,
    pub(crate) mask_output: bool,
    pub(crate) dict_at: usize,
    pub(crate) dict_len: usize,
    pub(crate) dict_hash: u128,
    pub(crate) obj: Option<(i32, i32)>,
    pub(crate) is_mask: bool,
    pub(crate) is_stencil_mask: bool,
    pub(crate) interpolate: bool,
    pub(crate) target: Option<(u32, u32)>,
    pub(crate) preview: bool,
}

/// PdfCraft patch: a fingerprint of `parts` (SipHash-1-3, 128 bits, with the part lengths mixed
/// in). It names a document for [`DecodedImageCache::for_document`]: the file's bytes, then the
/// password.
pub fn content_fingerprint(parts: &[&[u8]]) -> u128 {
    use std::hash::Hasher;
    let mut state = SipHasher13::new();
    for part in parts {
        state.write_u64(part.len() as u64);
        state.write(part);
    }
    state.finish128().as_u128()
}

impl DecodedImageCache {
    /// A private store for one document, keyed by stream address: the cache of an interpreter
    /// cache that was not given a shared one.
    pub(crate) fn new() -> Self {
        Self {
            store: ImageStore::new(DEFAULT_IMAGE_STORE_BYTES / 4, DEFAULT_IMAGE_STORE_ENTRIES),
            doc: 0,
            data: None,
            preview: false,
        }
    }

    /// A handle for the document whose bytes are `data` and whose identity is `fingerprint`
    /// (see [`content_fingerprint`]), over the shared `store`. `data` must be the exact slice
    /// the document is parsed from, and must outlive every render through this handle. Two
    /// handles with equal fingerprints share their entries.
    pub fn for_document(store: &Arc<ImageStore>, fingerprint: u128, data: &[u8]) -> Self {
        Self {
            store: store.clone(),
            doc: fingerprint,
            data: Some((data.as_ptr() as usize, data.len())),
            preview: false,
        }
    }

    /// The same cache, for a preview (`true`) or a final render.
    pub(crate) fn for_render(&self, preview: bool) -> Self {
        Self {
            preview,
            ..self.clone()
        }
    }

    /// The offset of `at` in the document's data (its address for a private store); `None` when
    /// it lies outside the data, which isn't cached.
    fn locate(&self, at: usize) -> Option<usize> {
        match self.data {
            None => Some(at),
            Some((base, len)) => at.checked_sub(base).filter(|offset| *offset < len),
        }
    }

    /// Complete `key` (built with the stream dictionary's address in `dict_at`) with this
    /// handle's document and quality; `None` when the dictionary can't be located.
    pub(crate) fn key(&self, mut key: DecodedImageKey) -> Option<DecodedImageKey> {
        key.dict_at = self.locate(key.dict_at)?;
        key.doc = self.doc;
        key.preview = self.preview;
        Some(key)
    }

    /// The decoded image for `key`, from the cache or from `f`. `None` as the key decodes
    /// without the cache. `f` decodes with the sink it is given, which also records the
    /// decode's warnings, raised again on every hit.
    pub(crate) fn get_or_insert_with<T: Clone + Send + Sync + 'static>(
        &self,
        key: Option<DecodedImageKey>,
        size_of: impl FnOnce(&T) -> usize,
        sink: &WarningSinkFn,
        f: impl FnOnce(&WarningSinkFn) -> Option<T>,
    ) -> Option<T> {
        let Some(key) = key else { return f(sink) };
        // A hit clones the pixels (outside the lock) without decoding.
        if let Some(hit) = self.store.get::<T>(&key) {
            self.store.hits.fetch_add(1, Ordering::Relaxed);
            for warning in &hit.warnings {
                sink(*warning);
            }
            return hit.val.clone();
        }
        self.store.misses.fetch_add(1, Ordering::Relaxed);
        // Miss: decode without holding the lock (decoding must never deadlock the store).
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorder = recorded.clone();
        let outer = sink.clone();
        let recording: WarningSinkFn = Arc::new(move |warning| {
            if let Ok(mut warnings) = recorder.lock()
                && warnings.len() < MAX_RECORDED_WARNINGS
            {
                warnings.push(warning);
            }
            outer(warning);
        });
        let val = f(&recording);
        let warnings = recorded
            .lock()
            .map(|mut warnings| std::mem::take(&mut *warnings))
            .unwrap_or_default();
        let size = val
            .as_ref()
            .map_or(0, size_of)
            .saturating_add(IMAGE_ENTRY_OVERHEAD);
        let entry = Cached {
            val: val.clone(),
            warnings,
        };
        self.store.insert(key, Arc::new(entry), size);
        val
    }
}

/// A trait for objects that can generate a unique cache key.
pub trait CacheKey {
    /// Returns the cache key for this object.
    fn cache_key(&self) -> u128;
}

impl<T: CacheKey, U: CacheKey> CacheKey for (T, U) {
    fn cache_key(&self) -> u128 {
        hash128(&(self.0.cache_key(), self.1.cache_key()))
    }
}

impl CacheKey for Dict<'_> {
    fn cache_key(&self) -> u128 {
        hash128(self.data())
    }
}

impl CacheKey for Stream<'_> {
    fn cache_key(&self) -> u128 {
        self.dict().cache_key()
    }
}

impl CacheKey for Null {
    fn cache_key(&self) -> u128 {
        hash128(self)
    }
}

impl CacheKey for bool {
    fn cache_key(&self) -> u128 {
        hash128(self)
    }
}

impl CacheKey for hayro_syntax::object::Number {
    fn cache_key(&self) -> u128 {
        hash128(&self.as_f64().to_bits())
    }
}

impl CacheKey for hayro_syntax::object::String<'_> {
    fn cache_key(&self) -> u128 {
        hash128(self.as_ref())
    }
}

impl CacheKey for Name<'_> {
    fn cache_key(&self) -> u128 {
        hash128(self)
    }
}

impl CacheKey for Array<'_> {
    fn cache_key(&self) -> u128 {
        hash128(self.data())
    }
}

impl CacheKey for Object<'_> {
    fn cache_key(&self) -> u128 {
        match self {
            Object::Null(n) => n.cache_key(),
            Object::Boolean(b) => b.cache_key(),
            Object::Number(n) => n.cache_key(),
            Object::String(s) => s.cache_key(),
            Object::Name(n) => n.cache_key(),
            Object::Dict(d) => d.cache_key(),
            Object::Array(a) => a.cache_key(),
            Object::Stream(s) => s.cache_key(),
        }
    }
}

impl CacheKey for ObjRef {
    fn cache_key(&self) -> u128 {
        hash128(self)
    }
}

impl<T: CacheKey> CacheKey for MaybeRef<T> {
    fn cache_key(&self) -> u128 {
        match self {
            Self::Ref(r) => r.cache_key(),
            Self::NotRef(o) => o.cache_key(),
        }
    }
}

impl CacheKey for Affine {
    fn cache_key(&self) -> u128 {
        let c = self.as_coeffs();
        hash128(&[
            c[0].to_bits(),
            c[1].to_bits(),
            c[2].to_bits(),
            c[3].to_bits(),
            c[4].to_bits(),
            c[5].to_bits(),
        ])
    }
}

impl CacheKey for u128 {
    fn cache_key(&self) -> u128 {
        hash128(self)
    }
}
