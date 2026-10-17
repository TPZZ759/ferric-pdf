//! Remembering what a computation read, to know when its answer still holds.
//!
//! Editing asks the same questions of a document again and again: the lines of a page, the metrics
//! of a font. The answers depend only on the objects read to work them out, so an answer can be
//! kept as long as the document still has those objects. [`track`] runs a computation and returns
//! the objects it read through [`Document::get`] (and everything built on it) as [`Deps`];
//! [`Deps::holds`] says whether a document still has exactly those objects. An edit replaces the
//! objects it changes with new ones, so a stale answer is never taken for a current one, and edits
//! to objects the computation never read leave its answer valid.
//!
//! Objects are told apart by what they hold, not by being the very same allocation: the document
//! lets go of parsed objects it has not edited when it reads a great many of them, and parses
//! them again when asked, equal and new. An object that is not a stream is remembered whole (it
//! owns what it holds). A stream is remembered by its dictionary, its length and a hash of its
//! data, and weakly: keeping an answer must not keep a closed document's file alive through the
//! views of it that streams are.
//!
//! Tracking is per thread and nests: what an inner computation read (or, for a kept answer found
//! valid, what it had read) counts for the computations around it.

use std::cell::RefCell;
use std::hash::{Hash as _, Hasher as _};
use std::sync::{Arc, Weak};

use crate::{Dict, Document, ObjRef, Object};

/// The objects a computation has read so far: number and object.
type Reads = Vec<(u32, Arc<Object>)>;

thread_local! {
    /// The computations being tracked on this thread, innermost last.
    static FRAMES: RefCell<Vec<Reads>> = const { RefCell::new(Vec::new()) };
}

/// An object as a computation read it.
#[derive(Clone, Debug)]
enum Read {
    /// `null`, or an object the document does not have.
    Null,
    /// Any other object that is not a stream.
    Value(Arc<Object>),
    /// A stream: this very object while it lives, else one with the same dictionary and data.
    Stream { object: Weak<Object>, print: Print },
}

/// What tells a stream's content: its dictionary, and the length and a hash of its stored data.
#[derive(Clone, Debug, PartialEq)]
struct Print {
    dict: Dict,
    len: usize,
    hash: u64,
}

impl Print {
    fn of(stream: &crate::Stream) -> Print {
        let raw: &[u8] = &stream.raw;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        raw.hash(&mut hasher);
        Print { dict: stream.dict.clone(), len: raw.len(), hash: hasher.finish() }
    }
}

impl Read {
    fn of(object: &Arc<Object>) -> Read {
        match object.as_ref() {
            Object::Null => Read::Null,
            Object::Stream(s) => Read::Stream { object: Arc::downgrade(object), print: Print::of(s) },
            _ => Read::Value(object.clone()),
        }
    }

    /// Whether `now` is what was read.
    fn is(&self, now: &Arc<Object>) -> bool {
        match self {
            Read::Null => is_null(now),
            Read::Value(read) => Arc::ptr_eq(read, now) || **read == **now,
            Read::Stream { object, print } => {
                std::ptr::eq(Arc::as_ptr(now), object.as_ptr()) || matches!(now.as_ref(), Object::Stream(s) if Print::of(s) == *print)
            }
        }
    }
}

/// What a computation read from a document: each object it read, and the document's root.
#[derive(Clone, Debug, Default)]
pub struct Deps {
    root: Option<ObjRef>,
    reads: Vec<(u32, Read)>,
}

/// Records that object `num` was read and found to be `object`. Called by [`Document::try_get`].
pub(crate) fn note(num: u32, object: &Arc<Object>) {
    // `try_with`: a read while the thread is shutting down is simply not recorded.
    let _ = FRAMES.try_with(|f| {
        if let Ok(mut frames) = f.try_borrow_mut()
            && let Some(top) = frames.last_mut()
        {
            top.push((num, object.clone()));
        }
    });
}

fn is_null(o: &Object) -> bool {
    matches!(o, Object::Null)
}

/// Pops the frame [`track`] pushed, also when the computation panics.
struct Frame;

impl Frame {
    fn push() -> Frame {
        let _ = FRAMES.try_with(|f| f.try_borrow_mut().map(|mut f| f.push(Vec::new())).ok());
        Frame
    }

    /// The reads of this computation, which also count for the computation around it.
    fn finish(self) -> Reads {
        let reads = FRAMES
            .try_with(|f| {
                f.try_borrow_mut()
                    .ok()
                    .and_then(|mut f| {
                        let reads = f.pop()?;
                        if let Some(parent) = f.last_mut() {
                            parent.extend(reads.iter().cloned());
                        }
                        Some(reads)
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        std::mem::forget(self);
        reads
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        let _ = FRAMES.try_with(|f| f.try_borrow_mut().map(|mut f| f.pop()).ok());
    }
}

/// Runs `f` and returns its result with the objects of `doc` it read.
pub fn track<T>(doc: &Document, f: impl FnOnce() -> T) -> (T, Deps) {
    let frame = Frame::push();
    let value = f();
    let mut seen = std::collections::HashSet::new();
    // The first read of an object is the one kept: a document does not change while it is read.
    let reads = frame.finish().into_iter().filter(|(num, _)| seen.insert(*num)).map(|(num, object)| (num, Read::of(&object))).collect();
    (value, Deps { root: doc.root(), reads })
}

impl Deps {
    /// Whether `doc` still has the objects that were read: the same root, and for every object
    /// read, one that holds what it held (none, for one the document does not have).
    pub fn holds(&self, doc: &Document) -> bool {
        self.current(doc).is_some()
    }

    /// The objects of `doc` that were read, when it still has them (see [`Deps::holds`]).
    fn current(&self, doc: &Document) -> Option<Reads> {
        if self.root != doc.root() {
            return None;
        }
        let mut now = Vec::with_capacity(self.reads.len());
        for (num, read) in &self.reads {
            let object = doc.try_get_untracked(*num).unwrap_or_else(|_| Arc::new(Object::Null));
            if !read.is(&object) {
                return None;
            }
            now.push((*num, object));
        }
        Some(now)
    }

    /// How many objects were read.
    pub fn len(&self) -> usize {
        self.reads.len()
    }

    pub fn is_empty(&self) -> bool {
        self.reads.is_empty()
    }
}

/// Counts `reads` as read by the computation being tracked now, if any: for an answer taken from a
/// cache instead of worked out.
fn replay(reads: Reads) {
    let _ = FRAMES.try_with(|f| {
        if let Ok(mut frames) = f.try_borrow_mut()
            && let Some(top) = frames.last_mut()
        {
            top.extend(reads);
        }
    });
}

/// A few answers kept with what they were worked out from, newest last. For one thread's use
/// (no locking): look an answer up with [`DepCache::lookup`] and, when there is none, work it out
/// with [`track`] and keep it with [`DepCache::insert`]. The lookup and the work are separate
/// calls so the work may itself use caches, this one included.
pub struct DepCache<K, V> {
    entries: Vec<(K, Deps, V)>,
    capacity: usize,
}

impl<K: PartialEq, V: Clone> DepCache<K, V> {
    pub const fn new(capacity: usize) -> Self {
        DepCache { entries: Vec::new(), capacity }
    }

    /// The answer kept for `key` if `doc` still has what it was worked out from; one that no
    /// longer holds is dropped.
    pub fn lookup(&mut self, doc: &Document, key: &K) -> Option<V> {
        self.lookup_with(doc, |k| k == key)
    }

    /// [`DepCache::lookup`] for the key `is_key` accepts (to look up without building a key).
    pub fn lookup_with(&mut self, doc: &Document, is_key: impl Fn(&K) -> bool) -> Option<V> {
        let at = self.entries.iter().position(|(k, _, _)| is_key(k))?;
        let (_, deps, value) = self.entries.get(at)?;
        if let Some(reads) = deps.current(doc) {
            replay(reads);
            let value = value.clone();
            // Most recently used last.
            let used = self.entries.remove(at);
            self.entries.push(used);
            return Some(value);
        }
        self.entries.remove(at);
        None
    }

    /// Keeps `value` for `key`, worked out from what `deps` says.
    pub fn insert(&mut self, key: K, deps: Deps, value: V) {
        self.entries.retain(|(k, _, _)| *k != key);
        if self.entries.len() >= self.capacity.max(1) {
            self.entries.remove(0);
        }
        self.entries.push((key, deps, value));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n3 0 obj\n<< /A 1 >>\nendobj\n4 0 obj\n<< /B 2 >>\nendobj\n5 0 obj\n<< /Length 4 >>\nstream\nabcd\nendstream\nendobj\ntrailer\n<< /Root 1 0 R /Size 6 >>\n";

    fn open(body: &str) -> Document {
        Document::open(Arc::new(body.as_bytes().to_vec())).expect("a small test document opens")
    }

    fn doc() -> Document {
        open(BODY)
    }

    fn a_of(d: &Document) -> Option<i64> {
        d.get(ObjRef::new(3, 0)).as_dict().and_then(|x| x.get(b"A")).and_then(Object::as_int)
    }

    #[test]
    fn what_a_computation_read_holds_until_those_objects_change() {
        let mut d = doc();
        let (n, deps) = track(&d, || a_of(&d));
        assert_eq!(n, Some(1));
        assert!(deps.holds(&d));
        // An object it never read changes: still good.
        d.set(ObjRef::new(4, 0), Object::Int(7));
        assert!(deps.holds(&d));
        // An object it read changes: no longer.
        let mut changed = d.clone();
        changed.update_dict(ObjRef::new(3, 0), |x| x.set(b"A".to_vec(), Object::Int(2))).expect("object 3 is a dictionary");
        assert!(!deps.holds(&changed));
        // The unchanged document (and a clone of it) still holds it.
        assert!(deps.holds(&d.clone()));
        // Changed and changed back: it holds again, whatever allocations were made on the way.
        changed.update_dict(ObjRef::new(3, 0), |x| x.set(b"A".to_vec(), Object::Int(1))).expect("object 3 is a dictionary");
        assert!(deps.holds(&changed));
    }

    #[test]
    fn a_stream_is_told_by_its_dictionary_and_data() {
        let mut d = doc();
        let (_, deps) = track(&d, || d.get(ObjRef::new(5, 0)));
        assert!(deps.holds(&d));
        let stream = |dict: &[(&str, i64)], data: &[u8]| {
            let mut dict_out = Dict::new();
            for (k, v) in dict {
                dict_out.set(k.as_bytes().to_vec(), Object::Int(*v));
            }
            Object::Stream(crate::Stream::from_raw(dict_out, data.to_vec()))
        };
        let original = d.clone();
        // The same dictionary and data in a new object: the same stream.
        d.set(ObjRef::new(5, 0), stream(&[("Length", 4)], b"abcd"));
        assert!(deps.holds(&d));
        // Other data of the same length, or another dictionary: not.
        d.set(ObjRef::new(5, 0), stream(&[("Length", 4)], b"abce"));
        assert!(!deps.holds(&d));
        d.set(ObjRef::new(5, 0), stream(&[("Length", 4), ("X", 1)], b"abcd"));
        assert!(!deps.holds(&d));
        assert!(deps.holds(&original));
    }

    #[test]
    fn objects_parsed_again_are_the_objects_that_were_read() {
        // The same bytes opened again are new allocations with the same content: the same answer.
        let d = doc();
        let (_, deps) = track(&d, || (a_of(&d), d.get(ObjRef::new(5, 0))));
        let again = doc();
        assert!(deps.holds(&again));
        // Not once an object read differs.
        let other = open(&BODY.replace("/A 1", "/A 9"));
        assert!(!deps.holds(&other));
        let other = open(&BODY.replace("abcd", "abce"));
        assert!(!deps.holds(&other));
    }

    #[test]
    fn reads_of_nested_computations_count_for_the_outer_one() {
        let d = doc();
        let ((), outer) = track(&d, || {
            let ((), inner) = track(&d, || {
                d.get(ObjRef::new(3, 0));
            });
            assert_eq!(inner.len(), 1);
            d.get(ObjRef::new(4, 0));
        });
        assert_eq!(outer.len(), 2);
        // A kept answer found valid counts too.
        let mut cache: DepCache<u8, i64> = DepCache::new(2);
        let (v, deps) = track(&d, || {
            d.get(ObjRef::new(3, 0));
            d.get(ObjRef::new(4, 0));
            1
        });
        cache.insert(0, deps, v);
        let (found, replayed) = track(&d, || cache.lookup(&d, &0));
        assert_eq!(found, Some(1));
        assert_eq!(replayed.len(), 2);
    }

    #[test]
    fn a_missing_object_stays_missing() {
        let mut d = doc();
        let (_, deps) = track(&d, || d.get(ObjRef::new(40, 0)));
        assert!(deps.holds(&d));
        d.set(ObjRef::new(40, 0), Object::Int(1));
        assert!(!deps.holds(&d));
    }

    #[test]
    fn a_cache_gives_back_an_answer_only_while_it_holds() {
        let mut d = doc();
        let mut cache: DepCache<u8, i64> = DepCache::new(2);
        assert_eq!(cache.lookup(&d, &1), None);
        let (v, deps) = track(&d, || a_of(&d).unwrap_or(-1));
        cache.insert(1, deps, v);
        assert_eq!(cache.lookup(&d, &1), Some(1));
        d.update_dict(ObjRef::new(3, 0), |x| x.set(b"A".to_vec(), Object::Int(5))).expect("object 3 is a dictionary");
        assert_eq!(cache.lookup(&d, &1), None, "the object it was worked out from changed");
        assert!(cache.is_empty());
        // Capacity: the oldest goes first.
        for k in 0..3u8 {
            let (v, deps) = track(&d, || a_of(&d).unwrap_or(-1));
            cache.insert(k, deps, v);
        }
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.lookup(&d, &0), None);
        assert_eq!(cache.lookup(&d, &2), Some(5));
    }

    #[test]
    fn a_stream_read_is_not_kept_alive_by_the_record_of_it() {
        let d = doc();
        let (object, deps) = track(&d, || d.get(ObjRef::new(5, 0)));
        let weak = Arc::downgrade(&object);
        drop(object);
        assert!(deps.holds(&d));
        drop(d);
        assert!(weak.upgrade().is_none(), "dropping the document frees its stream while the record is still held");
        assert_eq!(deps.len(), 1);
    }

    #[test]
    fn a_panic_inside_a_tracked_computation_leaves_no_frame_behind() {
        let d = doc();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            track(&d, || -> () { panic!("boom") });
        }));
        assert!(r.is_err());
        // Tracking still balances afterwards.
        let (_, deps) = track(&d, || d.get(ObjRef::new(3, 0)));
        assert_eq!(deps.len(), 1);
    }
}
