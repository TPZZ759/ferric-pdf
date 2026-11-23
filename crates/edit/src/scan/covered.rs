//! Text that something drawn later paints over. Some phone-scan apps (Microsoft Lens, and PDFium
//! / Foxit OCR) write a scan's recognised words as ordinary visible text *first* and then draw
//! the photo of the page on top, covering them: that text is the scan's recognised layer as much
//! as invisible text (rendering mode 3 or 7) over a picture is, and editing it must repaint the
//! photo. Text that a later opaque filled shape covers (white-out, a page header a browser
//! printed over scrolled text) is hidden too: nothing changed in it would show.
//!
//! The page's content is walked once, collecting every opaque paint that could hide text: image
//! XObjects and inline images drawn without a soft mask, a mask, a stencil or transparency, and
//! filled rectangles (and other four-cornered parallelograms) in an opaque colour, each with the
//! clip it is drawn under. A word is painted over when a paint drawn after it (in content order)
//! covers its whole box; a line is when all its words are. Only words drawn visibly count: text
//! drawn invisibly (rendering mode 3 or 7) shows nothing whatever is drawn over it, and stays the
//! editable invisible text (or recognised text over a scan) it was.
//!
//! A picture over the text is the scan's photo, whose recognised text an edit repaints, only
//! when it is the page's rendition of its text: pictures paint over at least half the text the
//! page draws visibly. A picture over a few words of an otherwise readable page (a logo or a
//! figure placed over them) hides them, as a shape would ([`Cover::Picture`]).
//!
//! Conservative throughout: a paint whose extent can't be told exactly (a curved or non-convex
//! clip, a text clip, a pattern fill, an even-odd fill of several pieces, transparency, a soft
//! mask, a blend mode, a group drawn translucently, a colour that paints nothing, optional
//! content) never counts as covering anything. Annotations aren't page content: what their
//! appearances paint never hides the page's text.

use pdfcraft_content::{Matrix, Op, Pieces, parse};
use pdfcraft_cos::{Dict, Document, ObjRef, Object};

use crate::EditError;
use crate::text::TextLine;

/// What paints over a line of text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cover {
    /// A picture (an image XObject of more than one pixel each way) that is the page's scan:
    /// pictures paint over at least half the text the page draws visibly. An edit of the text
    /// repaints the photo.
    Image,
    /// A picture over text of a page that is otherwise readable (a logo or a figure placed over
    /// a few words): the words are hidden, and it isn't a scan to repaint.
    Picture,
    /// A filled shape, an inline image or a one-pixel image (white-out).
    Shape,
}

/// Most paints collected from one page; more are left out (they cover nothing, conservatively).
const MAX_PAINTS: usize = 16_384;

/// Most clip pieces tracked at once; past it, the clip counts as unknown.
const MAX_CLIPS: usize = 16;

/// An opaque paint: drawn by operator `op` (of the page's operators parsed joined; a paint inside
/// a form counts as its `Do`), over the unit square under `inverse`'s inverse, inside every
/// parallelogram of `clip`.
struct Paint {
    op: usize,
    inverse: Matrix,
    clip: Vec<Matrix>,
    bbox: [f64; 4],
    kind: Cover,
}

impl Paint {
    fn contains(&self, p: [f64; 2]) -> bool {
        in_unit(&self.inverse, p) && self.clip.iter().all(|c| in_unit(c, p))
    }

    /// Whether the paint, drawn after operator `op`, covers all of `corners`.
    fn covers(&self, op: usize, corners: &[[f64; 2]; 4]) -> bool {
        let b = &self.bbox;
        self.op > op
            && corners.iter().all(|c| (b[0]..=b[2]).contains(&c[0]) && (b[1]..=b[3]).contains(&c[1]))
            && corners.iter().all(|c| self.contains(*c))
    }
}

fn in_unit(inverse: &Matrix, p: [f64; 2]) -> bool {
    const EPS: f64 = 1e-6;
    let (u, v) = inverse.apply(p[0], p[1]);
    (-EPS..=1.0 + EPS).contains(&u) && (-EPS..=1.0 + EPS).contains(&v)
}

/// The graphics state the walk needs.
#[derive(Clone)]
struct Gs {
    ctm: Matrix,
    /// The clip as parallelograms (inverse placements of unit squares) all of which a painted
    /// point is inside; `None` when it can't be told exactly.
    clip: Option<Vec<Matrix>>,
    /// The fill alpha (`ca`).
    alpha: f64,
    /// A soft mask is in effect (`SMask` other than `/None`).
    soft_mask: bool,
    /// The blend mode is `Normal` (or `Compatible`).
    normal_blend: bool,
    /// Drawn inside a transparency group that is itself painted translucently (with alpha, a soft
    /// mask or a blend mode): nothing inside it is opaque on the page, whatever it sets.
    translucent_group: bool,
    /// The fill colour is a pattern.
    pattern: bool,
    /// The fill colour space paints nothing (a `Separation` or `DeviceN` of colorant `None`).
    paints_nothing: bool,
    render_mode: i64,
}

impl Gs {
    /// Whether a fill or an image drawn now replaces what is under it.
    fn opaque(&self) -> bool {
        self.alpha >= 0.999 && !self.soft_mask && self.normal_blend && !self.translucent_group
    }
}

/// Whether colour space `space` (resolved) paints nothing: a `Separation` of colorant `None`, or a
/// `DeviceN` all of whose colorants are `None` (ISO 32000-2 8.6.6.4-5).
fn space_paints_nothing(doc: &Document, space: &Object) -> bool {
    let Some(a) = space.as_array() else { return false };
    let none = |o: &Object| doc.resolve(o).as_name() == Some(b"None");
    match a.first().and_then(Object::as_name) {
        Some(b"Separation") => a.get(1).is_some_and(none),
        Some(b"DeviceN") => a.get(1).map(|o| doc.resolve(o)).is_some_and(|o| o.as_array().is_some_and(|n| !n.is_empty() && n.iter().all(none))),
        _ => false,
    }
}

struct Walk<'a> {
    doc: &'a Document,
    paints: Vec<Paint>,
    path: Vec<ObjRef>,
    visits: usize,
}

/// One piece of a path: its points (user space) and whether it has curves.
#[derive(Default)]
struct Sub {
    points: Vec<[f64; 2]>,
    curved: bool,
}

/// The parallelogram a closed four-cornered piece is, as the placement of the unit square.
fn parallelogram(s: &Sub) -> Option<Matrix> {
    if s.curved {
        return None;
    }
    let mut pts: Vec<[f64; 2]> = s.points.clone();
    // A piece closed by returning to its start.
    if pts.len() == 5 && pts.first().zip(pts.last()).is_some_and(|(a, b)| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6) {
        pts.pop();
    }
    let [p0, p1, p2, p3] = <[[f64; 2]; 4]>::try_from(pts).ok()?;
    // p0 + p2 = p1 + p3: the diagonals bisect each other.
    let scale = [p0, p1, p2, p3].iter().map(|p| p[0].abs().max(p[1].abs())).fold(1.0, f64::max);
    if (p0[0] + p2[0] - p1[0] - p3[0]).abs() > 1e-6 * scale || (p0[1] + p2[1] - p1[1] - p3[1]).abs() > 1e-6 * scale {
        return None;
    }
    let m = Matrix([p1[0] - p0[0], p1[1] - p0[1], p3[0] - p0[0], p3[1] - p0[1], p0[0], p0[1]]);
    m.0.iter().all(|v| v.is_finite()).then_some(m)
}

/// Twice the signed area of a parallelogram placement (its orientation).
fn orientation(m: &Matrix) -> f64 {
    let [a, b, c, d, ..] = m.0;
    a * d - b * c
}

impl Walk<'_> {
    fn push(&mut self, op: usize, area: Matrix, gs: &Gs, kind: Cover) {
        if self.paints.len() >= MAX_PAINTS {
            return;
        }
        let Some(clip) = gs.clip.clone() else { return };
        let Some(inverse) = area.invert() else { return };
        let bbox = area.bbox([0.0, 0.0, 1.0, 1.0]);
        if bbox.iter().all(|v| v.is_finite()) {
            self.paints.push(Paint { op, inverse, clip, bbox, kind });
        }
    }

    /// Walk `ops` drawn with `resources` from state `gs`. Paints count as operator `top` when the
    /// walk is inside a form the page draws (its `Do`), else as their own index.
    fn walk(&mut self, ops: &[Op], resources: &Dict, gs: Gs, top: Option<usize>) {
        let doc = self.doc;
        let sub = |key: &[u8]| resources.get(key).map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
        let (xobjects, states, spaces) = (sub(b"XObject"), sub(b"ExtGState"), sub(b"ColorSpace"));
        let mut gs = gs;
        let mut stack: Vec<Gs> = Vec::new();
        let mut path: Vec<Sub> = Vec::new();
        let mut clip_next = false;
        let mut text_clip = false;
        // Marked content: whether each open sequence is optional content.
        let mut marked: Vec<bool> = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            let at = top.unwrap_or(i);
            let optional = marked.iter().any(|m| *m);
            match op.op.as_slice() {
                b"q" => {
                    if stack.len() < 256 {
                        stack.push(gs.clone());
                    }
                }
                b"Q" => {
                    if let Some(s) = stack.pop() {
                        gs = s;
                    }
                }
                b"cm" => {
                    if let Some(m) = op.nums::<6>().filter(|m| m.iter().all(|v| v.is_finite())) {
                        gs.ctm = Matrix(m).then(&gs.ctm);
                    }
                }
                b"gs" => {
                    // Each entry sets its own parameter and leaves the others as they were: a
                    // later state with `ca 1` doesn't lift an earlier soft mask or blend mode.
                    if let Some(d) = op.name(0).and_then(|n| states.get(n)).and_then(|o| doc.dict(o)) {
                        if let Some(a) = d.get(b"ca").map(|o| doc.resolve(o)).and_then(|o| o.as_f64()) {
                            gs.alpha = a;
                        }
                        if let Some(m) = d.get(b"SMask").map(|o| doc.resolve(o)) {
                            gs.soft_mask = m.as_name() != Some(b"None");
                        }
                        if let Some(b) = d.get(b"BM").map(|o| doc.resolve(o)) {
                            let normal = |o: &Object| matches!(o.as_name(), Some(b"Normal" | b"Compatible"));
                            gs.normal_blend = match &*b {
                                Object::Array(a) => a.first().is_some_and(normal),
                                o => normal(o),
                            };
                        }
                    }
                }
                // Device colours: no pattern, and they paint.
                b"g" | b"rg" | b"k" => {
                    gs.pattern = false;
                    gs.paints_nothing = false;
                }
                b"cs" => {
                    let named = op.name(0).and_then(|n| spaces.get(n)).map(|o| doc.resolve(o));
                    gs.pattern = op.name(0) == Some(b"Pattern")
                        || named.as_deref().is_some_and(|o| o.as_array().and_then(|a| a.first()).and_then(Object::as_name) == Some(b"Pattern"));
                    gs.paints_nothing = named.as_deref().is_some_and(|o| space_paints_nothing(doc, o));
                }
                b"scn" => {
                    if op.operands.last().is_some_and(|o| o.as_name().is_some()) {
                        gs.pattern = true;
                    }
                }
                b"BDC" | b"BMC" => {
                    if marked.len() < 1024 {
                        marked.push(op.is("BDC") && op.name(0) == Some(b"OC"));
                    }
                }
                b"EMC" => {
                    marked.pop();
                }
                b"Tr" => gs.render_mode = op.operands.first().and_then(Object::as_int).unwrap_or(0),
                b"Tj" | b"TJ" | b"'" | b"\"" => {
                    if gs.render_mode >= 4 {
                        text_clip = true;
                    }
                }
                b"ET" => {
                    if std::mem::take(&mut text_clip) {
                        gs.clip = None;
                    }
                }
                b"m" => {
                    if let Some([x, y]) = op.nums::<2>() {
                        let (x, y) = gs.ctm.apply(x, y);
                        path.push(Sub { points: vec![[x, y]], curved: false });
                    }
                }
                b"l" => {
                    if let (Some([x, y]), Some(s)) = (op.nums::<2>(), path.last_mut()) {
                        let (x, y) = gs.ctm.apply(x, y);
                        if s.points.len() < 8 {
                            s.points.push([x, y]);
                        } else {
                            s.curved = true;
                        }
                    }
                }
                b"c" | b"v" | b"y" => {
                    if let Some(s) = path.last_mut() {
                        s.curved = true;
                    } else {
                        path.push(Sub { points: Vec::new(), curved: true });
                    }
                }
                b"h" => {}
                b"re" => {
                    if let Some([x, y, w, h]) = op.nums::<4>() {
                        let p = |a: f64, b: f64| {
                            let (u, v) = gs.ctm.apply(a, b);
                            [u, v]
                        };
                        path.push(Sub { points: vec![p(x, y), p(x + w, y), p(x + w, y + h), p(x, y + h)], curved: false });
                    }
                }
                b"W" | b"W*" => clip_next = true,
                b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"S" | b"s" | b"n" => {
                    let fills = !matches!(op.op.as_slice(), b"S" | b"s" | b"n");
                    let even_odd = op.op.ends_with(b"*");
                    if fills && gs.opaque() && !gs.pattern && !gs.paints_nothing && !optional {
                        let pieces: Vec<Option<Matrix>> = path.iter().map(parallelogram).collect();
                        // Several pieces fill their union only when they can't cut holes in one
                        // another: nonzero winding, every piece turning the same way.
                        let same_way = pieces.iter().flatten().map(|m| orientation(m) > 0.0).collect::<Vec<_>>();
                        let union = pieces.len() == 1 || (!even_odd && same_way.windows(2).all(|w| w.first() == w.get(1)));
                        if union {
                            for m in pieces.iter().flatten() {
                                self.push(at, *m, &gs, Cover::Shape);
                            }
                        }
                    }
                    if std::mem::take(&mut clip_next) {
                        gs.clip = match (gs.clip.take(), path.as_slice()) {
                            (Some(mut c), [one]) if c.len() < MAX_CLIPS => parallelogram(one).and_then(|m| m.invert()).map(|m| {
                                c.push(m);
                                c
                            }),
                            _ => None,
                        };
                    }
                    path.clear();
                }
                b"BI" => {
                    let stencil = op.inline.as_ref().is_some_and(|(d, _)| {
                        [&b"IM"[..], b"ImageMask"].iter().any(|k| matches!(d.get(k), Some(Object::Bool(true))))
                            || d.contains(b"SMask")
                            || d.contains(b"Mask")
                    });
                    if gs.opaque() && !optional && !stencil {
                        self.push(at, gs.ctm, &gs, Cover::Shape);
                    }
                }
                b"Do" => {
                    let Some(name) = op.name(0) else { continue };
                    let Some(o) = xobjects.get(name) else { continue };
                    let obj = doc.resolve(o);
                    let Object::Stream(s) = &*obj else { continue };
                    if optional || s.dict.contains(b"OC") {
                        continue;
                    }
                    match s.dict.name(b"Subtype") {
                        Some(b"Image") => {
                            if gs.opaque() && opaque_image(doc, &s.dict) {
                                let int = |k: &[u8]| s.dict.get(k).map(|v| doc.resolve(v)).and_then(|v| v.as_int()).unwrap_or(0);
                                let kind = if int(b"Width") > 1 && int(b"Height") > 1 { Cover::Image } else { Cover::Shape };
                                self.push(at, gs.ctm, &gs, kind);
                            }
                        }
                        Some(b"Form") => {
                            let Some(form) = crate::text::form_call(doc, resources, name, gs.ctm, &self.path, &mut self.visits) else { continue };
                            let mut inner = gs.clone();
                            inner.ctm = form.ctm;
                            // A transparency group starts with alpha 1, no soft mask and a normal
                            // blend mode, and is painted onto the page with the state at its `Do`
                            // (ISO 32000-2 11.6.6): drawn translucently, nothing in it is opaque
                            // on the page.
                            let group = s.dict.get(b"Group").and_then(|g| doc.dict(g)).is_some_and(|g| g.name(b"S") == Some(b"Transparency"));
                            if group {
                                inner.translucent_group = !gs.opaque();
                                inner.alpha = 1.0;
                                inner.soft_mask = false;
                                inner.normal_blend = true;
                            }
                            // The form is clipped to its box.
                            let bbox = s.dict.get(b"BBox").map(|b| doc.resolve(b)).and_then(|b| {
                                let v: Vec<f64> = b.as_array()?.iter().filter_map(|x| doc.resolve(x).as_f64()).collect();
                                <[f64; 4]>::try_from(v).ok()
                            });
                            if let Some([x0, y0, x1, y1]) = bbox {
                                let m = Matrix([x1 - x0, 0.0, 0.0, y1 - y0, x0, y0]).then(&form.ctm);
                                inner.clip = match (inner.clip.take(), m.invert()) {
                                    (Some(mut c), Some(inv)) if c.len() < MAX_CLIPS => {
                                        c.push(inv);
                                        Some(c)
                                    }
                                    _ => None,
                                };
                            }
                            if let Some(r) = form.obj {
                                self.path.push(r);
                            }
                            let ops = parse(&form.data).ops;
                            self.walk(&ops, &form.resources, inner, Some(at));
                            if form.obj.is_some() {
                                self.path.pop();
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}

/// An image that paints every sample of its box opaquely: not a stencil mask, without a soft
/// mask, a mask (colour key or explicit) or transparency in its JPEG 2000 data, in a colour space
/// that paints.
fn opaque_image(doc: &Document, d: &Dict) -> bool {
    let stencil = d.get(b"ImageMask").map(|v| doc.resolve(v)).is_some_and(|v| matches!(*v, Object::Bool(true)));
    let in_data = d.get(b"SMaskInData").map(|v| doc.resolve(v)).and_then(|v| v.as_int()).unwrap_or(0);
    let nothing = d.get(b"ColorSpace").map(|v| doc.resolve(v)).is_some_and(|v| space_paints_nothing(doc, &v));
    !stencil && !d.contains(b"SMask") && !d.contains(b"Mask") && in_data == 0 && !nothing
}

/// The opaque paints of page `page`, in content order.
fn paints(doc: &Document, page: usize) -> Result<Vec<Paint>, EditError> {
    let p = crate::text::page_dict(doc, page)?;
    // Parsed exactly as the text lines are (their words' operators index these).
    let pieces = Pieces::join(&crate::text::content_streams(doc, &p.dict).into_iter().map(|(_, d)| d).collect::<Vec<_>>());
    paints_of(doc, page, &pieces.parse().ops)
}

/// The opaque paints `ops` (page `page`'s operators, parsed joined) draw, in content order.
fn paints_of(doc: &Document, page: usize, ops: &[Op]) -> Result<Vec<Paint>, EditError> {
    let p = crate::text::page_dict(doc, page)?;
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let mut w = Walk { doc, paints: Vec::new(), path: Vec::new(), visits: 0 };
    let gs = Gs {
        ctm: Matrix::IDENTITY,
        clip: Some(Vec::new()),
        alpha: 1.0,
        soft_mask: false,
        normal_blend: true,
        translucent_group: false,
        pattern: false,
        paints_nothing: false,
        render_mode: 0,
    };
    w.walk(ops, &res, gs, None);
    Ok(w.paints)
}

/// Whether each run of text (the operator drawing it, of page `page`'s operators `ops` parsed
/// joined, its box's bottom-left, bottom-right and top-left corners, and whether it is drawn
/// invisibly by its rendering mode) is visible text painted over by something drawn later. Such
/// runs are read as hidden text as they are gathered into lines, so they join as invisible
/// recognised words do (each its own size) and never with visible text.
pub(crate) fn covered_runs(doc: &Document, page: usize, ops: &[Op], runs: &[(usize, [[f64; 2]; 3], bool)]) -> Vec<bool> {
    if runs.iter().all(|r| r.2) {
        return vec![false; runs.len()];
    }
    let paints = match paints_of(doc, page, ops) {
        Ok(p) if !p.is_empty() => p,
        _ => return vec![false; runs.len()],
    };
    runs.iter()
        .map(|(op, quad, invisible)| {
            let corners = shrunk(quad);
            !invisible && paints.iter().any(|p| p.covers(*op, &corners))
        })
        .collect()
}

/// The corners of a word's box (bottom-left, bottom-right, top-left), drawn in a little towards
/// its middle: a font's ascent and descent reach past its letters.
fn shrunk(q: &[[f64; 2]; 3]) -> [[f64; 2]; 4] {
    let [o, r, t] = *q;
    let along = [r[0] - o[0], r[1] - o[1]];
    let up = [t[0] - o[0], t[1] - o[1]];
    let (la, lu) = (along[0].hypot(along[1]), up[0].hypot(up[1]));
    let margin = (0.1 * lu).min(1.0);
    let fa = if la > 1e-9 { (margin / la).min(0.25) } else { 0.0 };
    let fu = if lu > 1e-9 { (margin / lu).min(0.25) } else { 0.0 };
    let at = |s: f64, u: f64| [o[0] + along[0] * s + up[0] * u, o[1] + along[1] * s + up[1] * u];
    [at(fa, fu), at(1.0 - fa, fu), at(fa, 1.0 - fu), at(1.0 - fa, 1.0 - fu)]
}

/// What paints over each of `lines` (page `page`'s, [`crate::text::text_lines`]), if anything: the
/// paint drawn last over each word decides, and a line is painted over when all its words are
/// visible text painted over (by a shape when any of them is). Pictures are the page's scan
/// ([`Cover::Image`]) when they paint over at least half the characters the page draws visibly,
/// else they hide what they cover as shapes do ([`Cover::Picture`]).
pub(crate) fn covers(doc: &Document, page: usize, lines: &[TextLine]) -> Vec<Option<Cover>> {
    let mut out = vec![None; lines.len()];
    if lines.iter().flat_map(|l| &l.words).all(|w| w.invisible) {
        return out;
    }
    let paints = match paints(doc, page) {
        Ok(p) if !p.is_empty() => p,
        _ => return out,
    };
    let chars = |w: &crate::text::ShownWord| w.text.chars().filter(|c| !c.is_whitespace()).count();
    // Characters drawn visibly, and those of them a picture paints over (the scan's share).
    let (mut shown, mut under_pictures) = (0usize, 0usize);
    for (l, o) in lines.iter().zip(out.iter_mut()) {
        shown = shown.saturating_add(l.words.iter().filter(|w| !w.invisible).map(chars).sum());
        let Some(first) = l.words.iter().map(|w| w.op).min() else { continue };
        let r = l.rect;
        let near: Vec<&Paint> =
            paints.iter().filter(|p| p.op > first && p.bbox[0] <= r[2] && p.bbox[2] >= r[0] && p.bbox[1] <= r[3] && p.bbox[3] >= r[1]).collect();
        if near.is_empty() {
            continue;
        }
        let mut kind = Some(Cover::Image);
        let mut pictured = 0usize;
        for w in &l.words {
            let top = if w.invisible { None } else { near.iter().rev().find(|p| p.covers(w.op, &shrunk(&w.quad))) };
            match top {
                None => kind = None,
                Some(p) if p.kind == Cover::Shape => kind = kind.map(|_| Cover::Shape),
                Some(_) => pictured = pictured.saturating_add(chars(w)),
            }
        }
        under_pictures = under_pictures.saturating_add(pictured);
        *o = kind;
    }
    if under_pictures.saturating_mul(2) < shown {
        for o in out.iter_mut().filter(|o| **o == Some(Cover::Image)) {
            *o = Some(Cover::Picture);
        }
    }
    out
}

/// What paints over each line of page `page` ([`crate::text_lines`]' page lines), if anything.
pub fn painted_over(doc: &Document, page: usize) -> Result<Vec<Option<Cover>>, EditError> {
    let lines = crate::text::text_lines(doc, page)?;
    Ok(covers(doc, page, &lines))
}

/// Refuse to edit `lines` (indexes into [`crate::text::text_lines`]) as visible text when one of
/// them is painted over and isn't a scan's recognised text (which an edit repaints in the scan):
/// the change would show nowhere.
pub(crate) fn check_shown(doc: &Document, page: usize, lines: &[usize]) -> Result<(), EditError> {
    let all = crate::text::text_lines(doc, page)?;
    if !lines.iter().filter_map(|i| all.get(*i)).any(|l| l.invisible && !l.scanned) {
        return Ok(());
    }
    let covers = covers(doc, page, &all);
    for i in lines {
        let (Some(l), Some(Some(cover))) = (all.get(*i), covers.get(*i)) else { continue };
        if l.scanned {
            continue;
        }
        let what = match cover {
            Cover::Shape => "a filled shape drawn over it",
            Cover::Image | Cover::Picture => "a picture drawn over it",
        };
        return Err(EditError::Invalid(format!(
            "\"{}\" is hidden by {what}, so changing it would change nothing that shows; edit or remove what covers it instead",
            l.text
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_cornered_pieces_are_parallelograms() {
        let rect = Sub { points: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 5.0], [0.0, 5.0]], curved: false };
        let m = parallelogram(&rect).unwrap();
        assert_eq!(m.0, [10.0, 0.0, 0.0, 5.0, 0.0, 0.0]);
        let closed = Sub { points: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 5.0], [0.0, 5.0], [0.0, 0.0]], curved: false };
        assert!(parallelogram(&closed).is_some());
        let kite = Sub { points: vec![[0.0, 0.0], [10.0, 0.0], [12.0, 9.0], [0.0, 5.0]], curved: false };
        assert!(parallelogram(&kite).is_none());
        let curved = Sub { curved: true, ..rect };
        assert!(parallelogram(&curved).is_none());
    }

    #[test]
    fn a_box_is_drawn_in_towards_its_middle() {
        let c = shrunk(&[[0.0, 0.0], [100.0, 0.0], [0.0, 20.0]]);
        assert_eq!(c[0], [1.0, 1.0]);
        assert_eq!(c[3], [99.0, 19.0]);
    }
}
