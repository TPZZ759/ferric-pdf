//! Edit text on screen for text at any angle: the box of a line, paragraph or word along the
//! text's own axes (a rotated, mirrored or sheared parallelogram), mapped through the page view
//! (crop box, `/Rotate`, view rotation). Upright text is the case where the box is a rectangle.

use egui::{Color32, Pos2, Rect, Shape, Stroke, Vec2};
use pdfcraft_engine::{TextBlock, TextLine};
use pdfcraft_render::DocInfo;

use crate::canvas::PageXform;

/// A box in user space along the text's axes: start-bottom, end-bottom, end-top, start-top
/// ("bottom" is the descent side, "start" where the text begins along its baseline).
pub(crate) type UserQuad = [[f64; 2]; 4];

fn finite(v: f64) -> bool {
    v.is_finite()
}

fn rect_quad(r: [f64; 4]) -> UserQuad {
    [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]]
}

/// The box of a run whose frame-aligned box has axes `along`/`up` (unit vectors), extents
/// `length`/`height`, and bounding box `rect`: the bounding box fixes the start-bottom corner.
fn frame_quad(rect: [f64; 4], along: [f64; 2], up: [f64; 2], length: f64, height: f64) -> UserQuad {
    let ok = rect.iter().chain(&along).chain(&up).all(|v| finite(*v)) && finite(length) && finite(height) && length > 1e-6 && height > 1e-6;
    if !ok {
        return rect_quad(rect);
    }
    let la = [along[0] * length, along[1] * length];
    let hu = [up[0] * height, up[1] * height];
    let p0 = [rect[0] - la[0].min(0.0) - hu[0].min(0.0), rect[1] - la[1].min(0.0) - hu[1].min(0.0)];
    [p0, [p0[0] + la[0], p0[1] + la[1]], [p0[0] + la[0] + hu[0], p0[1] + la[1] + hu[1]], [p0[0] + hu[0], p0[1] + hu[1]]]
}

/// The box of a line along its own axes.
pub(crate) fn line_quad(l: &TextLine) -> UserQuad {
    frame_quad(l.rect, l.advance_axis, l.up_axis, l.length, l.height)
}

/// Coordinates in the (possibly oblique) basis `a`, `u`; `None` when the axes are (nearly) parallel.
fn solve(a: [f64; 2], u: [f64; 2], p: [f64; 2]) -> Option<(f64, f64)> {
    let det = a[0] * u[1] - a[1] * u[0];
    (det.abs() > 0.05).then(|| ((p[0] * u[1] - p[1] * u[0]) / det, (a[0] * p[1] - a[1] * p[0]) / det))
}

/// The box of a paragraph along its first line's axes, holding all its lines.
pub(crate) fn block_quad(b: &TextBlock, lines: &[TextLine]) -> UserQuad {
    let members: Vec<&TextLine> = b.lines.iter().filter_map(|i| lines.get(*i)).collect();
    let Some(first) = members.first() else { return rect_quad(b.rect) };
    let (a, u) = (first.advance_axis, first.up_axis);
    let (mut s0, mut s1, mut t0, mut t1) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
    for l in &members {
        for p in line_quad(l) {
            let Some((s, t)) = solve(a, u, p) else { return rect_quad(b.rect) };
            if finite(s) && finite(t) {
                (s0, s1, t0, t1) = (s0.min(s), s1.max(s), t0.min(t), t1.max(t));
            }
        }
    }
    if !(finite(s0) && finite(s1) && finite(t0) && finite(t1)) {
        return rect_quad(b.rect);
    }
    let point = |s: f64, t: f64| [a[0] * s + u[0] * t, a[1] * s + u[1] * t];
    [point(s0, t0), point(s1, t0), point(s1, t1), point(s0, t1)]
}

/// The length of a user-space box along its baseline (start to end).
pub(crate) fn user_length(q: &UserQuad) -> f64 {
    (q[1][0] - q[0][0]).hypot(q[1][1] - q[0][1])
}

/// The unit vector along a user-space box's baseline.
pub(crate) fn user_along(q: &UserQuad) -> [f64; 2] {
    let n = user_length(q);
    if n > 1e-9 { [(q[1][0] - q[0][0]) / n, (q[1][1] - q[0][1]) / n] } else { [1.0, 0.0] }
}

/// A box on screen: the user-space box's corners, in the same order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Quad(pub [Pos2; 4]);

/// What a pointer on a box takes hold of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Edge {
    /// The edge where the text starts, or where it ends (along its baseline).
    Start,
    End,
}

impl Quad {
    pub fn from_user(xf: &PageXform, info: &DocInfo, page: usize, q: &UserQuad) -> Quad {
        Quad(q.map(|p| xf.user_point(info, page, [p[0] as f32, p[1] as f32])))
    }

    /// The axis-aligned rectangle as a box (for content without text axes).
    #[cfg(test)]
    pub fn from_rect(r: Rect) -> Quad {
        Quad([r.left_bottom(), r.right_bottom(), r.right_top(), r.left_top()])
    }

    /// Screen vector along the baseline (start to end), and from the bottom to the top.
    pub fn along(&self) -> Vec2 {
        self.0[1] - self.0[0]
    }

    pub fn up(&self) -> Vec2 {
        self.0[3] - self.0[0]
    }

    pub fn length(&self) -> f32 {
        self.along().length()
    }

    pub fn height(&self) -> f32 {
        self.up().length()
    }

    pub fn along_unit(&self) -> Vec2 {
        let v = self.along();
        if v.length() > 1e-3 { v / v.length() } else { Vec2::X }
    }

    pub fn up_unit(&self) -> Vec2 {
        let v = self.up();
        if v.length() > 1e-3 { v / v.length() } else { -Vec2::Y }
    }

    pub fn bounding_rect(&self) -> Rect {
        self.0.iter().fold(Rect::NOTHING, |r, p| r.union(Rect::from_min_max(*p, *p)))
    }

    pub fn center(&self) -> Pos2 {
        Pos2::new((self.0[0].x + self.0[2].x) / 2.0, (self.0[0].y + self.0[2].y) / 2.0)
    }

    pub fn translate(&self, v: Vec2) -> Quad {
        Quad(self.0.map(|p| p + v))
    }

    /// Whether the box reads upright on screen: baseline to the right, up the screen, unsheared.
    pub fn upright_on_screen(&self) -> bool {
        let (a, u) = (self.along_unit(), self.up_unit());
        a.x > 0.999 && a.y.abs() < 0.03 && u.y < -0.999 && u.x.abs() < 0.03
    }

    /// The box grown by `px` screen pixels on every side, along its own axes.
    pub fn expand(&self, px: f32) -> Quad {
        let (a, u) = (self.along_unit() * px, self.up_unit() * px);
        let [p0, p1, p2, p3] = self.0;
        Quad([p0 - a - u, p1 + a - u, p2 + a + u, p3 - a + u])
    }

    /// `p` in the box's own coordinates: (0, 0) at start-bottom, (1, 1) at end-top.
    fn local(&self, p: Pos2) -> Option<(f32, f32)> {
        let (a, u, d) = (self.along(), self.up(), p - self.0[0]);
        let det = a.x * u.y - a.y * u.x;
        (det.abs() > 1e-3).then(|| ((d.x * u.y - d.y * u.x) / det, (a.x * d.y - a.y * d.x) / det))
    }

    pub fn contains(&self, p: Pos2) -> bool {
        match self.local(p) {
            Some((s, t)) => (0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&t),
            None => self.bounding_rect().contains(p),
        }
    }

    /// The start or end edge that `p` grabs: anywhere along the edge, within `reach` pixels of it.
    /// A short box keeps its middle for moving.
    pub fn edge_at(&self, p: Pos2, reach: f32) -> Option<Edge> {
        let (s, t) = self.local(p)?;
        let (len, h) = (self.length().max(1e-3), self.height().max(1e-3));
        if t * h < -reach || t * h > h + reach {
            return None;
        }
        let inside = reach.min(len / 4.0);
        let (ds, de) = (s * len, (1.0 - s) * len);
        match (ds >= -reach && ds <= inside, de >= -reach && de <= inside) {
            (true, true) if ds <= de => Some(Edge::Start),
            (_, true) => Some(Edge::End),
            (true, false) => Some(Edge::Start),
            _ => None,
        }
    }

    /// The box with its start or end edge moved by `d` pixels along the baseline, never shorter
    /// than `min` pixels.
    pub fn with_edge_moved(&self, edge: Edge, d: f32, min: f32) -> Quad {
        let a = self.along_unit();
        let len = self.length();
        let [p0, p1, p2, p3] = self.0;
        match edge {
            Edge::End => {
                let d = d.max(min - len);
                Quad([p0, p1 + a * d, p2 + a * d, p3])
            }
            Edge::Start => {
                let d = d.min(len - min);
                Quad([p0 + a * d, p1, p2, p3 + a * d])
            }
        }
    }

    /// The handle drawn on an edge: a small box along the edge, centred on it.
    pub fn edge_handle(&self, edge: Edge) -> Quad {
        let (a, u) = (self.along_unit(), self.up_unit());
        let mid = match edge {
            Edge::Start => self.0[0] + self.up() * 0.5,
            Edge::End => self.0[1] + self.up() * 0.5,
        };
        let (w, h) = (3.5, (self.height() * 0.5).clamp(14.0, 28.0) / 2.0);
        Quad([mid - a * w - u * h, mid + a * w - u * h, mid + a * w + u * h, mid - a * w + u * h])
    }

    pub fn stroke(&self, painter: &egui::Painter, stroke: Stroke) {
        painter.add(Shape::closed_line(self.0.to_vec(), stroke));
    }

    /// A dashed outline (recognised text over a scan).
    pub fn dashed(&self, painter: &egui::Painter, stroke: Stroke) {
        let mut path = self.0.to_vec();
        path.push(self.0[0]);
        painter.extend(Shape::dashed_line(&path, stroke, 4.0, 3.0));
    }

    pub fn fill(&self, painter: &egui::Painter, fill: Color32, stroke: Stroke) {
        painter.add(Shape::convex_polygon(self.0.to_vec(), fill, stroke));
    }

    /// The resize cursor for dragging an edge across the baseline's direction on screen.
    pub fn resize_cursor(&self) -> egui::CursorIcon {
        let a = self.along();
        // Screen y points down: (1, 1) runs from top-left to bottom-right.
        let deg = a.y.atan2(a.x).to_degrees().rem_euclid(180.0);
        match deg {
            d if !(22.5..157.5).contains(&d) => egui::CursorIcon::ResizeHorizontal,
            d if d < 67.5 => egui::CursorIcon::ResizeNwSe,
            d if d < 112.5 => egui::CursorIcon::ResizeVertical,
            _ => egui::CursorIcon::ResizeNeSw,
        }
    }

    /// The angle of the baseline on screen, in radians clockwise from the screen's x axis (as
    /// egui's rotated text takes it).
    pub fn screen_angle(&self) -> f32 {
        let a = self.along();
        a.y.atan2(a.x)
    }

    /// The corner where text laid out along the baseline starts: the start corner on the side
    /// that is "up" for text turned to the baseline's angle (the top for ordinary text, and the
    /// descent side of a mirrored line, whose glyphs stand the other way up on screen).
    pub fn text_origin(&self) -> Pos2 {
        let a = self.along_unit();
        // Screen-up for text running along `a`: `a` turned a quarter counter-clockwise on screen.
        let up = Vec2::new(a.y, -a.x);
        if self.up().dot(up) >= 0.0 { self.0[3] } else { self.0[0] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turned_box_is_found_from_its_bounding_box() {
        // A 100 × 10 box turned 30°: its bounding box and axes give its corners back.
        let (c, s) = (30f64.to_radians().cos(), 30f64.to_radians().sin());
        let (along, up) = ([c, s], [-s, c]);
        let p0 = [50.0, 40.0];
        let corners = [
            p0,
            [p0[0] + 100.0 * c, p0[1] + 100.0 * s],
            [p0[0] + 100.0 * c - 10.0 * s, p0[1] + 100.0 * s + 10.0 * c],
            [p0[0] - 10.0 * s, p0[1] + 10.0 * c],
        ];
        let rect =
            corners.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |r, p| [r[0].min(p[0]), r[1].min(p[1]), r[2].max(p[0]), r[3].max(p[1])]);
        let q = frame_quad(rect, along, up, 100.0, 10.0);
        for (got, want) in q.iter().zip(corners) {
            assert!((got[0] - want[0]).abs() < 1e-9 && (got[1] - want[1]).abs() < 1e-9, "{q:?} vs {corners:?}");
        }
        assert!((user_length(&q) - 100.0).abs() < 1e-9);
        // Upside down (180°) and mirrored (up = -y) boxes too.
        for (along, up) in [([-1.0, 0.0], [0.0, -1.0]), ([1.0, 0.0], [0.0, -1.0])] {
            let q = frame_quad([0.0, 0.0, 100.0, 10.0], along, up, 100.0, 10.0);
            let bbox =
                q.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |r, p| [r[0].min(p[0]), r[1].min(p[1]), r[2].max(p[0]), r[3].max(p[1])]);
            assert_eq!(bbox, [0.0, 0.0, 100.0, 10.0], "{q:?}");
        }
        // Degenerate input keeps the bounding box.
        assert_eq!(frame_quad([1.0, 2.0, 3.0, 4.0], [f64::NAN, 0.0], [0.0, 1.0], 2.0, 2.0), rect_quad([1.0, 2.0, 3.0, 4.0]));
    }

    #[test]
    fn hit_tests_and_edges_follow_the_turned_box() {
        // A box reading upwards on screen: baseline from (100, 300) to (100, 100), up to the left.
        let q = Quad([Pos2::new(100.0, 300.0), Pos2::new(100.0, 100.0), Pos2::new(80.0, 100.0), Pos2::new(80.0, 300.0)]);
        assert!(q.contains(Pos2::new(90.0, 200.0)));
        assert!(!q.contains(Pos2::new(110.0, 200.0)), "the bounding box's outside stays outside");
        assert_eq!(q.edge_at(Pos2::new(90.0, 302.0), 6.0), Some(Edge::Start));
        assert_eq!(q.edge_at(Pos2::new(90.0, 99.0), 6.0), Some(Edge::End));
        assert_eq!(q.edge_at(Pos2::new(90.0, 200.0), 6.0), None);
        assert_eq!(q.resize_cursor(), egui::CursorIcon::ResizeVertical);
        // Moving the end 50 px further along the baseline (up the screen).
        let longer = q.with_edge_moved(Edge::End, 50.0, 12.0);
        assert!((longer.0[1].y - 50.0).abs() < 1e-3 && (longer.length() - 250.0).abs() < 1e-3);
        // Never shorter than the minimum.
        assert!((q.with_edge_moved(Edge::Start, 1000.0, 12.0).length() - 12.0).abs() < 1e-3);
        // The text starts at the start corner on its top (the left on screen).
        assert_eq!(q.text_origin(), Pos2::new(80.0, 300.0));
        assert!(!q.upright_on_screen());
        let r = Quad::from_rect(Rect::from_min_max(Pos2::new(10.0, 10.0), Pos2::new(50.0, 20.0)));
        assert!(r.upright_on_screen());
        assert_eq!(r.expand(2.0).bounding_rect(), Rect::from_min_max(Pos2::new(8.0, 8.0), Pos2::new(52.0, 22.0)));
        assert_eq!(r.text_origin(), Pos2::new(10.0, 10.0));
    }
}
