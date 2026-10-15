//! Edit a PDF ▸ objects of the page content that are not text or XObject images: vector paths
//! (fill/stroke groups) and inline images, and the scan of a page's content into objects in
//! drawing order that arranging (z-order) builds on.
//!
//! A path object is the construction operators plus the painting operator that ends them
//! (`m l c re … f`). Editing one rewrites only those bytes: a move, resize, turn or flip wraps
//! the object (or, when it is alone in a `q … Q` group, the whole group, so a clip that belongs
//! to it travels with it) in `q <cm> … Q`; a recolour or line width puts the new state operators
//! inside such a wrapper. Everything else in the stream is copied byte for byte. The graphics
//! state an object inherits is therefore never touched, which is also why shared XObjects need
//! no copy: nothing here edits an XObject.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use kurbo::{BezPath, ParamCurveNearest, Point, Shape};
use pdfcraft_content::{Matrix, Op, Pieces, num, serialize_ops};
use pdfcraft_cos::{Document, ObjRef, Object};

use crate::EditError;

/// Budgets: a page with more objects than this is not scanned for arranging, and its paths are
/// left out of the selectable inventory (ordinary text and image editing is unaffected).
pub const MAX_SCAN_OBJECTS: usize = 40_000;
/// Above this many paths the mixed selection leaves them out; `path_objects` still lists them.
pub const MAX_SELECTABLE_PATHS: usize = 2_500;
const MAX_PATH_ELEMENTS: usize = 20_000;
const MAX_COORDINATE: f64 = 1e9;
const MAX_STACK: usize = 256;

pub(crate) type StateOp = (Vec<u8>, Vec<Object>);

/// The part of the graphics state a moved object must keep when it changes place.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GState {
    pub ctm: Matrix,
    pub fill: Vec<StateOp>,
    pub stroke: Vec<StateOp>,
    pub line_width: f64,
    pub cap: i64,
    pub join: i64,
    pub miter: f64,
    pub dash: Option<Vec<Object>>,
    pub gs: Vec<Vec<u8>>,
    /// Operator indexes of the painting operators that made each active clip.
    pub clip: Vec<usize>,
    pub clip_rect: [f64; 4],
}

impl GState {
    fn initial(clip_rect: [f64; 4]) -> Self {
        Self {
            ctm: Matrix::IDENTITY,
            fill: Vec::new(),
            stroke: Vec::new(),
            line_width: 1.0,
            cap: 0,
            join: 0,
            miter: 10.0,
            dash: None,
            gs: Vec::new(),
            clip: Vec::new(),
            clip_rect,
        }
    }
}

fn colour_of(ops: &[StateOp]) -> Option<[f64; 3]> {
    let Some((name, operands)) = ops.last() else { return Some([0.0; 3]) };
    let nums: Option<Vec<f64>> = operands.iter().map(|o| o.as_f64().map(|v| v.clamp(0.0, 1.0))).collect();
    let nums = nums?;
    match (name.as_slice(), nums.as_slice()) {
        (b"g" | b"G", [v]) => Some([*v; 3]),
        (b"rg" | b"RG", [r, g, b]) => Some([*r, *g, *b]),
        (b"k" | b"K", [c, m, y, k]) => Some([(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)]),
        (b"sc" | b"scn" | b"SC" | b"SCN", [v]) => Some([*v; 3]),
        (b"sc" | b"scn" | b"SC" | b"SCN", [r, g, b]) => Some([*r, *g, *b]),
        (b"sc" | b"scn" | b"SC" | b"SCN", [c, m, y, k]) => Some([(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)]),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScanKind {
    Path,
    Inline,
    Xobject,
    Shading,
    Text,
}

#[derive(Clone, Debug)]
pub(crate) struct ScanObject {
    pub kind: ScanKind,
    /// Operator indexes of the object itself (a path's first construction operator to its painting
    /// operator; a `Do`, `BI` or `sh`; `BT` … `ET`).
    pub first: usize,
    pub last: usize,
    /// The smallest span that can be lifted out and put back elsewhere: the outermost `q … Q`
    /// group that holds only this object, else the object itself.
    pub unit: (usize, usize),
    /// Whether the unit is a self-contained group.
    pub scoped: bool,
    /// State before the unit's first operator and after its last (arranging only).
    pub before: Option<GState>,
    pub after: Option<GState>,
    pub mc: Vec<usize>,
    /// A path that also clips what follows (`W f`); lifting it out would change that.
    pub own_clip: bool,
    /// Other operators interleave its construction, so its bytes are not one clean run.
    pub tangled: bool,
    pub piece: usize,
    pub path: Option<PathData>,
    /// State at the object, for placement (`ctm`) and style.
    pub ctm: Matrix,
}

#[derive(Clone, Debug)]
pub(crate) struct PathData {
    pub path: Arc<BezPath>,
    pub filled: bool,
    pub stroked: bool,
    pub even_odd: bool,
    pub closed: bool,
    pub line_width: f64,
    pub fill: Option<[f64; 3]>,
    pub stroke: Option<[f64; 3]>,
    pub rect: [f64; 4],
    pub visible: Option<[f64; 4]>,
}

#[derive(Clone, Debug)]
pub(crate) struct Scope {
    pub open: usize,
    pub close: usize,
    pub pre: Option<GState>,
    pub mc: Vec<usize>,
}

/// Where a clipping path was built, to draw it again somewhere else.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClipInfo {
    pub first: usize,
    pub ctm: Matrix,
}

pub(crate) struct Scan {
    pub objects: Vec<ScanObject>,
    pub scopes: Vec<Scope>,
    /// By the index of the operator that painted (`n`, `f` …) the clip.
    pub clips: BTreeMap<usize, ClipInfo>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum XKind {
    Image,
    Form,
}

struct Frame {
    saved: GState,
    open: usize,
    objects_at: usize,
    mc_len: usize,
}

fn finite(op: &Op) -> bool {
    op.operands.iter().all(|o| o.as_f64().is_none_or(|v| v.is_finite() && v.abs() <= MAX_COORDINATE))
}

fn intersect(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r.iter().all(|v| v.is_finite()) && r[2] > r[0] && r[3] > r[1]).then_some(r)
}

/// Walk the operators once, collecting objects in drawing order. `states` keeps the graphics
/// state around each unit (needed to arrange; costs memory per object).
pub(crate) fn scan(ops: &[Op], pieces: &Pieces, xobjects: &BTreeMap<Vec<u8>, XKind>, page_clip: [f64; 4], states: bool) -> Result<Scan, EditError> {
    let mut st = GState::initial(page_clip);
    let mut stack: Vec<Frame> = Vec::new();
    let mut objects: Vec<ScanObject> = Vec::new();
    let mut scopes: Vec<Scope> = Vec::new();
    let mut clips: BTreeMap<usize, ClipInfo> = BTreeMap::new();
    // Only optional content (layers) is kept in place: other marked content is tagging, which
    // producers also leave unbalanced across q/Q, and moving a shape does not change how it looks.
    let mut mc: Vec<usize> = Vec::new();
    let mut marks: Vec<bool> = Vec::new();
    let mut path = BezPath::new();
    let mut path_first: Option<usize> = None;
    let mut tangled = false;
    let mut pending_clip: Option<bool> = None;
    let mut bt: Option<(usize, Option<GState>, Vec<usize>)> = None;
    let point = |st: &GState, x: f64, y: f64| {
        let (x, y) = st.ctm.apply(x, y);
        Point::new(x, y)
    };
    for (i, op) in ops.iter().enumerate() {
        if objects.len() > MAX_SCAN_OBJECTS {
            return Err(EditError::Invalid("this page has too many objects".into()));
        }
        if !finite(op) {
            return Err(EditError::Invalid("the page content has invalid coordinates".into()));
        }
        let name = op.op.as_slice();
        let is_path_op = matches!(name, b"m" | b"l" | b"c" | b"v" | b"y" | b"re" | b"h" | b"W" | b"W*");
        if path_first.is_some() && !is_path_op && !matches!(name, b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n") {
            tangled = true;
        }
        match name {
            b"q" => {
                if stack.len() >= MAX_STACK {
                    return Err(EditError::Invalid("the page graphics state is nested too deeply".into()));
                }
                stack.push(Frame { saved: st.clone(), open: i, objects_at: objects.len(), mc_len: mc.len() });
            }
            b"Q" => {
                if let Some(frame) = stack.pop() {
                    let count = objects.len() - frame.objects_at;
                    if count == 1 && frame.mc_len == mc.len() {
                        scopes.push(Scope { open: frame.open, close: i, pre: states.then(|| frame.saved.clone()), mc: mc.clone() });
                        if let Some(obj) = objects.get_mut(frame.objects_at) {
                            obj.unit = (frame.open, i);
                            obj.scoped = true;
                            obj.before = states.then(|| frame.saved.clone());
                            obj.after = states.then(|| frame.saved.clone());
                        }
                    } else if states {
                        scopes.push(Scope { open: frame.open, close: i, pre: Some(frame.saved.clone()), mc: mc.clone() });
                    }
                    st = frame.saved;
                }
            }
            b"cm" => {
                if let Some(m) = op.nums::<6>() {
                    st.ctm = Matrix(m).then(&st.ctm);
                }
            }
            b"w" => {
                if let Some(v) = op.num(0) {
                    st.line_width = v;
                }
            }
            b"J" => st.cap = op.num(0).map_or(0, |v| v as i64),
            b"j" => st.join = op.num(0).map_or(0, |v| v as i64),
            b"M" => st.miter = op.num(0).unwrap_or(10.0),
            b"d" => st.dash = Some(op.operands.clone()),
            b"gs" => {
                if let Some(n) = op.name(0) {
                    st.gs.push(n.to_vec());
                }
            }
            b"g" | b"rg" | b"k" => st.fill = vec![(op.op.clone(), op.operands.clone())],
            b"G" | b"RG" | b"K" => st.stroke = vec![(op.op.clone(), op.operands.clone())],
            b"cs" => st.fill = vec![(op.op.clone(), op.operands.clone())],
            b"CS" => st.stroke = vec![(op.op.clone(), op.operands.clone())],
            b"sc" | b"scn" => {
                let keep = st.fill.first().filter(|(n, _)| n == b"cs").cloned();
                st.fill = keep.into_iter().chain([(op.op.clone(), op.operands.clone())]).collect();
            }
            b"SC" | b"SCN" => {
                let keep = st.stroke.first().filter(|(n, _)| n == b"CS").cloned();
                st.stroke = keep.into_iter().chain([(op.op.clone(), op.operands.clone())]).collect();
            }
            b"BDC" | b"BMC" => {
                let layer = name == b"BDC" && op.name(0) == Some(b"OC");
                if layer {
                    mc.push(i);
                }
                marks.push(layer);
            }
            b"EMC" => {
                if marks.pop() == Some(true) {
                    mc.pop();
                }
            }
            b"m" | b"l" | b"c" | b"v" | b"y" | b"re" | b"h" if bt.is_none() => {
                path_first.get_or_insert(i);
                if path.elements().len() > MAX_PATH_ELEMENTS {
                    return Err(EditError::Invalid("a path on this page is too complex".into()));
                }
                match name {
                    b"m" => {
                        if let Some([x, y]) = op.nums::<2>() {
                            path.move_to(point(&st, x, y));
                        }
                    }
                    b"l" => {
                        if let Some([x, y]) = op.nums::<2>() {
                            path.line_to(point(&st, x, y));
                        }
                    }
                    b"c" => {
                        if let Some([x1, y1, x2, y2, x3, y3]) = op.nums::<6>() {
                            path.curve_to(point(&st, x1, y1), point(&st, x2, y2), point(&st, x3, y3));
                        }
                    }
                    b"v" => {
                        if let Some([x2, y2, x3, y3]) = op.nums::<4>()
                            && let Some(cur) = path.elements().last().and_then(|e| e.end_point())
                        {
                            path.curve_to(cur, point(&st, x2, y2), point(&st, x3, y3));
                        }
                    }
                    b"y" => {
                        if let Some([x1, y1, x3, y3]) = op.nums::<4>() {
                            let end = point(&st, x3, y3);
                            path.curve_to(point(&st, x1, y1), end, end);
                        }
                    }
                    b"re" => {
                        if let Some([x, y, w, h]) = op.nums::<4>() {
                            path.move_to(point(&st, x, y));
                            path.line_to(point(&st, x + w, y));
                            path.line_to(point(&st, x + w, y + h));
                            path.line_to(point(&st, x, y + h));
                            path.close_path();
                        }
                    }
                    _ => path.close_path(),
                }
            }
            b"W" | b"W*" if bt.is_none() => {
                path_first.get_or_insert(i);
                pending_clip = Some(name == b"W*");
            }
            b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n" => {
                if let Some(first) = path_first.take() {
                    let filled = matches!(name, b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*");
                    let stroked = matches!(name, b"S" | b"s" | b"B" | b"B*" | b"b" | b"b*");
                    let clip_kind = pending_clip.take();
                    let done = std::mem::take(&mut path);
                    let before = st.clone();
                    if filled || stroked {
                        let scale = (st.ctm.0[0] * st.ctm.0[3] - st.ctm.0[1] * st.ctm.0[2]).abs().sqrt();
                        let pad = if stroked { (st.line_width.abs() * scale / 2.0).max(0.0) } else { 0.0 };
                        let bb = done.bounding_box();
                        let rect = [bb.x0 - pad, bb.y0 - pad, bb.x1 + pad, bb.y1 + pad];
                        let valid = rect.iter().all(|v| v.is_finite() && v.abs() <= MAX_COORDINATE);
                        let data = PathData {
                            path: Arc::new(done.clone()),
                            filled,
                            stroked,
                            even_odd: matches!(name, b"f*" | b"B*" | b"b*"),
                            closed: matches!(name, b"s" | b"b" | b"b*"),
                            line_width: st.line_width,
                            fill: filled.then(|| colour_of(&before.fill)).flatten(),
                            stroke: stroked.then(|| colour_of(&before.stroke)).flatten(),
                            rect: if valid { rect } else { [0.0; 4] },
                            visible: if valid { intersect(rect, st.clip_rect) } else { None },
                        };
                        objects.push(ScanObject {
                            kind: ScanKind::Path,
                            first,
                            last: i,
                            unit: (first, i),
                            scoped: false,
                            before: states.then(|| before.clone()),
                            after: None,
                            mc: mc.clone(),
                            own_clip: clip_kind.is_some(),
                            tangled,
                            piece: pieces.piece_of(ops.get(first).map_or(0, |o| o.span.start)),
                            path: Some(data),
                            ctm: before.ctm,
                        });
                    }
                    if let Some(even_odd) = clip_kind {
                        let bb = done.bounding_box();
                        st.clip_rect = intersect(st.clip_rect, [bb.x0, bb.y0, bb.x1, bb.y1]).unwrap_or([0.0; 4]);
                        let _ = even_odd;
                        clips.insert(i, ClipInfo { first, ctm: st.ctm });
                        st.clip.push(i);
                    }
                    if (filled || stroked)
                        && states
                        && let Some(o) = objects.last_mut()
                    {
                        o.after = Some(st.clone());
                    }
                }
                path = BezPath::new();
                pending_clip = None;
                tangled = false;
            }
            b"Do" => {
                if let Some(kind) = op.name(0).and_then(|n| xobjects.get(n)) {
                    let _ = kind;
                    objects.push(ScanObject {
                        kind: ScanKind::Xobject,
                        first: i,
                        last: i,
                        unit: (i, i),
                        scoped: false,
                        before: states.then(|| st.clone()),
                        after: states.then(|| st.clone()),
                        mc: mc.clone(),
                        own_clip: false,
                        tangled: false,
                        piece: pieces.piece_of(op.span.start),
                        path: None,
                        ctm: st.ctm,
                    });
                }
            }
            b"BI" => {
                let rect = st.ctm.bbox([0.0, 0.0, 1.0, 1.0]);
                let valid = rect.iter().all(|v| v.is_finite() && v.abs() <= MAX_COORDINATE);
                let mut unit = BezPath::new();
                for (k, (x, y)) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].into_iter().enumerate() {
                    let p = point(&st, x, y);
                    if k == 0 {
                        unit.move_to(p);
                    } else {
                        unit.line_to(p);
                    }
                }
                unit.close_path();
                objects.push(ScanObject {
                    kind: ScanKind::Inline,
                    first: i,
                    last: i,
                    unit: (i, i),
                    scoped: false,
                    before: states.then(|| st.clone()),
                    after: states.then(|| st.clone()),
                    mc: mc.clone(),
                    own_clip: false,
                    tangled: false,
                    piece: pieces.piece_of(op.span.start),
                    path: Some(PathData {
                        path: Arc::new(unit),
                        filled: true,
                        stroked: false,
                        even_odd: false,
                        closed: true,
                        line_width: 0.0,
                        fill: None,
                        stroke: None,
                        rect: if valid { rect } else { [0.0; 4] },
                        visible: if valid { intersect(rect, st.clip_rect) } else { None },
                    }),
                    ctm: st.ctm,
                });
            }
            b"sh" => objects.push(ScanObject {
                kind: ScanKind::Shading,
                first: i,
                last: i,
                unit: (i, i),
                scoped: false,
                before: states.then(|| st.clone()),
                after: states.then(|| st.clone()),
                mc: mc.clone(),
                own_clip: false,
                tangled: false,
                piece: pieces.piece_of(op.span.start),
                path: None,
                ctm: st.ctm,
            }),
            b"BT" => bt = Some((i, states.then(|| st.clone()), mc.clone())),
            b"ET" => {
                if let Some((first, before, bt_mc)) = bt.take() {
                    objects.push(ScanObject {
                        kind: ScanKind::Text,
                        first,
                        last: i,
                        unit: (first, i),
                        scoped: false,
                        before,
                        after: states.then(|| st.clone()),
                        mc: bt_mc,
                        own_clip: false,
                        tangled: false,
                        piece: pieces.piece_of(ops.get(first).map_or(0, |o| o.span.start)),
                        path: None,
                        ctm: st.ctm,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(Scan { objects, scopes, clips })
}

/// One vector path or inline image of a page, as listed by [`path_objects`].
#[derive(Clone, Debug)]
pub struct PathObject {
    /// Zero-based position in the page's path inventory (the number [`edit_paths`] takes).
    pub index: usize,
    pub inline_image: bool,
    /// Bounds in user space, strokes included; `visible_rect` is clipped to the page and clips.
    pub rect: [f64; 4],
    pub visible_rect: [f64; 4],
    pub filled: bool,
    pub stroked: bool,
    /// RGB of the fill / outline; `None` for a pattern, shading or colour space it cannot reduce.
    pub fill: Option<[f64; 3]>,
    pub stroke: Option<[f64; 3]>,
    pub line_width: f64,
    pub even_odd: bool,
    /// The shape also sets a clipping path for what follows; only deleting is offered for it.
    pub clips: bool,
    /// Whether move/resize/turn and recolour are supported for this one.
    pub editable: bool,
    path: Arc<BezPath>,
    scale: f64,
}

impl PathObject {
    /// Whether `point` (user space) is on the shape: inside a fill, or within `tolerance` points
    /// of the outline (and of the line's half width) for strokes.
    pub fn contains(&self, point: [f64; 2], tolerance: f64) -> bool {
        if !point.iter().all(|v| v.is_finite()) || !tolerance.is_finite() {
            return false;
        }
        let r = self.visible_rect;
        let t = tolerance.max(0.0);
        if point[0] < r[0] - t || point[0] > r[2] + t || point[1] < r[1] - t || point[1] > r[3] + t {
            return false;
        }
        let p = Point::new(point[0], point[1]);
        if self.filled {
            let w = self.path.winding(p);
            if if self.even_odd { w % 2 != 0 } else { w != 0 } {
                return true;
            }
        }
        if self.stroked {
            let reach = (self.line_width.abs() * self.scale / 2.0).max(0.0) + t;
            return self.path.segments().any(|seg| seg.nearest(p, 1e-3).distance_sq <= reach * reach);
        }
        // Zero-sized fills (hairlines) are still hit within tolerance.
        self.filled && t > 0.0 && self.path.segments().any(|seg| seg.nearest(p, 1e-3).distance_sq <= t * t)
    }
}

/// What can change about a path object.
#[derive(Clone, Debug, PartialEq)]
pub enum PathChange {
    /// Apply this user-space transform to the shape and everything that belongs to it (move,
    /// resize, rotate, flip).
    Transform([f64; 6]),
    Delete,
    Style(PathStyle),
}

/// New paint for a path: `Some(None)` removes the fill (or outline), `Some(Some(rgb))` sets it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PathStyle {
    pub fill: Option<Option<[f64; 3]>>,
    pub stroke: Option<Option<[f64; 3]>>,
    pub line_width: Option<f64>,
}

/// A page's content loaded for scanning.
pub(crate) struct Loaded {
    pub streams: Vec<(Object, Vec<u8>)>,
    pub pieces: Pieces,
    pub ops: Vec<Op>,
    pub page: pdfcraft_model::Page,
    pub excluded: BTreeSet<ObjRef>,
}

pub(crate) fn load(doc: &Document, page: usize) -> Result<Loaded, EditError> {
    let streams = crate::objects::checked_streams(doc, page)?;
    let p = pdfcraft_model::pages(doc).into_iter().nth(page).ok_or(EditError::NoSuchPage(page))?;
    let pieces = Pieces::join(&streams.iter().map(|(_, b)| b.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let excluded = crate::list_added(doc).into_iter().filter(|a| a.page == page).map(|a| a.obj).collect();
    Ok(Loaded { streams, pieces, ops, page: p, excluded })
}

pub(crate) fn xobject_kinds(doc: &Document, page: &pdfcraft_model::Page) -> BTreeMap<Vec<u8>, XKind> {
    let mut out = BTreeMap::new();
    let xo = page
        .dict
        .get(b"Resources")
        .map(|r| doc.resolve(r))
        .and_then(|r| r.as_dict().and_then(|d| d.get(b"XObject").map(|x| doc.resolve(x))).and_then(|x| x.as_dict().cloned()))
        .unwrap_or_default();
    for (name, value) in xo.iter() {
        if let Object::Stream(s) = &*doc.resolve(value) {
            match s.dict.name(b"Subtype") {
                Some(b"Image") => {
                    out.insert(name.clone(), XKind::Image);
                }
                Some(b"Form") => {
                    out.insert(name.clone(), XKind::Form);
                }
                _ => {}
            }
        }
    }
    out
}

pub(crate) fn scan_page(doc: &Document, loaded: &Loaded, states: bool) -> Result<Scan, EditError> {
    scan(&loaded.ops, &loaded.pieces, &xobject_kinds(doc, &loaded.page), loaded.page.crop(doc), states)
}

/// Scan objects that belong to the path inventory, with their inventory index.
pub(crate) fn inventory_of(scan: &Scan, loaded: &Loaded) -> Vec<usize> {
    scan.objects
        .iter()
        .enumerate()
        .filter(|(_, o)| matches!(o.kind, ScanKind::Path | ScanKind::Inline))
        .filter(|(_, o)| {
            let owned = loaded.streams.get(o.piece).and_then(|(r, _)| r.as_ref()).is_some_and(|r| loaded.excluded.contains(&r));
            !owned && o.path.as_ref().is_some_and(|p| p.visible.is_some() && p.rect[2] > p.rect[0] && p.rect[3] > p.rect[1])
        })
        .map(|(i, _)| i)
        .collect()
}

fn describe(index: usize, o: &ScanObject) -> Option<PathObject> {
    let p = o.path.as_ref()?;
    let scale = (o.ctm.0[0] * o.ctm.0[3] - o.ctm.0[1] * o.ctm.0[2]).abs().sqrt();
    Some(PathObject {
        index,
        inline_image: o.kind == ScanKind::Inline,
        rect: p.rect,
        visible_rect: p.visible?,
        filled: o.kind == ScanKind::Path && p.filled,
        stroked: p.stroked,
        fill: p.fill,
        stroke: p.stroke,
        line_width: p.line_width,
        even_odd: p.even_odd,
        clips: o.own_clip,
        editable: !o.tangled && (!o.own_clip || o.scoped),
        path: p.path.clone(),
        scale,
    })
}

/// The vector paths and inline images page `page` (0-based) draws, in drawing order. The ones
/// that are not drawn at all (outside the page or its clips, or empty) are not listed. At most
/// [`MAX_SCAN_OBJECTS`] objects are scanned.
pub fn path_objects(doc: &Document, page: usize) -> Result<Vec<PathObject>, EditError> {
    let loaded = load(doc, page)?;
    let scan = scan_page(doc, &loaded, false)?;
    Ok(inventory_of(&scan, &loaded).into_iter().enumerate().filter_map(|(n, i)| describe(n, scan.objects.get(i)?)).collect())
}

/// The same inventory for mixed selection, empty when the page has more than
/// [`MAX_SELECTABLE_PATHS`] paths (a CAD drawing is not a place to select every line).
pub(crate) fn selectable_paths(doc: &Document, page: usize) -> Result<Vec<PathObject>, EditError> {
    let loaded = load(doc, page)?;
    let scan = match scan_page(doc, &loaded, false) {
        Ok(s) => s,
        Err(_) => return Ok(Vec::new()),
    };
    let inventory = inventory_of(&scan, &loaded);
    if inventory.len() > MAX_SELECTABLE_PATHS {
        return Ok(Vec::new());
    }
    Ok(inventory.into_iter().enumerate().filter_map(|(n, i)| describe(n, scan.objects.get(i)?)).collect())
}

fn paint_operator(filled: bool, stroked: bool, even_odd: bool, closed: bool) -> Option<&'static str> {
    Some(match (filled, stroked, even_odd, closed) {
        (true, false, false, _) => "f",
        (true, false, true, _) => "f*",
        (false, true, _, false) => "S",
        (false, true, _, true) => "s",
        (true, true, false, false) => "B",
        (true, true, true, false) => "B*",
        (true, true, false, true) => "b",
        (true, true, true, true) => "b*",
        (false, false, _, _) => return None,
    })
}

fn rgb_op(name: &str, c: [f64; 3]) -> Op {
    Op::new(name, c.iter().map(|v| num(v.clamp(0.0, 1.0))).collect())
}

pub(crate) fn bytes_between(loaded: &Loaded, from: usize, to: usize) -> Result<&[u8], EditError> {
    let a = loaded.ops.get(from).ok_or_else(|| EditError::Invalid("the object operators are missing".into()))?.span.start;
    let b = loaded.ops.get(to).ok_or_else(|| EditError::Invalid("the object operators are missing".into()))?.span.end;
    loaded.pieces.data().get(a..b).ok_or_else(|| EditError::Invalid("the object bytes are out of range".into()))
}

fn local_matrix(placement: Matrix, transform: [f64; 6]) -> Result<Matrix, EditError> {
    if !transform.iter().all(|v| v.is_finite() && v.abs() <= 1e12) {
        return Err(EditError::Invalid("the transform must be finite and no larger than 1e12".into()));
    }
    let inverse = placement.invert().ok_or_else(|| EditError::Invalid("the object has no area".into()))?;
    let local = placement.then(&Matrix(transform)).then(&inverse);
    if !local.0.iter().all(|v| v.is_finite() && v.abs() <= 1e12) {
        return Err(EditError::Invalid("the transform is too large".into()));
    }
    Ok(local)
}

/// Apply one change to path object `index` (from [`path_objects`]).
pub fn edit_path(doc: &mut Document, page: usize, index: usize, change: &PathChange) -> Result<(), EditError> {
    edit_paths(doc, page, &[(index, change.clone())])
}

/// Apply changes to several path objects in one rewrite; nothing changes if any is refused.
pub fn edit_paths(doc: &mut Document, page: usize, changes: &[(usize, PathChange)]) -> Result<(), EditError> {
    if changes.is_empty() {
        return Ok(());
    }
    if changes.len() > crate::objects::MAX_MOVE_OBJECTS {
        return Err(EditError::Invalid("select at most 1000 objects at a time".into()));
    }
    let loaded = load(doc, page)?;
    let scan = scan_page(doc, &loaded, true)?;
    let inventory = inventory_of(&scan, &loaded);
    let mut edits: Vec<(std::ops::Range<usize>, Vec<u8>)> = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, change) in changes {
        if !seen.insert(*index) {
            return Err(EditError::Invalid("a shape was selected more than once".into()));
        }
        let object = inventory
            .get(*index)
            .and_then(|i| scan.objects.get(*i))
            .ok_or_else(|| EditError::Invalid(format!("page {} has no shape {}", page + 1, index + 1)))?;
        let data = object.path.as_ref().ok_or_else(|| EditError::Invalid("the shape has no geometry".into()))?;
        if object.tangled {
            return Err(EditError::Invalid("this shape is interleaved with other operators and cannot be edited".into()));
        }
        let (start, end, replacement) = match change {
            PathChange::Delete => {
                let whole = if object.scoped { object.unit } else { (object.first, object.last) };
                let mut replacement = Vec::new();
                if object.own_clip && !object.scoped {
                    // Keep what the shape clips: the path (it already holds `W`) ends in `n`.
                    replacement.extend_from_slice(bytes_between(&loaded, object.first, object.last.saturating_sub(1))?);
                    replacement.extend_from_slice(b"\nn\n");
                }
                (whole.0, whole.1, replacement)
            }
            PathChange::Transform(t) => {
                if object.own_clip && !object.scoped {
                    return Err(EditError::Invalid("this shape also clips what follows; it can be deleted but not moved".into()));
                }
                let whole = if object.scoped { object.unit } else { (object.first, object.last) };
                let placement = object.before.as_ref().map_or(object.ctm, |s| s.ctm);
                let local = local_matrix(placement, *t)?;
                let mut replacement = serialize_ops(&[Op::new("q", vec![]), Op::new("cm", local.0.map(Object::Real).to_vec())]);
                replacement.extend_from_slice(bytes_between(&loaded, whole.0, whole.1)?);
                replacement.extend_from_slice(b"\nQ\n");
                (whole.0, whole.1, replacement)
            }
            PathChange::Style(style) => {
                if object.kind != ScanKind::Path {
                    return Err(EditError::Invalid("an inline image has no fill or outline to change".into()));
                }
                if object.own_clip {
                    return Err(EditError::Invalid("this shape also clips what follows; it can be deleted but not recoloured".into()));
                }
                let filled = style.fill.map_or(data.filled, |f| f.is_some());
                let stroked = style.stroke.map_or(data.stroked, |s| s.is_some());
                let paint = paint_operator(filled, stroked, data.even_odd, data.closed)
                    .ok_or_else(|| EditError::Invalid("a shape needs a fill or an outline; delete it instead".into()))?;
                let mut ops = vec![Op::new("q", vec![])];
                if let Some(Some(c)) = style.fill {
                    ops.push(rgb_op("rg", c));
                }
                if let Some(Some(c)) = style.stroke {
                    ops.push(rgb_op("RG", c));
                }
                if let Some(w) = style.line_width {
                    if !w.is_finite() || !(0.0..=10_000.0).contains(&w) {
                        return Err(EditError::Invalid("the line width must be between 0 and 10000 points".into()));
                    }
                    ops.push(Op::new("w", vec![num(w)]));
                }
                let mut replacement = serialize_ops(&ops);
                replacement.extend_from_slice(bytes_between(&loaded, object.first, object.last.saturating_sub(1))?);
                replacement.push(b'\n');
                replacement.extend_from_slice(&serialize_ops(&[Op::new(paint, vec![]), Op::new("Q", vec![])]));
                (object.first, object.last, replacement)
            }
        };
        let a = loaded.ops.get(start).map(|o| o.span.start);
        let b = loaded.ops.get(end).map(|o| o.span.end);
        let (Some(a), Some(b)) = (a, b) else { return Err(EditError::Invalid("the shape operators are missing".into())) };
        edits.push((a..b, replacement));
    }
    edits.sort_by_key(|(r, _)| (r.start, r.end));
    if edits.windows(2).any(|w| w[0].0.end > w[1].0.start) {
        return Err(EditError::Invalid("the selected shapes overlap in the page content".into()));
    }
    let data = loaded.pieces.splice(edits);
    let contents = crate::text::rewritten_contents(doc, &loaded.streams, data);
    doc.update_dict(loaded.page.obj, |d| d.set(b"Contents".to_vec(), contents))?;
    Ok(())
}
