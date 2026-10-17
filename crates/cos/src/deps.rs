//! Remembering what a computation read, to know when its answer still holds.
//!
//! Editing asks the same questions of a document again and again: the lines of a page, the metrics
//! of a font. The answers depend only on the objects read to work them out, so an answer can be
//! kept as long as those objects are the ones the document still has. [`track`] runs a computation
//! and returns the objects it read through [`Document::get`] (and everything built on it) as
//! [`Deps`]; [`Deps::holds`] says whether a document still has exactly those objects. An edit
//! replaces the objects it changes with new ones, so a stale answer is never taken for a current
//! one, and edits to objects the computation never read leave its answer valid.
//!
//! Tracking is per thread and nests: what an inner computation read (or, for a kept answer found
//! valid, what it had read) counts for the computations around it.
//!
//! [`Deps`] remember the objects weakly: keeping an answer does not keep a closed document's
//! objects (and, through the views of the file they hold, the file) alive. A `Weak` keeps its
//! allocation reserved, so an object that is still the document's is told from a later one by its
//! address alone.

use std::cell::RefCell;
use std::sync::{Arc, Weak};

use crate::{Document, ObjRef, Object};

/// The objects a computation has read so far: number and object.
type Reads = Vec<(u32, Arc<Object>)>;

thread_local! {
    /// The computations being tracked on this thread, innermost last.
    static FRAMES: RefCell<Vec<Reads>> = const { RefCell::new(Vec::new()) };
}

/// What a computation read from a document: the object each number held (`None` for the `null`
/// of an object the document doesn't have), and the document's root.
#[derive(Clone, Debug, Default)]
pub struct Deps {
    root: Option<ObjRef>,
    reads: Vec<(u32, Option<Weak<Object>>)>,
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
    let reads = frame
        .finish()
        .into_iter()
        .filter(|(num, _)| seen.insert(*num))
        .map(|(num, object)| (num, (!is_null(&object)).then(|| Arc::downgrade(&object))))
        .collect();
    (value, Deps { root: doc.root(), reads })
}

impl Deps {
    /// Whether `doc` still has the objects that were read: the same root, and for every object
    /// read, the very object read (or, for one the document does not have, none still).
    pub fn holds(&self, doc: &Document) -> bool {
        self.root == doc.root()
            && self.reads.iter().all(|(num, object)| match (doc.try_get_untracked(*num), object) {
                (Ok(now), Some(read)) => std::ptr::eq(Arc::as_ptr(&now), read.as_ptr()),
                (Ok(now), None) => is_null(&now),
                (Err(_), read) => read.is_none(),
            })
    }

    /// Counts what was read as read by the computation being tracked now, if any: for an answer
    /// taken from a cache instead of worked out.
    pub fn replay(&self) {
        let _ = FRAMES.try_with(|f| {
            if let Ok(mut frames) = f.try_borrow_mut()
                && let Some(top) = frames.last_mut()
            {
                top.extend(
                    self.reads.iter().map(|(num, read)| (*num, read.as_ref().and_then(Weak::upgrade).unwrap_or_else(|| Arc::new(Object::Null)))),
                );
            }
        });
    }

    /// How many objects were read.
    pub fn len(&self) -> usize {
        self.reads.len()
    }

    pub fn is_empty(&self) -> bool {
        self.reads.is_empty()
    }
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
        if deps.holds(doc) {
            deps.replay();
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

    fn doc() -> Document {
        let pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n3 0 obj\n<< /A 1 >>\nendobj\n4 0 obj\n<< /B 2 >>\nendobj\ntrailer\n<< /Root 1 0 R /Size 5 >>\n";
        Document::open(Arc::new(pdf.to_vec())).expect("a small test document opens")
    }

    #[test]
    fn what_a_computation_read_holds_until_those_objects_change() {
        let mut d = doc();
        let (n, deps) = track(&d, || d.get(ObjRef::new(3, 0)).as_dict().and_then(|x| x.get(b"A")).and_then(Object::as_int));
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
        let ((), replayed) = track(&d, || {
            outer.replay();
        });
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
        let value = |d: &Document| d.get(ObjRef::new(3, 0)).as_dict().and_then(|x| x.get(b"A")).and_then(Object::as_int).unwrap_or(-1);
        assert_eq!(cache.lookup(&d, &1), None);
        let (v, deps) = track(&d, || value(&d));
        cache.insert(1, deps, v);
        assert_eq!(cache.lookup(&d, &1), Some(1));
        d.update_dict(ObjRef::new(3, 0), |x| x.set(b"A".to_vec(), Object::Int(5))).expect("object 3 is a dictionary");
        assert_eq!(cache.lookup(&d, &1), None, "the object it was worked out from changed");
        assert!(cache.is_empty());
        // Capacity: the oldest goes first.
        for k in 0..3u8 {
            let (v, deps) = track(&d, || value(&d));
            cache.insert(k, deps, v);
        }
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.lookup(&d, &0), None);
        assert_eq!(cache.lookup(&d, &2), Some(5));
    }

    #[test]
    fn what_was_read_is_not_kept_alive_by_the_record_of_it() {
        let d = doc();
        let (object, deps) = track(&d, || d.get(ObjRef::new(3, 0)));
        let weak = Arc::downgrade(&object);
        drop(object);
        assert!(deps.holds(&d));
        drop(d);
        assert!(weak.upgrade().is_none(), "dropping the document frees its objects while the record is still held");
        assert_eq!(deps.len(), 1);
    }

    #[test]
    fn an_object_read_again_after_the_cache_let_go_of_it_is_not_taken_for_the_one_read() {
        // Reading object 3 again parses a new object only once the first is gone from the
        // document's cache; the record must then not hold.
        let d = doc();
        let (_, deps) = track(&d, || d.get(ObjRef::new(3, 0)));
        assert!(deps.holds(&d));
        let other = Document::open(Arc::new(
            b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n3 0 obj\n<< /A 1 >>\nendobj\ntrailer\n<< /Root 1 0 R /Size 4 >>\n".to_vec(),
        ))
        .expect("a small test document opens");
        assert!(!deps.holds(&other), "the same bytes in another document are other objects");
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
