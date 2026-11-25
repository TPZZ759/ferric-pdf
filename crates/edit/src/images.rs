//! Edit a PDF ▸ edit existing images and grouped artwork (Image/Form XObjects painted by `Do`
//! in its own content streams), and changing one: move/resize/rotate/flip (the `Do` is wrapped in
//! `q … cm … Q` with the extra transform), replace (it draws another XObject in the same place),
//! or delete. Only the stream that draws it is rewritten, as a new object.

use kurbo::{BezPath, Point, Shape};
use pdfcraft_content::{Matrix, Op, parse, serialize_ops};
use pdfcraft_cos::{Dict, Document, ObjRef, Object, Stream};
use std::sync::Arc;

use crate::EditError;

/// An image drawn on a page.
#[derive(Clone, Debug, PartialEq)]
pub struct PageImage {
    /// Its box in user space.
    pub rect: [f64; 4],
    /// Visible frame after page and analytic path bounds. Hit testing also respects curve
    /// interiors, winding rules and holes, rather than intercepting their empty areas.
    pub visible_rect: Option<[f64; 4]>,
    /// Current page/path clip in user space. A private crop transforms with its image.
    pub clip_rect: Option<[f64; 4]>,
    /// The placement: image unit square or Form coordinates → user space.
    pub matrix: [f64; 6],
    /// The XObject resource name and object.
    pub name: String,
    pub object: Option<ObjRef>,
    /// Whether this is grouped Form artwork, edited as a whole (including its nested content).
    pub is_form: bool,
    /// Pixel size; zero for vector/grouped Form artwork.
    pub width: u32,
    pub height: u32,
    /// Primary raster Image XObject inside a single-image Form XObject (common in Word,
    /// PowerPoint, Figma, Canva, Chrome and InDesign PDFs). `None` for direct images or
    /// vector/multi-image Forms.
    pub inner_image: Option<ObjRef>,
    /// Pixel `(width, height)` of `inner_image` when present, else `(0, 0)`.
    pub inner_pixels: (u32, u32),
    stream: usize,
    op: usize,
    /// CTM before `Do`, excluding a Form's own Matrix.
    draw_matrix: [f64; 6],
    /// Local bounds before `matrix` (`[0, 0, 1, 1]` for images, `/BBox` for Forms).
    local_bounds: [f64; 4],
    clips: Vec<ClipPath>,
}

impl PageImage {
    /// The content stream and the operator in it that draw this image (for rewriting it).
    pub(crate) fn location(&self) -> (usize, usize) {
        (self.stream, self.op)
    }

    /// The raster Image XObject backing this placement: `self.object` for direct images, or
    /// `self.inner_image` for single-image Form XObjects.
    pub fn raster_object(&self) -> Option<ObjRef> {
        if self.is_form { self.inner_image } else { self.object }
    }

    /// Pixel `(width, height)` of the underlying raster image, or `(0, 0)` for pure vector/grouped
    /// Form artwork without a single primary raster image.
    pub fn pixel_dimensions(&self) -> (u32, u32) {
        if self.is_form { self.inner_pixels } else { (self.width, self.height) }
    }

    /// Whether a user-space point belongs to the placed artwork and every active clip.
    pub fn contains(&self, point: [f64; 2]) -> bool {
        if !point.iter().all(|v| v.is_finite()) {
            return false;
        }
        let Some(bounds) = self.visible_rect else {
            return false;
        };
        if point[0] < bounds[0] || point[0] > bounds[2] || point[1] < bounds[1] || point[1] > bounds[3] {
            return false;
        }
        if !self.is_form {
            let Some(inverse) = Matrix(self.matrix).invert() else {
                return false;
            };
            let (x, y) = inverse.apply(point[0], point[1]);
            if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
                return false;
            }
        }
        self.clips.iter().all(|clip| {
            let winding = clip.path.winding(Point::new(point[0], point[1]));
            if clip.even_odd { winding % 2 != 0 } else { winding != 0 }
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ClipPath {
    path: Arc<BezPath>,
    even_odd: bool,
}

fn streams(doc: &Document, page: &Dict) -> Vec<(Object, Vec<u8>)> {
    let list: Vec<Object> = match page.get(b"Contents") {
        None => Vec::new(),
        Some(c) => match &*doc.resolve(c) {
            Object::Array(a) => a.clone(),
            _ => vec![c.clone()],
        },
    };
    list.into_iter()
        .map(|o| {
            let data = match &*doc.resolve(&o) {
                Object::Stream(s) => s.decoded().unwrap_or_default(),
                _ => Vec::new(),
            };
            (o, data)
        })
        .collect()
}

fn page_of(doc: &Document, page: usize) -> Result<pdfcraft_model::Page, EditError> {
    pdfcraft_model::pages(doc).into_iter().nth(page).ok_or(EditError::NoSuchPage(page))
}

fn xobjects(doc: &Document, page: &Dict) -> Dict {
    page.get(b"Resources")
        .map(|r| doc.resolve(r))
        .and_then(|r| r.as_dict().and_then(|d| d.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned())))
        .unwrap_or_default()
}

fn intersection(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r.iter().all(|v| v.is_finite()) && r[2] > r[0] && r[3] > r[1]).then_some(r)
}

#[derive(Clone)]
struct Placement {
    matrix: Matrix,
    clip: [f64; 4],
    clips: Vec<ClipPath>,
}

/// Path coordinates are transformed when constructed; q/Q save clips, not the current path.
struct ImageState {
    placement: Placement,
    stack: Vec<Placement>,
    path: BezPath,
    pending_clip: Option<bool>,
}

impl ImageState {
    fn new(matrix: Matrix, clip: [f64; 4], clips: Vec<ClipPath>) -> Self {
        Self { placement: Placement { matrix, clip, clips }, stack: Vec::new(), path: BezPath::new(), pending_clip: None }
    }

    fn point(&self, x: f64, y: f64) -> Point {
        let (x, y) = self.placement.matrix.apply(x, y);
        Point::new(x, y)
    }

    fn apply(&mut self, op: &Op) -> Result<(), EditError> {
        if matches!(op.op.as_slice(), b"cm" | b"m" | b"l" | b"c" | b"v" | b"y" | b"re")
            && op.operands.iter().any(|v| v.as_f64().is_some_and(|v| !v.is_finite() || v.abs() > 1e12))
        {
            return Err(EditError::Invalid("the image path contains invalid coordinates".into()));
        }
        if self.path.elements().len() > 16384 || self.stack.len() > 4096 || self.placement.clips.len() > 256 {
            return Err(EditError::Invalid("the image clip or graphics state exceeds its complexity budget".into()));
        }
        match op.op.as_slice() {
            b"q" => self.stack.push(self.placement.clone()),
            b"Q" => {
                if let Some(saved) = self.stack.pop() {
                    self.placement = saved;
                }
            }
            b"cm" => {
                if let Some(m) = op.nums::<6>() {
                    self.placement.matrix = Matrix(m).then(&self.placement.matrix);
                }
            }
            b"m" => {
                if let Some([x, y]) = op.nums::<2>() {
                    self.path.move_to(self.point(x, y));
                }
            }
            b"l" => {
                if let Some([x, y]) = op.nums::<2>() {
                    self.path.line_to(self.point(x, y));
                }
            }
            b"c" => {
                if let Some([x1, y1, x2, y2, x3, y3]) = op.nums::<6>() {
                    self.path.curve_to(self.point(x1, y1), self.point(x2, y2), self.point(x3, y3));
                }
            }
            b"v" => {
                if let Some([x1, y1, x2, y2]) = op.nums::<4>()
                    && let Some(current) = self.path.elements().last().and_then(|e| e.end_point())
                {
                    self.path.curve_to(current, self.point(x1, y1), self.point(x2, y2));
                }
            }
            b"y" => {
                if let Some([x1, y1, x2, y2]) = op.nums::<4>() {
                    let end = self.point(x2, y2);
                    self.path.curve_to(self.point(x1, y1), end, end);
                }
            }
            b"h" => self.path.close_path(),
            b"re" => {
                if let Some([x, y, w, h]) = op.nums::<4>() {
                    self.path.move_to(self.point(x, y));
                    self.path.line_to(self.point(x + w, y));
                    self.path.line_to(self.point(x + w, y + h));
                    self.path.line_to(self.point(x, y + h));
                    self.path.close_path();
                }
            }
            b"W" => self.pending_clip = Some(false),
            b"W*" => self.pending_clip = Some(true),
            b"n" | b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" => {
                if let Some(even_odd) = self.pending_clip.take() {
                    // Filling/clipping implicitly closes open subpaths. BezPath's winding
                    // follows the same rule, and its bounds use cubic extrema, not controls.
                    let bounds = self.path.bounding_box();
                    self.placement.clip = intersection(self.placement.clip, [bounds.x0, bounds.y0, bounds.x1, bounds.y1]).unwrap_or([0.0; 4]);
                    self.placement.clips.push(ClipPath { path: Arc::new(std::mem::take(&mut self.path)), even_odd });
                }
                self.path = BezPath::new();
            }
            _ => {}
        }
        Ok(())
    }
}

/// Maximum nesting depth when inspecting a Form XObject for a single primary raster image.
const MAX_INNER_FORM_DEPTH: usize = 8;
/// Maximum Form XObjects entered while inspecting one Form placement.
const MAX_INNER_FORM_VISITS: usize = 32;

/// A single primary raster image found inside a Form XObject, along with the chain of XObject
/// resource names leading from the outer Form down to that raster image.
struct InnerRaster {
    image: ObjRef,
    width: u32,
    height: u32,
    chain: Vec<Vec<u8>>,
}

/// Inspect a Form XObject stream for a single primary raster Image XObject (including through
/// nested Forms). Returns `None` if the Form draws zero raster images, more than one raster
/// image (or an inline image), or draws the same raster image more than once.
fn detect_single_inner_image(doc: &Document, form: &Stream, form_ref: Option<ObjRef>, parent_resources: &Dict) -> Option<InnerRaster> {
    struct Walk {
        seen: Vec<ObjRef>,
        visits: usize,
        count: usize,
        hit: Option<InnerRaster>,
    }

    fn walk_form(doc: &Document, form: &Stream, parent_resources: &Dict, chain: &mut Vec<Vec<u8>>, depth: usize, w: &mut Walk) {
        if depth > MAX_INNER_FORM_DEPTH || w.visits >= MAX_INNER_FORM_VISITS || w.count > 1 {
            return;
        }
        w.visits += 1;
        let res = form.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_else(|| parent_resources.clone());
        let xo = res.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
        let Ok(data) = form.decoded_within(4 * 1024 * 1024) else {
            return;
        };
        for op in parse(&data).ops {
            if op.is("BI") {
                w.count += 2;
                return;
            }
            if !op.is("Do") {
                continue;
            }
            let Some(name) = op.name(0) else { continue };
            let Some(entry) = xo.get(name) else { continue };
            let obj = doc.resolve(entry);
            let Object::Stream(s) = &*obj else { continue };
            match s.dict.name(b"Subtype") {
                Some(b"Image") => {
                    w.count += 1;
                    if w.count > 1 {
                        return;
                    }
                    let Some(img_ref) = entry.as_ref() else {
                        w.count += 1;
                        return;
                    };
                    let width = s.dict.int(b"Width").unwrap_or(0).clamp(0, u32::MAX as i64) as u32;
                    let height = s.dict.int(b"Height").unwrap_or(0).clamp(0, u32::MAX as i64) as u32;
                    if width == 0 || height == 0 {
                        w.count += 1;
                        return;
                    }
                    let mut full_chain = chain.clone();
                    full_chain.push(name.to_vec());
                    w.hit = Some(InnerRaster { image: img_ref, width, height, chain: full_chain });
                }
                Some(b"Form") => {
                    let child_ref = entry.as_ref();
                    if let Some(r) = child_ref {
                        if w.seen.contains(&r) {
                            continue;
                        }
                        w.seen.push(r);
                    }
                    chain.push(name.to_vec());
                    walk_form(doc, s, &res, chain, depth + 1, w);
                    chain.pop();
                    if child_ref.is_some() {
                        w.seen.pop();
                    }
                    if w.count > 1 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    let mut state = Walk { seen: form_ref.into_iter().collect(), visits: 0, count: 0, hit: None };
    let mut chain = Vec::new();
    walk_form(doc, form, parent_resources, &mut chain, 0, &mut state);
    if state.count == 1 { state.hit } else { None }
}

/// Clone a Form XObject (and any nested child Forms along `chain`) into brand-new indirect Form
/// XObject(s) whose `/Resources /XObject` swaps the leaf image reference for `new_image`, leaving
/// the original Form objects untouched for any other placement.
fn clone_form_replacing_inner(
    doc: &mut Document,
    form: &Stream,
    parent_resources: &Dict,
    chain: &[Vec<u8>],
    new_image: ObjRef,
) -> Result<ObjRef, EditError> {
    let (first, rest) = chain.split_first().ok_or_else(|| EditError::Invalid("missing inner image path in Form XObject".into()))?;
    let mut res = form.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_else(|| parent_resources.clone());
    let mut xo = res.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();

    let replacement_ref = if rest.is_empty() {
        new_image
    } else {
        let child_entry = xo.get(first).cloned().ok_or_else(|| EditError::Invalid("nested Form XObject entry is missing".into()))?;
        let child_stream = match &*doc.resolve(&child_entry) {
            Object::Stream(s) if s.dict.name(b"Subtype") == Some(b"Form") => s.clone(),
            _ => return Err(EditError::Invalid("nested XObject is not a Form".into())),
        };
        clone_form_replacing_inner(doc, &child_stream, &res, rest, new_image)?
    };

    xo.set(first.clone(), Object::Ref(replacement_ref));
    res.set(b"XObject".to_vec(), Object::Dict(xo));
    let mut dict = form.dict.clone();
    dict.remove(b"Length");
    dict.set(b"Resources".to_vec(), Object::Dict(res));
    Ok(doc.add(Object::Stream(Stream::from_raw(dict, form.raw.to_vec()))))
}

/// The images and Form artwork page `page` (0-based) draws, in drawing order.
/// Forms stay intact: single-image Forms expose their primary raster via `inner_image`.
pub fn page_images(doc: &Document, page: usize) -> Result<Vec<PageImage>, EditError> {
    let p = page_of(doc, page)?;
    let page_res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let xo = xobjects(doc, &p.dict);
    let mut out = Vec::new();
    // The graphics state carries over from one stream to the next.
    let mut state = ImageState::new(Matrix::IDENTITY, p.crop(doc), Vec::new());
    for (si, (_, data)) in streams(doc, &p.dict).into_iter().enumerate() {
        for (i, op) in parse(&data).ops.iter().enumerate() {
            state.apply(op)?;
            let ctm = state.placement.matrix;
            if op.is("Do") {
                let Some(name) = op.name(0) else { continue };
                let Some(resource) = xo.get(name) else { continue };
                let obj = doc.resolve(resource);
                let Object::Stream(s) = &*obj else { continue };
                let is_form = s.dict.name(b"Subtype") == Some(b"Form");
                let (matrix, bounds) = if is_form {
                    let Some(bounds) = s.dict.get(b"BBox").map(|v| doc.resolve(v)).and_then(|v| {
                        v.as_array().and_then(|a| {
                            if a.len() != 4 {
                                return None;
                            }
                            let mut b = [0.0; 4];
                            for (n, v) in b.iter_mut().zip(a) {
                                *n = v.as_f64()?;
                            }
                            Some(b)
                        })
                    }) else {
                        continue;
                    };
                    let matrix = match s.dict.get(b"Matrix") {
                        Some(v) => {
                            let v = doc.resolve(v);
                            let Some(m) = v.as_array().and_then(|a| Matrix::from_operands(a)) else { continue };
                            m
                        }
                        None => Matrix::IDENTITY,
                    };
                    (matrix.then(&ctm), bounds)
                } else if s.dict.name(b"Subtype") == Some(b"Image") {
                    (ctm, [0.0, 0.0, 1.0, 1.0])
                } else {
                    continue;
                };
                let rect = matrix.bbox(bounds);
                if !bounds.iter().chain(matrix.0.iter()).chain(rect.iter()).all(|v| v.is_finite())
                    || bounds[2] <= bounds[0]
                    || bounds[3] <= bounds[1]
                    || rect[2] <= rect[0]
                    || rect[3] <= rect[1]
                {
                    continue;
                }
                let (inner_image, inner_pixels) = if is_form {
                    match detect_single_inner_image(doc, s, resource.as_ref(), &page_res) {
                        Some(hit) => (Some(hit.image), (hit.width, hit.height)),
                        None => (None, (0, 0)),
                    }
                } else {
                    (None, (0, 0))
                };
                out.push(PageImage {
                    rect,
                    visible_rect: intersection(rect, state.placement.clip),
                    clip_rect: Some(state.placement.clip),
                    matrix: matrix.0,
                    name: String::from_utf8_lossy(name).into_owned(),
                    object: resource.as_ref(),
                    is_form,
                    width: if is_form { 0 } else { s.dict.int(b"Width").unwrap_or(0).clamp(0, u32::MAX as i64) as u32 },
                    height: if is_form { 0 } else { s.dict.int(b"Height").unwrap_or(0).clamp(0, u32::MAX as i64) as u32 },
                    inner_image,
                    inner_pixels,
                    stream: si,
                    op: i,
                    draw_matrix: ctm.0,
                    local_bounds: bounds,
                    clips: state.placement.clips.clone(),
                });
            }
        }
    }
    Ok(out)
}

/// The images page `page` (0-based) shows, in drawing order, including those drawn inside form
/// XObjects (Export to Word, HTML and RTF). Read-only: indexes into this list are not
/// [`page_images`] indexes, so they can't be passed to [`change_image`].
pub fn reading_images(doc: &Document, page: usize) -> Result<Vec<PageImage>, EditError> {
    /// The CTM and `q` stack carry from one page stream to the next (§7.8.2); a form starts
    /// its own.
    /// The forms being read (cycle guard) and how many were entered (the page's budget).
    struct Forms {
        path: Vec<ObjRef>,
        visits: usize,
    }
    fn walk(
        doc: &Document,
        data: &[u8],
        resources: &Dict,
        st: &mut ImageState,
        stream: usize,
        forms: &mut Forms,
        out: &mut Vec<PageImage>,
    ) -> Result<(), EditError> {
        let xo = resources.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
        for (i, op) in parse(data).ops.iter().enumerate() {
            st.apply(op)?;
            let ctm = st.placement.matrix;
            if op.is("Do") {
                let Some(name) = op.name(0) else { continue };
                if let Some(form) = crate::text::form_call(doc, resources, name, ctm, &forms.path, &mut forms.visits) {
                    if let Some(r) = form.obj {
                        forms.path.push(r);
                    }
                    let bounds =
                        xo.get(name).map(|o| doc.resolve(o)).and_then(|o| o.as_dict().and_then(|d| d.get(b"BBox")).map(|b| doc.resolve(b))).and_then(
                            |b| {
                                let a = b.as_array()?;
                                let [x0, y0, x1, y1] = a.as_slice() else { return None };
                                Some(form.ctm.bbox([x0.as_f64()?, y0.as_f64()?, x1.as_f64()?, y1.as_f64()?]))
                            },
                        );
                    let clip = bounds.map_or(st.placement.clip, |b| intersection(st.placement.clip, b).unwrap_or([0.0; 4]));
                    let mut inner = ImageState::new(form.ctm, clip, st.placement.clips.clone());
                    walk(doc, &form.data, &form.resources, &mut inner, stream, forms, out)?;
                    if form.obj.is_some() {
                        forms.path.pop();
                    }
                    continue;
                }
                let Some(r) = xo.get(name).and_then(Object::as_ref) else { continue };
                let obj = doc.get(r);
                let Object::Stream(s) = &*obj else { continue };
                if s.dict.name(b"Subtype") != Some(b"Image") {
                    continue;
                }
                out.push(PageImage {
                    rect: ctm.bbox([0.0, 0.0, 1.0, 1.0]),
                    visible_rect: intersection(ctm.bbox([0.0, 0.0, 1.0, 1.0]), st.placement.clip),
                    clip_rect: Some(st.placement.clip),
                    matrix: ctm.0,
                    name: String::from_utf8_lossy(name).into_owned(),
                    object: Some(r),
                    is_form: false,
                    width: s.dict.int(b"Width").unwrap_or(0).max(0) as u32,
                    height: s.dict.int(b"Height").unwrap_or(0).max(0) as u32,
                    inner_image: None,
                    inner_pixels: (0, 0),
                    stream,
                    op: i,
                    draw_matrix: ctm.0,
                    local_bounds: [0.0, 0.0, 1.0, 1.0],
                    clips: st.placement.clips.clone(),
                });
            }
        }
        Ok(())
    }
    let p = page_of(doc, page)?;
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let mut out = Vec::new();
    let mut st = ImageState::new(Matrix::IDENTITY, p.crop(doc), Vec::new());
    let mut forms = Forms { path: Vec::new(), visits: 0 };
    for (si, (_, data)) in streams(doc, &p.dict).into_iter().enumerate() {
        walk(doc, &data, &res, &mut st, si, &mut forms, &mut out)?;
    }
    Ok(out)
}

/// What to do with an image.
#[derive(Clone, Debug, PartialEq)]
pub enum ImageChange {
    /// Apply a user-space transform after its placement (move, resize, rotate, flip).
    Transform([f64; 6]),
    /// Draw this image XObject instead, in the same place (also supported for single-image Form
    /// XObjects by cloning the Form with its inner image swapped, leaving other placements intact).
    Replace(ObjRef),
    /// Hide everything outside this user-space box with a clipping path (non-destructive: the
    /// pixels stay in the file, and a later crop can only trim further).
    Crop([f64; 4]),
    /// Draw this image XObject, which holds a part of the original, where that part was: the matrix
    /// maps its unit square to the part's place in the original's unit square.
    ReplaceCropped(ObjRef, [f64; 6]),
    /// Set placed image opacity (`0.02..=1.0`) via an `/ExtGState` `/ca`/`/CA` entry.
    SetOpacity(f64),
    /// Duplicate this image placement shifted by `offset` user-space points in the same content
    /// stream, preserving clip and graphics state.
    Duplicate {
        offset: [f64; 2],
    },
    /// Draw (or clear when `width <= 0.0`) a clean stroked vector frame around the placed image
    /// inside an isolated `q ... Q` graphics-state block.
    SetBorder {
        width: f64,
        color: [f64; 3],
    },
    Delete,
}

/// The user-space transform that maps box `from` onto box `to` (move and resize).
pub fn rect_to_rect(from: [f64; 4], to: [f64; 4]) -> [f64; 6] {
    let (fw, fh) = ((from[2] - from[0]).max(1e-6), (from[3] - from[1]).max(1e-6));
    let (sx, sy) = ((to[2] - to[0]) / fw, (to[3] - to[1]) / fh);
    [sx, 0.0, 0.0, sy, to[0] - from[0] * sx, to[1] - from[1] * sy]
}

/// Turn the image a quarter turn clockwise (`quarters` = 1, 2, 3) about its centre, or flip it.
pub fn turn_about_centre(rect: [f64; 4], quarters: i32, flip_h: bool, flip_v: bool) -> [f64; 6] {
    let (cx, cy) = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
    let (a, b, c, d) = match quarters.rem_euclid(4) {
        1 => (0.0, -1.0, 1.0, 0.0),
        2 => (-1.0, 0.0, 0.0, -1.0),
        3 => (0.0, 1.0, -1.0, 0.0),
        _ => (1.0, 0.0, 0.0, 1.0),
    };
    let (fx, fy) = (if flip_h { -1.0 } else { 1.0 }, if flip_v { -1.0 } else { 1.0 });
    let (a, b, c, d) = (a * fx, b * fy, c * fx, d * fy);
    // Translate the centre to the origin, turn, translate back.
    [a, b, c, d, cx - a * cx - c * cy, cy - b * cx - d * cy]
}

/// Turn the image `degrees` clockwise about the centre of `rect` (any angle).
pub fn rotate_about_centre(rect: [f64; 4], degrees: f64) -> [f64; 6] {
    let (cx, cy) = ((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
    let radians = if degrees.is_finite() { degrees.rem_euclid(360.0).to_radians() } else { 0.0 };
    let (sin, cos) = radians.sin_cos();
    let (a, b, c, d) = (cos, -sin, sin, cos);
    [a, b, c, d, cx - a * cx - c * cy, cy - b * cx - d * cy]
}

/// For a `Do` at `op` that sits alone in `q re W n cm Do Q`: the index of the `re` and the `cm` matrix.
/// That clip belongs to this image only, so it may move with it. A `cm` this move put before the
/// `re` earlier (`q cm re W n cm Do Q`) keeps the pattern, so the image can be moved again.
fn exclusive_clip(ops: &[Op], op: usize) -> Option<(usize, Matrix)> {
    let at = op.checked_sub(4)?;
    let mut q = at.checked_sub(1)?;
    while ops.get(q)?.is("cm") {
        q = q.checked_sub(1)?;
    }
    let ok = ops.get(q)?.is("q")
        && ops.get(at)?.is("re")
        && (ops.get(at + 1)?.is("W") || ops.get(at + 1)?.is("W*"))
        && ops.get(at + 2)?.is("n")
        && ops.get(at + 3)?.is("cm")
        && ops.get(op + 1)?.is("Q");
    if !ok {
        return None;
    }
    Some((at, Matrix(ops.get(at + 3)?.nums::<6>()?)))
}

/// The `cm` to put before the clip so that user-space transform `t` also moves the clip:
/// the clip is drawn in the CTM before the image's own `cm` (`cm` · that = `draw`).
fn clip_matrix(draw: Matrix, cm: Matrix, t: Matrix) -> Option<Matrix> {
    let outer = cm.invert()?.then(&draw);
    Some(outer.then(&t).then(&outer.invert()?))
}

/// Find an existing `/PCBorder BMC ... EMC` range attached to `do_op`, if present.
fn find_attached_border(ops: &[Op], do_op: usize) -> Option<(usize, usize)> {
    let start = if ops.get(do_op + 1).is_some_and(|o| o.is("BMC") && o.name(0) == Some(b"PCBorder")) {
        do_op + 1
    } else if ops.get(do_op + 1).is_some_and(|o| o.is("Q")) && ops.get(do_op + 2).is_some_and(|o| o.is("BMC") && o.name(0) == Some(b"PCBorder")) {
        do_op + 2
    } else {
        return None;
    };
    let mut depth = 0usize;
    for (idx, op) in ops.iter().enumerate().skip(start) {
        if op.is("BMC") || op.is("BDC") {
            depth += 1;
        } else if op.is("EMC") {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some((start, idx));
            }
        }
    }
    None
}

/// Find a free `/PCOp<N>` ExtGState resource name for opacity `op` (reusing an identical entry if
/// one already exists).
fn ensure_opacity_gstate(doc: &Document, res: &mut Dict, op: f64) -> String {
    let mut gs = res.get(b"ExtGState").map(|g| doc.resolve(g)).and_then(|g| g.as_dict().cloned()).unwrap_or_default();
    let base = (op * 1000.0).round() as u32;
    let matches_op = |entry: &Object| {
        let d = doc.resolve(entry);
        let Some(dict) = d.as_dict() else { return false };
        let ca = dict.get(b"ca").and_then(Object::as_f64);
        let cap = dict.get(b"CA").and_then(Object::as_f64);
        ca.is_some_and(|v| (v - op).abs() < 1e-4) && cap.is_some_and(|v| (v - op).abs() < 1e-4)
    };
    let mut candidate = format!("PCOp{base}");
    let mut suffix = 0u32;
    loop {
        match gs.get(candidate.as_bytes()) {
            None => {
                let mut state = Dict::new();
                state.set(b"Type".to_vec(), Object::name("ExtGState"));
                state.set(b"ca".to_vec(), Object::Real(op));
                state.set(b"CA".to_vec(), Object::Real(op));
                gs.set(candidate.clone().into_bytes(), Object::Dict(state));
                res.set(b"ExtGState".to_vec(), Object::Dict(gs));
                return candidate;
            }
            Some(existing) if matches_op(existing) => {
                res.set(b"ExtGState".to_vec(), Object::Dict(gs));
                return candidate;
            }
            Some(_) => {
                suffix = suffix.saturating_add(1);
                candidate = format!("PCOp{base}_{suffix}");
            }
        }
    }
}

/// Change image `index` (from [`page_images`]) on `page`.
pub fn change_image(doc: &mut Document, page: usize, index: usize, change: &ImageChange) -> Result<(), EditError> {
    let images = page_images(doc, page)?;
    let img = images.get(index).cloned().ok_or_else(|| EditError::Invalid(format!("page {} has no image {}", page + 1, index + 1)))?;
    let p = page_of(doc, page)?;
    let all = streams(doc, &p.dict);
    let (obj, data) = all.get(img.stream).cloned().ok_or_else(|| EditError::Invalid("the image stream is missing".into()))?;
    let mut ops = parse(&data).ops;
    if ops.get(img.op).is_none() {
        return Err(EditError::Invalid("the image operation is missing".into()));
    }
    let mut resources = None;
    let mut splice_range = img.op..=img.op;
    let replacement: Vec<Op> = match change {
        ImageChange::Delete => Vec::new(),
        ImageChange::Transform(t) => {
            return transform_image(doc, &p, &all, &img, *t);
        }
        ImageChange::Duplicate { offset } => {
            return duplicate_image(doc, &p, &all, &img, *offset);
        }
        ImageChange::Replace(r) if img.is_form => {
            let mut res = p.dict.get(b"Resources").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
            let mut xo = res.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
            let form_entry = xo.get(img.name.as_bytes()).cloned().ok_or_else(|| EditError::Invalid("the Form XObject resource is missing".into()))?;
            let form_stream = match &*doc.resolve(&form_entry) {
                Object::Stream(s) if s.dict.name(b"Subtype") == Some(b"Form") => s.clone(),
                _ => return Err(EditError::Invalid("the Form XObject stream is missing".into())),
            };
            let hit = detect_single_inner_image(doc, &form_stream, form_entry.as_ref(), &res).ok_or_else(|| {
                EditError::Invalid(
                    "grouped Form artwork can be moved, resized, rotated, flipped or deleted; replacing it with a bitmap is not supported".into(),
                )
            })?;
            let new_form = clone_form_replacing_inner(doc, &form_stream, &res, &hit.chain, *r)?;
            let mut name = format!("PCFrm{}", new_form.num);
            let mut suffix = 0u32;
            while xo.contains(name.as_bytes()) {
                suffix = suffix.saturating_add(1);
                name = format!("PCFrm{}_{suffix}", new_form.num);
            }
            xo.set(name.clone().into_bytes(), Object::Ref(new_form));
            res.set(b"XObject".to_vec(), Object::Dict(xo));
            resources = Some(res);
            vec![Op::new("Do", vec![Object::name(&name)])]
        }
        ImageChange::Replace(r) | ImageChange::ReplaceCropped(r, _) => {
            if img.is_form {
                return Err(EditError::Invalid(
                    "grouped Form artwork can be moved, resized, rotated, flipped or deleted; replacing it with a bitmap is not supported".into(),
                ));
            }
            let name = format!("PCImg{}", r.num);
            let mut res = p.dict.get(b"Resources").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
            let mut xo = res.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
            xo.set(name.clone().into_bytes(), Object::Ref(*r));
            res.set(b"XObject".to_vec(), Object::Dict(xo));
            resources = Some(res);
            let draw = Op::new("Do", vec![Object::name(&name)]);
            match change {
                ImageChange::ReplaceCropped(_, sub) => {
                    if !sub.iter().all(|v| v.is_finite() && v.abs() <= 1e12) {
                        return Err(EditError::Invalid("the crop is out of range".into()));
                    }
                    vec![Op::new("q", vec![]), Op::new("cm", sub.map(Object::Real).to_vec()), draw, Op::new("Q", vec![])]
                }
                _ => vec![draw],
            }
        }
        ImageChange::Crop(rect) => {
            if !rect.iter().all(|v| v.is_finite() && v.abs() <= 1e12) || rect[2] <= rect[0] || rect[3] <= rect[1] {
                return Err(EditError::Invalid("the crop box must be a non-empty rectangle".into()));
            }
            if intersection(*rect, img.rect).is_none() {
                return Err(EditError::Invalid("the crop box does not overlap the image".into()));
            }
            let inverse = Matrix(img.draw_matrix).invert().ok_or_else(|| EditError::Invalid("the image has no area".into()))?;
            let at = |x: f64, y: f64| {
                let (x, y) = inverse.apply(x, y);
                [Object::Real(x), Object::Real(y)]
            };
            let mut out = vec![Op::new("q", vec![])];
            out.push(Op::new("m", at(rect[0], rect[1]).to_vec()));
            out.push(Op::new("l", at(rect[2], rect[1]).to_vec()));
            out.push(Op::new("l", at(rect[2], rect[3]).to_vec()));
            out.push(Op::new("l", at(rect[0], rect[3]).to_vec()));
            out.extend([Op::new("h", vec![]), Op::new("W", vec![]), Op::new("n", vec![])]);
            out.extend(ops.get(img.op).cloned());
            out.push(Op::new("Q", vec![]));
            out
        }
        ImageChange::SetOpacity(opacity) => {
            if !opacity.is_finite() {
                return Err(EditError::Invalid("the image opacity must be finite".into()));
            }
            let op_val = opacity.clamp(0.02, 1.0);
            let mut res = p.dict.get(b"Resources").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
            let gs_name = ensure_opacity_gstate(doc, &mut res, op_val);
            resources = Some(res);
            let is_pc_op_gs = |idx: usize| ops.get(idx).is_some_and(|o| o.is("gs") && o.name(0).is_some_and(|n| n.starts_with(b"PCOp")));
            let direct_wrapped = img.op >= 2
                && ops.get(img.op - 2).is_some_and(|o| o.is("q"))
                && is_pc_op_gs(img.op - 1)
                && ops.get(img.op + 1).is_some_and(|o| o.is("Q"));
            let border_end = find_attached_border(&ops, img.op).map(|(_, e)| e);
            let border_outer_wrapped = img.op >= 3
                && ops.get(img.op - 3).is_some_and(|o| o.is("q"))
                && is_pc_op_gs(img.op - 2)
                && ops.get(img.op - 1).is_some_and(|o| o.is("q"))
                && border_end.is_some_and(|e| ops.get(e + 1).is_some_and(|o| o.is("Q")) && ops.get(e + 2).is_some_and(|o| o.is("Q")));
            if direct_wrapped {
                splice_range = (img.op - 1)..=(img.op - 1);
                vec![Op::new("gs", vec![Object::name(&gs_name)])]
            } else if border_outer_wrapped {
                splice_range = (img.op - 2)..=(img.op - 2);
                vec![Op::new("gs", vec![Object::name(&gs_name)])]
            } else if let Some(b_end) = border_end
                && img.op >= 1
                && ops.get(img.op - 1).is_some_and(|o| o.is("q"))
                && ops.get(b_end + 1).is_some_and(|o| o.is("Q"))
            {
                splice_range = (img.op - 1)..=(b_end + 1);
                let mut out = vec![Op::new("q", vec![]), Op::new("gs", vec![Object::name(&gs_name)])];
                out.extend(ops.get((img.op - 1)..=(b_end + 1)).into_iter().flatten().cloned());
                out.push(Op::new("Q", vec![]));
                out
            } else {
                let mut out = vec![Op::new("q", vec![]), Op::new("gs", vec![Object::name(&gs_name)])];
                out.extend(ops.get(img.op).cloned());
                out.push(Op::new("Q", vec![]));
                out
            }
        }
        ImageChange::SetBorder { width, color } => {
            if !width.is_finite() || *width < 0.0 || *width > 200.0 || !color.iter().all(|v| v.is_finite()) {
                return Err(EditError::Invalid("invalid image border settings".into()));
            }
            let existing = find_attached_border(&ops, img.op);
            if *width <= 1e-4 {
                let Some((b_start, b_end)) = existing else {
                    return Ok(());
                };
                splice_range = b_start..=b_end;
                Vec::new()
            } else {
                let color = color.map(|v| v.clamp(0.0, 1.0));
                let inverse = Matrix(img.draw_matrix).invert().ok_or_else(|| EditError::Invalid("the image has no area".into()))?;
                let cropped = img.visible_rect.is_some_and(|v| {
                    (v[0] - img.rect[0]).abs() > 0.5
                        || (v[1] - img.rect[1]).abs() > 0.5
                        || (v[2] - img.rect[2]).abs() > 0.5
                        || (v[3] - img.rect[3]).abs() > 0.5
                });
                let corners = if cropped {
                    let v = img.visible_rect.unwrap_or(img.rect);
                    [(v[0], v[1]), (v[2], v[1]), (v[2], v[3]), (v[0], v[3])]
                } else {
                    let m = Matrix(img.matrix);
                    let [bx0, by0, bx1, by1] = img.local_bounds;
                    [m.apply(bx0, by0), m.apply(bx1, by0), m.apply(bx1, by1), m.apply(bx0, by1)]
                };
                let border_ops = vec![
                    Op::new("BMC", vec![Object::name("PCBorder")]),
                    Op::new("q", vec![]),
                    Op::new("cm", inverse.0.map(Object::Real).to_vec()),
                    Op::new("w", vec![Object::Real(*width)]),
                    Op::new("RG", color.map(Object::Real).to_vec()),
                    Op::new("m", vec![Object::Real(corners[0].0), Object::Real(corners[0].1)]),
                    Op::new("l", vec![Object::Real(corners[1].0), Object::Real(corners[1].1)]),
                    Op::new("l", vec![Object::Real(corners[2].0), Object::Real(corners[2].1)]),
                    Op::new("l", vec![Object::Real(corners[3].0), Object::Real(corners[3].1)]),
                    Op::new("h", vec![]),
                    Op::new("S", vec![]),
                    Op::new("Q", vec![]),
                    Op::new("EMC", vec![]),
                ];
                if let Some((b_start, b_end)) = existing {
                    splice_range = b_start..=b_end;
                    border_ops
                } else {
                    let mut out = vec![Op::new("q", vec![])];
                    out.extend(ops.get(img.op).cloned());
                    out.extend(border_ops);
                    out.push(Op::new("Q", vec![]));
                    out
                }
            }
        }
    };
    ops.splice(splice_range, replacement);
    let mut dict = match &*doc.resolve(&obj) {
        Object::Stream(s) => s.dict.clone(),
        _ => Dict::new(),
    };
    dict.remove(b"Length");
    let new = doc.add(Object::Stream(Stream::flate(dict, &serialize_ops(&ops))));
    let contents: Vec<Object> = all.iter().enumerate().map(|(i, (o, _))| if i == img.stream { Object::Ref(new) } else { o.clone() }).collect();
    doc.update_dict(p.obj, |d| {
        d.set(b"Contents".to_vec(), if let [one] = contents.as_slice() { one.clone() } else { Object::Array(contents) });
        if let Some(res) = resources {
            d.set(b"Resources".to_vec(), Object::Dict(res));
        }
    })?;
    Ok(())
}

/// Inventory indexes exclude the streams that belong to added content.
pub(crate) fn selectable_images(
    doc: &Document,
    page: usize,
    excluded: &std::collections::BTreeSet<ObjRef>,
) -> Result<Vec<(usize, PageImage)>, EditError> {
    let p = page_of(doc, page)?;
    let all = streams(doc, &p.dict);
    Ok(page_images(doc, page)?
        .into_iter()
        .enumerate()
        .filter(|(_, image)| !all.get(image.stream).and_then(|(o, _)| o.as_ref()).is_some_and(|r| excluded.contains(&r)))
        .collect())
}

/// Find the saved graphics-state scope containing just this image and its crop. Applying
/// the transform before that scope moves the actual clipping path as well as the pixels.
/// A shared clip must never be moved along with unrelated artwork or text.
fn image_transform_scope(ops: &[Op], target: usize) -> Result<Option<(usize, usize, Matrix)>, EditError> {
    struct Scope {
        start: usize,
        matrix: Matrix,
        inherited_clip: bool,
        inherited_path: bool,
        selected: bool,
        other_paint: bool,
    }
    let mut stack: Vec<Scope> = Vec::new();
    let mut matrix = Matrix::IDENTITY;
    let mut clipped = false;
    let mut path = false;
    let mut pending_clip = false;
    let mut text = false;
    let mut at_image = None;
    let mut isolated = None;
    for (index, op) in ops.iter().enumerate() {
        match op.op.as_slice() {
            b"q" => {
                if stack.len() >= 256 {
                    return Err(EditError::Invalid("the image graphics state is too deeply nested to transform".into()));
                }
                stack.push(Scope { start: index, matrix, inherited_clip: clipped, inherited_path: path, selected: false, other_paint: false });
            }
            b"Q" => {
                if let Some(scope) = stack.pop() {
                    if scope.selected && !scope.other_paint && !scope.inherited_clip && !scope.inherited_path {
                        // Prefer the innermost scope that contains every active clipping path.
                        isolated.get_or_insert((scope.start, index, scope.matrix));
                    }
                    matrix = scope.matrix;
                    clipped = scope.inherited_clip;
                }
            }
            b"cm" => {
                if let Some(m) = op.nums::<6>() {
                    matrix = Matrix(m).then(&matrix);
                }
            }
            b"BT" => text = true,
            b"ET" => text = false,
            b"m" | b"l" | b"c" | b"v" | b"y" | b"re" => path = true,
            b"W" | b"W*" => pending_clip = true,
            _ => {}
        }
        if index == target {
            if text {
                return Err(EditError::Invalid("an image inside a text object cannot be transformed".into()));
            }
            at_image = Some((matrix, clipped));
            for scope in &mut stack {
                scope.selected = true;
            }
        } else if matches!(
            op.op.as_slice(),
            b"Do" | b"Tj" | b"TJ" | b"'" | b"\"" | b"sh" | b"BI" | b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*"
        ) {
            for scope in &mut stack {
                scope.other_paint = true;
            }
        }
        if matches!(op.op.as_slice(), b"n" | b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*") {
            clipped |= pending_clip;
            pending_clip = false;
            path = false;
        }
    }
    let (placement, clipped) = at_image.ok_or_else(|| EditError::Invalid("the image operation is missing".into()))?;
    if !clipped {
        return Ok(Some((target, target, placement)));
    }
    Ok(isolated)
}

fn transform_image(
    doc: &mut Document,
    page: &pdfcraft_model::Page,
    streams: &[(Object, Vec<u8>)],
    image: &PageImage,
    transform: [f64; 6],
) -> Result<(), EditError> {
    if !transform.iter().all(|v| v.is_finite() && v.abs() <= 1e12) {
        return Err(EditError::Invalid("the image transform must be finite and no larger than 1e12".into()));
    }
    let mut offset = 0_usize;
    for (_, data) in streams.iter().take(image.stream) {
        offset = offset
            .checked_add(data.len())
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| EditError::Invalid("the image content is too large".into()))?;
    }
    let data = streams.get(image.stream).ok_or_else(|| EditError::Invalid("the image stream is missing".into()))?;
    let op = parse(&data.1).ops.get(image.op).cloned().ok_or_else(|| EditError::Invalid("the image operation is missing".into()))?;
    let span = offset.checked_add(op.span.start).ok_or_else(|| EditError::Invalid("the image content is too large".into()))?;
    let pieces = pdfcraft_content::Pieces::join(&streams.iter().map(|(_, data)| data.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let target = ops
        .iter()
        .position(|op| op.span.start == span && op.is("Do"))
        .ok_or_else(|| EditError::Invalid("the image operation could not be located".into()))?;
    // A private path crop moves with its image regardless of intervening state operators.
    // Shared crops retain the existing fixed-clip behavior, preserving neighbouring paint.
    let (start, end, placement) = image_transform_scope(&ops, target)?.unwrap_or((target, target, Matrix(image.draw_matrix)));
    let inverse = placement.invert().ok_or_else(|| EditError::Invalid("the image has no area".into()))?;
    let local = placement.then(&Matrix(transform)).then(&inverse);
    if !local.0.iter().all(|v| v.is_finite() && v.abs() <= 1e12) {
        return Err(EditError::Invalid("the image transform is too large".into()));
    }
    let changed = crate::text::splice(&pieces, &ops, |index| {
        if index == start {
            let mut out = vec![Op::new("q", vec![]), Op::new("cm", local.0.map(Object::Real).to_vec())];
            if start == end {
                out.extend(ops.get(index).cloned());
                out.push(Op::new("Q", vec![]));
                return (out, false);
            }
            (out, true)
        } else if index == end {
            let mut out: Vec<_> = ops.get(index).cloned().into_iter().collect();
            out.push(Op::new("Q", vec![]));
            (out, false)
        } else {
            (Vec::new(), true)
        }
    });
    let contents = crate::text::rewritten_contents(doc, streams, changed);
    doc.update_dict(page.obj, |d| d.set(b"Contents".to_vec(), contents))?;
    Ok(())
}

/// Duplicate `image` in place, shifted by `offset` user-space points, preserving any exclusive
/// clip, opacity wrapper, or attached border.
fn duplicate_image(
    doc: &mut Document,
    page: &pdfcraft_model::Page,
    streams: &[(Object, Vec<u8>)],
    image: &PageImage,
    offset: [f64; 2],
) -> Result<(), EditError> {
    if !offset.iter().all(|v| v.is_finite() && v.abs() <= 1e12) {
        return Err(EditError::Invalid("the duplicate offset must be finite and no larger than 1e12".into()));
    }
    let mut stream_offset = 0_usize;
    for (_, data) in streams.iter().take(image.stream) {
        stream_offset = stream_offset
            .checked_add(data.len())
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| EditError::Invalid("the image content is too large".into()))?;
    }
    let data = streams.get(image.stream).ok_or_else(|| EditError::Invalid("the image stream is missing".into()))?;
    let op = parse(&data.1).ops.get(image.op).cloned().ok_or_else(|| EditError::Invalid("the image operation is missing".into()))?;
    let span = stream_offset.checked_add(op.span.start).ok_or_else(|| EditError::Invalid("the image content is too large".into()))?;
    let pieces = pdfcraft_content::Pieces::join(&streams.iter().map(|(_, data)| data.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    let target = ops
        .iter()
        .position(|op| op.span.start == span && op.is("Do"))
        .ok_or_else(|| EditError::Invalid("the image operation could not be located".into()))?;

    let (mut start, mut end, placement) = image_transform_scope(&ops, target)?.unwrap_or((target, target, Matrix(image.draw_matrix)));
    // Include an immediate PdfCraft opacity or border wrapper when unclipped so the clone keeps them.
    if start == target && end == target {
        if let Some((_, b_end)) = find_attached_border(&ops, target) {
            if target >= 1 && ops.get(target - 1).is_some_and(|o| o.is("q")) && ops.get(b_end + 1).is_some_and(|o| o.is("Q")) {
                start = target - 1;
                end = b_end + 1;
            } else {
                end = b_end;
            }
        } else if target >= 2
            && ops.get(target - 2).is_some_and(|o| o.is("q"))
            && ops.get(target - 1).is_some_and(|o| o.is("gs") && o.name(0).is_some_and(|n| n.starts_with(b"PCOp")))
            && ops.get(target + 1).is_some_and(|o| o.is("Q"))
        {
            start = target - 2;
            end = target + 1;
        }
    }

    let inverse = placement.invert().ok_or_else(|| EditError::Invalid("the image has no area".into()))?;
    let local = placement.then(&Matrix::translate(offset[0], offset[1])).then(&inverse);
    if !local.0.iter().all(|v| v.is_finite() && v.abs() <= 1e12) {
        return Err(EditError::Invalid("the duplicate offset is too large".into()));
    }

    let copy_start = ops.get(start).ok_or_else(|| EditError::Invalid("the image scope start is missing".into()))?.span.start;
    let copy_end = ops.get(end).ok_or_else(|| EditError::Invalid("the image scope end is missing".into()))?.span.end;
    let body = pieces.data().get(copy_start..copy_end).ok_or_else(|| EditError::Invalid("the image bytes are out of range".into()))?;

    let mut inserted = Vec::with_capacity(body.len() + 64);
    inserted.push(b'\n');
    inserted.extend_from_slice(&serialize_ops(&[Op::new("q", vec![]), Op::new("cm", local.0.map(Object::Real).to_vec())]));
    inserted.extend_from_slice(body);
    inserted.extend_from_slice(b"\nQ\n");

    let changed = pieces.splice(vec![(copy_end..copy_end, inserted)]);
    let contents = crate::text::rewritten_contents(doc, streams, changed);
    doc.update_dict(page.obj, |d| d.set(b"Contents".to_vec(), contents))?;
    Ok(())
}

#[cfg(test)]
mod studio_tests {
    use super::*;
    use pdfcraft_cos::{SaveOptions, write_full};

    fn reopen(doc: &Document) -> Document {
        let bytes = write_full(doc, &SaveOptions::default()).unwrap();
        Document::open(std::sync::Arc::new(bytes)).unwrap()
    }

    fn rgb_image(doc: &mut Document, w: i64, h: i64, rgb: [u8; 3]) -> ObjRef {
        let mut d = Dict::new();
        d.set(b"Type".to_vec(), Object::name("XObject"));
        d.set(b"Subtype".to_vec(), Object::name("Image"));
        d.set(b"Width".to_vec(), Object::Int(w));
        d.set(b"Height".to_vec(), Object::Int(h));
        d.set(b"ColorSpace".to_vec(), Object::name("DeviceRGB"));
        d.set(b"BitsPerComponent".to_vec(), Object::Int(8));
        let mut raw = Vec::with_capacity((w * h * 3) as usize);
        for _ in 0..(w * h) {
            raw.extend_from_slice(&rgb);
        }
        doc.add(Object::Stream(Stream::flate(d, &raw)))
    }

    fn doc_with_page(content: &[u8], xobjects: Dict) -> Document {
        let mut doc = Document::new_empty();
        let pages = doc.root().and_then(|r| doc.get(r).as_dict().and_then(|d| d.reference(b"Pages"))).unwrap();
        let mut res = Dict::new();
        res.set(b"XObject".to_vec(), Object::Dict(xobjects));
        let cs = doc.add(Object::Stream(Stream::flate(Dict::new(), content)));
        let mut page = Dict::new();
        page.set(b"Type".to_vec(), Object::name("Page"));
        page.set(b"Parent".to_vec(), Object::Ref(pages));
        page.set(b"MediaBox".to_vec(), Object::Array([0, 0, 400, 400].map(Object::Int).to_vec()));
        page.set(b"Resources".to_vec(), Object::Dict(res));
        page.set(b"Contents".to_vec(), Object::Ref(cs));
        let pr = doc.add(Object::Dict(page));
        doc.update_dict(pages, |d| {
            d.set(b"Count".to_vec(), Object::Int(1));
            d.set(b"Kids".to_vec(), Object::Array(vec![Object::Ref(pr)]));
        })
        .unwrap();
        doc
    }

    #[test]
    fn nested_form_single_image_detection_and_isolated_replace() {
        let mut doc = Document::new_empty();
        let red = rgb_image(&mut doc, 12, 8, [255, 0, 0]);
        let blue = rgb_image(&mut doc, 20, 10, [0, 0, 255]);

        // Inner Form wrapping a single raster image, inside an outer Form (2-level nesting).
        let mut inner_xo = Dict::new();
        inner_xo.set(b"Im1".to_vec(), Object::Ref(red));
        let mut inner_res = Dict::new();
        inner_res.set(b"XObject".to_vec(), Object::Dict(inner_xo));
        let mut inner_dict = Dict::new();
        inner_dict.set(b"Subtype".to_vec(), Object::name("Form"));
        inner_dict.set(b"BBox".to_vec(), Object::Array([0, 0, 100, 80].map(Object::Int).to_vec()));
        inner_dict.set(b"Resources".to_vec(), Object::Dict(inner_res));
        let inner_form = doc.add(Object::Stream(Stream::flate(inner_dict, b"q 100 0 0 80 0 0 cm /Im1 Do Q")));

        let mut outer_xo = Dict::new();
        outer_xo.set(b"SubFm".to_vec(), Object::Ref(inner_form));
        let mut outer_res = Dict::new();
        outer_res.set(b"XObject".to_vec(), Object::Dict(outer_xo));
        let mut outer_dict = Dict::new();
        outer_dict.set(b"Subtype".to_vec(), Object::name("Form"));
        outer_dict.set(b"BBox".to_vec(), Object::Array([0, 0, 100, 80].map(Object::Int).to_vec()));
        outer_dict.set(b"Resources".to_vec(), Object::Dict(outer_res));
        let outer_form = doc.add(Object::Stream(Stream::flate(outer_dict, b"/SubFm Do")));

        // Multi-image Form must NOT expose inner_image.
        let mut multi_xo = Dict::new();
        multi_xo.set(b"A".to_vec(), Object::Ref(red));
        multi_xo.set(b"B".to_vec(), Object::Ref(blue));
        let mut multi_res = Dict::new();
        multi_res.set(b"XObject".to_vec(), Object::Dict(multi_xo));
        let mut multi_dict = Dict::new();
        multi_dict.set(b"Subtype".to_vec(), Object::name("Form"));
        multi_dict.set(b"BBox".to_vec(), Object::Array([0, 0, 100, 80].map(Object::Int).to_vec()));
        multi_dict.set(b"Resources".to_vec(), Object::Dict(multi_res));
        let multi_form = doc.add(Object::Stream(Stream::flate(multi_dict, b"50 0 0 80 0 0 cm /A Do 50 0 0 80 50 0 cm /B Do")));

        // Attach page with two placements of `outer_form` and one `multi_form`.
        let pages = doc.root().and_then(|r| doc.get(r).as_dict().and_then(|d| d.reference(b"Pages"))).unwrap();
        let mut page_xo = Dict::new();
        page_xo.set(b"Fm1".to_vec(), Object::Ref(outer_form));
        page_xo.set(b"FmMulti".to_vec(), Object::Ref(multi_form));
        let mut page_res = Dict::new();
        page_res.set(b"XObject".to_vec(), Object::Dict(page_xo));
        let cs = doc.add(Object::Stream(Stream::flate(
            Dict::new(),
            b"q 1 0 0 1 20 20 cm /Fm1 Do Q q 1 0 0 1 180 20 cm /Fm1 Do Q q 1 0 0 1 20 180 cm /FmMulti Do Q",
        )));
        let mut page = Dict::new();
        page.set(b"Type".to_vec(), Object::name("Page"));
        page.set(b"Parent".to_vec(), Object::Ref(pages));
        page.set(b"MediaBox".to_vec(), Object::Array([0, 0, 400, 400].map(Object::Int).to_vec()));
        page.set(b"Resources".to_vec(), Object::Dict(page_res));
        page.set(b"Contents".to_vec(), Object::Ref(cs));
        let pr = doc.add(Object::Dict(page));
        doc.update_dict(pages, |d| {
            d.set(b"Count".to_vec(), Object::Int(1));
            d.set(b"Kids".to_vec(), Object::Array(vec![Object::Ref(pr)]));
        })
        .unwrap();

        let imgs = page_images(&doc, 0).unwrap();
        assert_eq!(imgs.len(), 3);
        assert!(imgs[0].is_form);
        assert_eq!(imgs[0].inner_image, Some(red));
        assert_eq!(imgs[0].inner_pixels, (12, 8));
        assert_eq!(imgs[0].raster_object(), Some(red));
        assert_eq!(imgs[0].pixel_dimensions(), (12, 8));
        assert_eq!(imgs[1].inner_image, Some(red));
        assert_eq!(imgs[2].inner_image, None);
        assert_eq!(imgs[2].raster_object(), None);

        // Replacing placement 0 swaps its inner image in a cloned Form; placement 1 stays `red`!
        let orig_outer = (*doc.get(outer_form)).clone();
        change_image(&mut doc, 0, 0, &ImageChange::Replace(blue)).unwrap();
        assert_eq!(*doc.get(outer_form), orig_outer, "original shared Form stays untouched");
        // Multi-image Form still refuses Replace.
        assert!(change_image(&mut doc, 0, 2, &ImageChange::Replace(blue)).is_err());

        let doc = reopen(&doc);
        let after = page_images(&doc, 0).unwrap();
        assert_eq!(after[0].pixel_dimensions(), (20, 10));
        assert_eq!(after[1].pixel_dimensions(), (12, 8));
        assert_ne!(after[0].inner_image, after[1].inner_image);
    }

    #[test]
    fn set_opacity_duplicate_and_set_border_work_and_survive_reopen() {
        let mut doc = Document::new_empty();
        let img = rgb_image(&mut doc, 10, 10, [200, 50, 50]);
        let mut xo = Dict::new();
        xo.set(b"Im0".to_vec(), Object::Ref(img));
        let mut doc = doc_with_page(b"q 100 0 0 80 40 50 cm /Im0 Do Q", xo);
        // Copy image into the new doc cleanly.
        let img = rgb_image(&mut doc, 10, 10, [200, 50, 50]);
        let page = page_of(&doc, 0).unwrap();
        let mut res = page.dict.get(b"Resources").unwrap().as_dict().unwrap().clone();
        let mut xo = Dict::new();
        xo.set(b"Im0".to_vec(), Object::Ref(img));
        res.set(b"XObject".to_vec(), Object::Dict(xo));
        doc.update_dict(page.obj, |d| d.set(b"Resources".to_vec(), Object::Dict(res))).unwrap();

        // SetOpacity twice updates in place without stacking wrappers.
        change_image(&mut doc, 0, 0, &ImageChange::SetOpacity(0.5)).unwrap();
        change_image(&mut doc, 0, 0, &ImageChange::SetOpacity(0.8)).unwrap();
        let doc_re = reopen(&doc);
        let page = page_of(&doc_re, 0).unwrap();
        let data = streams(&doc_re, &page.dict)[0].1.clone();
        let text = String::from_utf8_lossy(&data);
        assert!(text.contains("/PCOp800 gs"), "{text}");
        assert!(!text.contains("/PCOp500 gs"), "opacity wrapper updated in place: {text}");

        // SetBorder adds, updates, and clears cleanly.
        change_image(&mut doc, 0, 0, &ImageChange::SetBorder { width: 2.0, color: [0.0, 0.5, 1.0] }).unwrap();
        let page = page_of(&doc, 0).unwrap();
        let stream_data = streams(&doc, &page.dict);
        let text = String::from_utf8_lossy(&stream_data[0].1);
        assert!(text.contains("/PCBorder BMC"), "{text}");

        // Duplicate places a shifted copy in the same content stream.
        change_image(&mut doc, 0, 0, &ImageChange::Duplicate { offset: [30.0, -15.0] }).unwrap();
        let doc_dup = reopen(&doc);
        let imgs = page_images(&doc_dup, 0).unwrap();
        assert_eq!(imgs.len(), 2);
        assert!((imgs[0].rect[0] - 40.0).abs() < 1e-3 && (imgs[0].rect[1] - 50.0).abs() < 1e-3);
        assert!((imgs[1].rect[0] - 70.0).abs() < 1e-3 && (imgs[1].rect[1] - 35.0).abs() < 1e-3);

        // Clear border on image 0 with width 0.
        let mut doc = doc_dup;
        change_image(&mut doc, 0, 0, &ImageChange::SetBorder { width: 0.0, color: [0.0; 3] }).unwrap();
        let imgs_after = page_images(&doc, 0).unwrap();
        assert_eq!(imgs_after.len(), 2);
    }
}

/// Plan all transforms before changing a stream; indexes refer to the original inventory.
/// Splice only the chosen Do operators and preserve all other bytes and stream dictionaries.
pub(crate) fn translate_images(doc: &mut Document, page: usize, indexes: &[usize], offset: [f64; 2]) -> Result<(), EditError> {
    let moves: Vec<_> = indexes.iter().map(|i| (*i, offset)).collect();
    translate_images_each(doc, page, &moves)
}

/// [`translate_images`] with an offset of its own for each image (align and distribute).
pub(crate) fn translate_images_each(doc: &mut Document, page: usize, moves: &[(usize, [f64; 2])]) -> Result<(), EditError> {
    if moves.is_empty() {
        return Ok(());
    }
    let images = page_images(doc, page)?;
    let p = page_of(doc, page)?;
    let all = streams(doc, &p.dict);
    let mut plans = std::collections::BTreeMap::new();
    for (index, offset) in moves.iter().map(|(i, o)| (i, *o)) {
        let image = images.get(*index).ok_or_else(|| EditError::Invalid("a selected image no longer exists".into()))?;
        let placement = Matrix(image.draw_matrix);
        let inverse = placement.invert().ok_or_else(|| EditError::Invalid("a selected image has no area".into()))?;
        let [a, b, c, d, _, _] = inverse.0;
        let movement = Matrix([1.0, 0.0, 0.0, 1.0, a * offset[0] + c * offset[1], b * offset[0] + d * offset[1]]);
        if !movement.0.iter().all(|v| v.is_finite() && v.abs() <= 1e12) {
            return Err(EditError::Invalid("the image move is too large".into()));
        }
        if plans.insert((image.stream, image.op), (movement, placement, offset)).is_some() {
            return Err(EditError::Invalid("an image was selected more than once".into()));
        }
    }
    let mut data = Vec::with_capacity(all.len());
    let mut inside_text = false;
    for (stream, (_, bytes)) in all.iter().enumerate() {
        let pieces = pdfcraft_content::Pieces::join(&[bytes.as_slice()]);
        let ops = pieces.parse().ops;
        for (index, op) in ops.iter().enumerate() {
            if op.is("BT") {
                inside_text = true;
            } else if op.is("ET") {
                inside_text = false;
            } else if inside_text && plans.contains_key(&(stream, index)) {
                return Err(EditError::Invalid("an image inside a text object cannot be moved in a group".into()));
            }
        }
        // Images alone in their own `q re W n cm Do Q` take the clip with them.
        let mut clips = std::collections::BTreeMap::new();
        for index in 0..ops.len() {
            let Some(&(_, placement, offset)) = plans.get(&(stream, index)) else { continue };
            let Some((at, cm)) = exclusive_clip(&ops, index) else { continue };
            let translation = Matrix([1.0, 0.0, 0.0, 1.0, offset[0], offset[1]]);
            let Some(c) = clip_matrix(placement, cm, translation).filter(|c| c.0.iter().all(|v| v.is_finite() && v.abs() <= 1e12)) else {
                return Err(EditError::Invalid("the image move is too large".into()));
            };
            plans.remove(&(stream, index));
            clips.insert((stream, at), c);
        }
        let changed = crate::text::splice(&pieces, &ops, |index| {
            if let Some(c) = clips.remove(&(stream, index)) {
                return (vec![Op::new("cm", c.0.map(Object::Real).to_vec())], true);
            }
            let Some((matrix, _, _)) = plans.remove(&(stream, index)) else { return (Vec::new(), true) };
            let original = ops.get(index).cloned().into_iter();
            // Local translations can be tiny under a large CTM. Preserve their precision
            // rather than rounding them to zero or amplifying an error on the page.
            let mut out = vec![Op::new("q", vec![]), Op::new("cm", matrix.0.map(Object::Real).to_vec())];
            out.extend(original);
            out.push(Op::new("Q", vec![]));
            (out, false)
        });
        data.push(changed.into_iter().next().unwrap_or_default());
    }
    if !plans.is_empty() {
        return Err(EditError::Invalid("a selected image operation is missing".into()));
    }
    let contents = crate::text::rewritten_contents(doc, &all, data);
    doc.update_dict(p.obj, |d| d.set(b"Contents".to_vec(), contents))?;
    Ok(())
}
