//! Text geometry for Edit text: where a line of text sits in its *own* frame.
//!
//! A run of text is drawn through the text rendering matrix (`Tm × CTM`, ISO 32000-2 §9.4.4), so
//! a line can run at any angle, be mirrored, or be sheared, and a page can carry `/Rotate`. Page
//! space (user space) rectangles and "x" or "baseline" numbers then say little: the lines of a
//! rotated paragraph have different `x` *and* different `y`. A [`Frame`] keeps what the editor
//! needs, in the line's text space instead: the start point, the unit vectors along the baseline
//! and "up", and the extents along each. Grouping, wrapping, alignment and the page-edge room of
//! a growing line are all measured in a frame, so upright text is just the case where the frame
//! is the page's x and y axes.
//!
//! Matrices are never "fixed": a mirrored or sheared matrix keeps its signs and skew, and edits
//! are made in text space (`Td`, `TJ`, `Tj`) under the line's own `Tm`.
//!
//! The up axis need not be perpendicular to the baseline (a sheared matrix), so positions are
//! coordinates `(along, up)` in that possibly oblique basis, both in user-space lengths.

use pdfcraft_content::Matrix;

/// A run (or line) of text in its own frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Frame {
    /// Where the run starts in user space (the baseline origin, with text rise).
    pub origin: (f64, f64),
    /// Unit vector along the baseline, the direction the text advances.
    pub along: [f64; 2],
    /// Unit vector of text-space "up".
    pub up: [f64; 2],
    /// User-space length of one text-space unit along the baseline and along up.
    pub kx: f64,
    pub ky: f64,
    /// Extent along the baseline relative to `origin` (user space): `[min, max]`.
    pub u: [f64; 2],
    /// Extent along up relative to `origin`: `[descent, ascent]` side first.
    pub v: [f64; 2],
}

fn finite(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

fn ordered(a: f64, b: f64) -> [f64; 2] {
    if a <= b { [a, b] } else { [b, a] }
}

fn unit(x: f64, y: f64, fallback: [f64; 2]) -> [f64; 2] {
    let n = x.hypot(y);
    if n.is_finite() && n > 1e-12 { [x / n, y / n] } else { fallback }
}

fn cross(p: [f64; 2], q: [f64; 2]) -> f64 {
    p[0] * q[1] - p[1] * q[0]
}

fn dot(p: [f64; 2], q: [f64; 2]) -> f64 {
    p[0] * q[0] + p[1] * q[1]
}

impl Frame {
    /// The frame of a run starting with text rendering matrix `trm` (`Tm × CTM`), with text rise
    /// `rise`, that advances `advance` text-space units (horizontal scaling included) and whose
    /// glyph box reaches `below` (usually negative) to `above` text-space units from the baseline.
    pub(crate) fn new(trm: &Matrix, rise: f64, advance: f64, below: f64, above: f64) -> Frame {
        let [a, b, c, d, ..] = trm.0.map(finite);
        let origin = trm.apply(0.0, rise);
        let (kx, ky) = (a.hypot(b), c.hypot(d));
        Frame {
            origin: (finite(origin.0), finite(origin.1)),
            along: unit(a, b, [1.0, 0.0]),
            up: unit(c, d, [0.0, 1.0]),
            kx,
            ky,
            u: ordered(0.0, finite(advance * kx)),
            v: ordered(finite(below * ky), finite(above * ky)),
        }
    }

    /// The frame of a run written vertically (a font with `/WMode 1`, ISO 32000-2 §9.7.4.3): it
    /// advances down text space's y axis, so the baseline runs along text-space −y and "up" is
    /// text-space +x (the next column, set to the left, is below it in this frame, as the next
    /// line of horizontal text is). `advance` is how far it goes down (text space) and `left`,
    /// `right` how far its glyphs reach across, from the vertical origin (text space, usually
    /// half an em either way).
    pub(crate) fn vertical(trm: &Matrix, rise: f64, advance: f64, left: f64, right: f64) -> Frame {
        let [a, b, c, d, ..] = trm.0.map(finite);
        let origin = trm.apply(0.0, rise);
        let (kx, ky) = (c.hypot(d), a.hypot(b));
        Frame {
            origin: (finite(origin.0), finite(origin.1)),
            along: unit(-c, -d, [0.0, -1.0]),
            up: unit(a, b, [1.0, 0.0]),
            kx,
            ky,
            u: ordered(0.0, finite(advance * kx)),
            v: ordered(finite(left * ky), finite(right * ky)),
        }
    }

    /// Coordinates `(along, up)` of the user-space point `p` relative to the frame's origin.
    pub(crate) fn coords(&self, p: (f64, f64)) -> (f64, f64) {
        let (dx, dy) = (p.0 - self.origin.0, p.1 - self.origin.1);
        let det = cross(self.along, self.up);
        if det.abs() > 0.05 {
            ((dx * self.up[1] - dy * self.up[0]) / det, (self.along[0] * dy - self.along[1] * dx) / det)
        } else {
            // Axes (nearly) parallel: no basis. Project on the baseline and its normal.
            let normal = if det < 0.0 { [self.along[1], -self.along[0]] } else { [-self.along[1], self.along[0]] };
            (dx * self.along[0] + dy * self.along[1], dx * normal[0] + dy * normal[1])
        }
    }

    /// The user-space point at coordinates `(along, up)`.
    pub(crate) fn point(&self, along: f64, up: f64) -> (f64, f64) {
        (self.origin.0 + self.along[0] * along + self.up[0] * up, self.origin.1 + self.along[1] * along + self.up[1] * up)
    }

    /// Whether `o` runs in the same direction along the baseline.
    pub(crate) fn same_direction(&self, o: &Frame) -> bool {
        cross(self.along, o.along).abs() < 0.02 && dot(self.along, o.along) > 0.0
    }

    /// Whether `o` has the same baseline direction and (about) the same up direction.
    pub(crate) fn parallel(&self, o: &Frame) -> bool {
        self.same_direction(o) && cross(self.up, o.up).abs() < 0.1 && dot(self.up, o.up) > 0.0
    }

    /// Grow this frame's extents to hold `o` (a run of the same line or paragraph).
    pub(crate) fn absorb(&mut self, o: &Frame) {
        let (a, b) = self.coords(o.origin);
        self.u = [self.u[0].min(a + o.u[0]), self.u[1].max(a + o.u[1])];
        self.v = [self.v[0].min(b + o.v[0]), self.v[1].max(b + o.v[1])];
    }

    /// Extent along the baseline, in user space.
    pub(crate) fn length(&self) -> f64 {
        (self.u[1] - self.u[0]).max(0.0)
    }

    /// Extent along up (descent to ascent), in user space.
    pub(crate) fn height(&self) -> f64 {
        (self.v[1] - self.v[0]).max(0.0)
    }

    /// The direction of the baseline in degrees, counter-clockwise from the user-space x axis
    /// (0 for ordinary text, 90 for text reading upwards), in `(-180, 180]`.
    pub(crate) fn angle(&self) -> f64 {
        let a = self.along[1].atan2(self.along[0]).to_degrees();
        if a.abs() < 1e-9 { 0.0 } else { a }
    }

    /// The point on the baseline where the line's box begins, and where it ends.
    pub(crate) fn start_point(&self) -> (f64, f64) {
        self.point(self.u[0], 0.0)
    }

    pub(crate) fn end_point(&self) -> (f64, f64) {
        self.point(self.u[1], 0.0)
    }

    /// Whether the glyph box is mirrored (the up axis lies clockwise of the baseline).
    #[cfg(test)]
    pub(crate) fn mirrored(&self) -> bool {
        cross(self.along, self.up) < 0.0
    }
}

/// A matrix element written back as it was read: an integer when it is one, else at full
/// precision (the content crate's `num` keeps four decimals, which would turn a rotated line).
pub(crate) fn exact(v: f64) -> pdfcraft_cos::Object {
    if v.fract() == 0.0 && v.abs() < 1e15 { pdfcraft_cos::Object::Int(v as i64) } else { pdfcraft_cos::Object::Real(v) }
}

/// The baseline gap from line `prev` to the line `next` below it (positive when `next` is
/// further along the paragraph, measured up the text's own up axis), in user space.
pub(crate) fn line_gap(prev: &Frame, next: &Frame) -> f64 {
    -prev.coords(next.origin).1
}

/// Whether run `next` continues the line whose last run is `prev`: on its baseline (within a
/// third of `size`), starting close behind or just after the previous run's end. Returns the
/// gap between them along the baseline.
pub(crate) fn continues(prev: &Frame, next: &Frame, size: f64) -> Option<f64> {
    if !prev.same_direction(next) {
        return None;
    }
    let (along, across) = prev.coords(next.origin);
    let gap = along - prev.u[1];
    (across.abs() < size * 0.3 && gap > -size && gap < size * 3.0).then_some(gap)
}

/// Whether lines `a` and `b` share a left edge, a centre or a right edge, measured along `a`'s
/// baseline, within `tol`.
pub(crate) fn aligned(a: &Frame, b: &Frame, tol: f64) -> bool {
    let (at, _) = a.coords(b.origin);
    let centre_a = (a.u[0] + a.u[1]) / 2.0;
    let centre_b = at + (b.u[0] + b.u[1]) / 2.0;
    at.abs() < tol || (centre_b - centre_a).abs() < tol || (at + b.u[1] - a.u[1]).abs() < tol
}

/// How much of the smaller of the two frames' glyph boxes the other covers, in `a`'s frame;
/// 0 when they don't run the same way.
pub(crate) fn overlap(a: &Frame, b: &Frame) -> f64 {
    if !a.parallel(b) {
        return 0.0;
    }
    let (at, up) = a.coords(b.origin);
    let ix = (a.u[1].min(at + b.u[1]) - a.u[0].max(at + b.u[0])).max(0.0);
    let iy = (a.v[1].min(up + b.v[1]) - a.v[0].max(up + b.v[0])).max(0.0);
    let small = (a.length() * a.height()).min(b.length() * b.height());
    if small > 0.0 { ix * iy / small } else { 0.0 }
}

/// The distance from `p` along unit direction `dir` to the edge of `crop` (`[x0, y0, x1, y1]`);
/// negative when `p` is already beyond that edge.
fn ray_to_edge(p: (f64, f64), dir: [f64; 2], crop: [f64; 4]) -> f64 {
    let mut t = f64::INFINITY;
    if dir[0] > 1e-9 {
        t = t.min((crop[2] - p.0) / dir[0]);
    } else if dir[0] < -1e-9 {
        t = t.min((crop[0] - p.0) / dir[0]);
    }
    if dir[1] > 1e-9 {
        t = t.min((crop[3] - p.1) / dir[1]);
    } else if dir[1] < -1e-9 {
        t = t.min((crop[1] - p.1) / dir[1]);
    }
    if t.is_finite() { t } else { 0.0 }
}

/// The room a single line has to grow, measured along its baseline from its start (or, going
/// backwards for right-to-left text, from its end) after moving by `offset`, to the page edge
/// in that direction, less a margin of 36 points.
pub(crate) fn room_to_grow(f: &Frame, backwards: bool, offset: [f64; 2], crop: [f64; 4]) -> f64 {
    let (p, dir) = if backwards { (f.end_point(), [-f.along[0], -f.along[1]]) } else { (f.start_point(), f.along) };
    ray_to_edge((p.0 + offset[0], p.1 + offset[1]), dir, crop) - 36.0
}

/// How far (text-space units) a right-to-left line that now shows `width` text-space units of
/// text (horizontal scaling included) moves its start so that it keeps its right edge.
pub(crate) fn rtl_shift(f: &Frame, width: f64) -> f64 {
    f.u[1] / f.kx.max(1e-9) - width
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(m: [f64; 6]) -> Frame {
        Frame::new(&Matrix(m), 0.0, 10.0, -0.2, 0.8)
    }

    #[test]
    fn an_upright_frame_is_the_page_axes() {
        let f = frame([1.0, 0.0, 0.0, 1.0, 72.0, 700.0]);
        assert_eq!((f.along, f.up, f.angle()), ([1.0, 0.0], [0.0, 1.0], 0.0));
        assert_eq!((f.length(), f.height()), (10.0, 1.0));
        assert_eq!(f.coords((82.0, 705.0)), (10.0, 5.0));
        assert_eq!(f.start_point(), (72.0, 700.0));
    }

    #[test]
    fn a_turned_frame_measures_along_its_own_axes() {
        let f = frame([0.0, 1.0, -1.0, 0.0, 100.0, 100.0]);
        assert!((f.angle() - 90.0).abs() < 1e-9);
        let (a, u) = f.coords((100.0, 120.0));
        assert!((a - 20.0).abs() < 1e-9 && u.abs() < 1e-9);
        // The next line sits to the left (up is -x), so a line below in the text is to the right.
        let below = frame([0.0, 1.0, -1.0, 0.0, 114.0, 100.0]);
        assert!((line_gap(&f, &below) - 14.0).abs() < 1e-9);
    }

    #[test]
    fn mirrored_and_sheared_frames_keep_their_signs() {
        let m = frame([-1.0, 0.0, 0.0, 1.0, 100.0, 100.0]);
        assert!((m.angle() - 180.0).abs() < 1e-9 && m.mirrored());
        let flipped = frame([1.0, 0.0, 0.0, -1.0, 100.0, 100.0]);
        assert!(flipped.mirrored());
        // Shear: up leans; two lines one text line apart are one apart along up, not along y.
        let s = frame([1.0, 0.0, 0.5, 1.0, 0.0, 0.0]);
        let (a, u) = s.coords(s.point(3.0, 7.0));
        assert!((a - 3.0).abs() < 1e-9 && (u - 7.0).abs() < 1e-9);
    }

    #[test]
    fn room_runs_to_the_edge_in_the_text_direction() {
        let crop = [0.0, 0.0, 600.0, 800.0];
        let up = frame([1.0, 0.0, 0.0, 1.0, 72.0, 700.0]);
        assert!((room_to_grow(&up, false, [0.0, 0.0], crop) - (600.0 - 72.0 - 36.0)).abs() < 1e-9);
        let side = frame([0.0, 1.0, -1.0, 0.0, 100.0, 100.0]);
        assert!((room_to_grow(&side, false, [0.0, 0.0], crop) - (700.0 - 36.0)).abs() < 1e-9);
        // Right to left grows back towards the start of the page.
        assert!((room_to_grow(&up, true, [0.0, 0.0], crop) - (82.0 - 36.0)).abs() < 1e-9);
    }
}
