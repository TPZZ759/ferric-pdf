//! Smart alignment snap guides for dragging objects on a PDF page.
//!
//! Pure geometry snapping (`compute_snap` / `snap_rect`) plus crisp dashed-hairline egui painting
//! (`paint_guides`). Snaps dragged bounding boxes to page edges, page centre, page margins, and
//! sibling object edges/centres within a configurable threshold (default `5.0 pt`), bypassed while
//! `Alt` is held for free pixel placement.

use egui::{Color32, Pos2, Rect, Stroke, pos2, vec2};

/// Default magnetic snap threshold in PDF points.
pub const DEFAULT_THRESHOLD_PT: f32 = 5.0;
/// Default page margin guide inset in PDF points (0.5 in).
pub const DEFAULT_MARGIN_PT: f32 = 36.0;
/// Crisp magenta guide colour used when callers want classic layout snap guides.
pub const DEFAULT_GUIDE_COLOR: Color32 = Color32::from_rgb(0xE0, 0x24, 0x9A);

const DEDUP_EPS: f32 = 0.05;
const DASH_LEN: f32 = 5.0;
const GAP_LEN: f32 = 3.5;
const TICK_HALF_LEN: f32 = 3.5;

/// Configuration for magnetic alignment snapping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapConfig {
    /// Maximum distance (in page points) within which an edge or centre snaps.
    pub threshold: f32,
    /// Page margin inset on all four sides (in page points). `0.0` disables margin guides.
    pub margin: f32,
    pub snap_to_page_edges: bool,
    pub snap_to_page_center: bool,
    pub snap_to_margins: bool,
    pub snap_to_siblings: bool,
    /// When `true` (`Alt` key held), all snapping is bypassed cleanly.
    pub alt_held: bool,
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_THRESHOLD_PT,
            margin: DEFAULT_MARGIN_PT,
            snap_to_page_edges: true,
            snap_to_page_center: true,
            snap_to_margins: true,
            snap_to_siblings: true,
            alt_held: false,
        }
    }
}

/// Orientation of an alignment guide line in page space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapAxis {
    /// Vertical line at a constant X coordinate (snapping left / centre / right).
    Vertical,
    /// Horizontal line at a constant Y coordinate (snapping top / middle / bottom).
    Horizontal,
}

/// What page feature or object generated a snap guide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapSource {
    PageEdge,
    PageMargin,
    PageCenter,
    Sibling,
}

/// Which anchor on a rectangle participated in the snap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapAnchor {
    /// Left (X) or top (Y).
    Min,
    /// Horizontal centre (X) or vertical middle (Y).
    Center,
    /// Right (X) or bottom (Y).
    Max,
}

/// A single active alignment guide line in page coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapGuide {
    pub axis: SnapAxis,
    /// X coordinate for [`SnapAxis::Vertical`], or Y coordinate for [`SnapAxis::Horizontal`].
    pub coord: f32,
    /// Minimum perpendicular extent (Y for vertical, X for horizontal).
    pub span_start: f32,
    /// Maximum perpendicular extent (Y for vertical, X for horizontal).
    pub span_end: f32,
    pub source: SnapSource,
    pub dragged_anchor: SnapAnchor,
    pub target_anchor: SnapAnchor,
}

/// Result of snapping a dragged rectangle on a page.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapResult {
    /// Translated rectangle with exact original width and height preserved.
    pub snapped_rect: Rect,
    /// All active alignment guides at the snapped position.
    pub guides: Vec<SnapGuide>,
    /// Applied horizontal delta in page points.
    pub dx: f32,
    /// Applied vertical delta in page points.
    pub dy: f32,
}

#[derive(Clone, Copy)]
struct Target {
    coord: f32,
    span_start: f32,
    span_end: f32,
    source: SnapSource,
    anchor: SnapAnchor,
}

/// Snap `dragged` using default threshold (`5.0 pt`) and default page margins (`36.0 pt`).
pub fn snap_rect(dragged: Rect, page_rect: Rect, siblings: &[Rect], alt_held: bool) -> SnapResult {
    compute_snap(dragged, page_rect, siblings, &SnapConfig { alt_held, ..SnapConfig::default() })
}

/// Compute magnetic snap position and active alignment guides for `dragged`.
pub fn compute_snap(dragged: Rect, page_rect: Rect, siblings: &[Rect], config: &SnapConfig) -> SnapResult {
    if config.alt_held || !config.threshold.is_finite() || config.threshold <= 0.0 || !dragged.is_finite() || !page_rect.is_finite() {
        return SnapResult { snapped_rect: dragged, guides: Vec::new(), dx: 0.0, dy: 0.0 };
    }

    let mut x_targets = Vec::new();
    let mut y_targets = Vec::new();

    if config.snap_to_page_edges {
        x_targets.push(Target {
            coord: page_rect.left(),
            span_start: page_rect.top(),
            span_end: page_rect.bottom(),
            source: SnapSource::PageEdge,
            anchor: SnapAnchor::Min,
        });
        x_targets.push(Target {
            coord: page_rect.right(),
            span_start: page_rect.top(),
            span_end: page_rect.bottom(),
            source: SnapSource::PageEdge,
            anchor: SnapAnchor::Max,
        });
        y_targets.push(Target {
            coord: page_rect.top(),
            span_start: page_rect.left(),
            span_end: page_rect.right(),
            source: SnapSource::PageEdge,
            anchor: SnapAnchor::Min,
        });
        y_targets.push(Target {
            coord: page_rect.bottom(),
            span_start: page_rect.left(),
            span_end: page_rect.right(),
            source: SnapSource::PageEdge,
            anchor: SnapAnchor::Max,
        });
    }

    if config.snap_to_page_center {
        let c = page_rect.center();
        x_targets.push(Target {
            coord: c.x,
            span_start: page_rect.top(),
            span_end: page_rect.bottom(),
            source: SnapSource::PageCenter,
            anchor: SnapAnchor::Center,
        });
        y_targets.push(Target {
            coord: c.y,
            span_start: page_rect.left(),
            span_end: page_rect.right(),
            source: SnapSource::PageCenter,
            anchor: SnapAnchor::Center,
        });
    }

    if config.snap_to_margins && config.margin.is_finite() && config.margin > 0.0 {
        if page_rect.width() > 2.0 * config.margin {
            x_targets.push(Target {
                coord: page_rect.left() + config.margin,
                span_start: page_rect.top(),
                span_end: page_rect.bottom(),
                source: SnapSource::PageMargin,
                anchor: SnapAnchor::Min,
            });
            x_targets.push(Target {
                coord: page_rect.right() - config.margin,
                span_start: page_rect.top(),
                span_end: page_rect.bottom(),
                source: SnapSource::PageMargin,
                anchor: SnapAnchor::Max,
            });
        }
        if page_rect.height() > 2.0 * config.margin {
            y_targets.push(Target {
                coord: page_rect.top() + config.margin,
                span_start: page_rect.left(),
                span_end: page_rect.right(),
                source: SnapSource::PageMargin,
                anchor: SnapAnchor::Min,
            });
            y_targets.push(Target {
                coord: page_rect.bottom() - config.margin,
                span_start: page_rect.left(),
                span_end: page_rect.right(),
                source: SnapSource::PageMargin,
                anchor: SnapAnchor::Max,
            });
        }
    }

    if config.snap_to_siblings {
        for s in siblings.iter().copied().filter(|r| r.is_finite()) {
            x_targets.push(Target {
                coord: s.left(),
                span_start: s.top(),
                span_end: s.bottom(),
                source: SnapSource::Sibling,
                anchor: SnapAnchor::Min,
            });
            x_targets.push(Target {
                coord: s.center().x,
                span_start: s.top(),
                span_end: s.bottom(),
                source: SnapSource::Sibling,
                anchor: SnapAnchor::Center,
            });
            x_targets.push(Target {
                coord: s.right(),
                span_start: s.top(),
                span_end: s.bottom(),
                source: SnapSource::Sibling,
                anchor: SnapAnchor::Max,
            });

            y_targets.push(Target {
                coord: s.top(),
                span_start: s.left(),
                span_end: s.right(),
                source: SnapSource::Sibling,
                anchor: SnapAnchor::Min,
            });
            y_targets.push(Target {
                coord: s.center().y,
                span_start: s.left(),
                span_end: s.right(),
                source: SnapSource::Sibling,
                anchor: SnapAnchor::Center,
            });
            y_targets.push(Target {
                coord: s.bottom(),
                span_start: s.left(),
                span_end: s.right(),
                source: SnapSource::Sibling,
                anchor: SnapAnchor::Max,
            });
        }
    }

    let dx = best_axis_delta(
        [(dragged.left(), SnapAnchor::Min), (dragged.center().x, SnapAnchor::Center), (dragged.right(), SnapAnchor::Max)],
        &x_targets,
        config.threshold,
    );
    let dy = best_axis_delta(
        [(dragged.top(), SnapAnchor::Min), (dragged.center().y, SnapAnchor::Center), (dragged.bottom(), SnapAnchor::Max)],
        &y_targets,
        config.threshold,
    );
    let snapped_rect = dragged.translate(vec2(dx, dy));

    let mut guides = Vec::new();
    collect_axis_guides(
        SnapAxis::Vertical,
        [(snapped_rect.left(), SnapAnchor::Min), (snapped_rect.center().x, SnapAnchor::Center), (snapped_rect.right(), SnapAnchor::Max)],
        snapped_rect.top(),
        snapped_rect.bottom(),
        &x_targets,
        &mut guides,
    );
    collect_axis_guides(
        SnapAxis::Horizontal,
        [(snapped_rect.top(), SnapAnchor::Min), (snapped_rect.center().y, SnapAnchor::Center), (snapped_rect.bottom(), SnapAnchor::Max)],
        snapped_rect.left(),
        snapped_rect.right(),
        &y_targets,
        &mut guides,
    );

    SnapResult { snapped_rect, guides, dx, dy }
}

fn best_axis_delta(anchors: [(f32, SnapAnchor); 3], targets: &[Target], threshold: f32) -> f32 {
    let mut best: Option<(f32, f32)> = None;
    for (val, _) in anchors {
        for t in targets {
            let delta = t.coord - val;
            let dist = delta.abs();
            if dist <= threshold && best.is_none_or(|(bdist, _)| dist < bdist) {
                best = Some((dist, delta));
            }
        }
    }
    best.map_or(0.0, |(_, delta)| delta)
}

fn collect_axis_guides(
    axis: SnapAxis,
    anchors: [(f32, SnapAnchor); 3],
    drag_span_start: f32,
    drag_span_end: f32,
    targets: &[Target],
    out: &mut Vec<SnapGuide>,
) {
    for (val, d_anchor) in anchors {
        for t in targets {
            if (t.coord - val).abs() > DEDUP_EPS {
                continue;
            }
            let (s0, s1) = match t.source {
                SnapSource::Sibling => (drag_span_start.min(t.span_start), drag_span_end.max(t.span_end)),
                SnapSource::PageEdge | SnapSource::PageMargin | SnapSource::PageCenter => (t.span_start, t.span_end),
            };
            // Merge collinear guides on the same coordinate so duplicate lines never stack.
            if let Some(existing) = out.iter_mut().find(|g| g.axis == axis && (g.coord - t.coord).abs() <= DEDUP_EPS) {
                existing.span_start = existing.span_start.min(s0);
                existing.span_end = existing.span_end.max(s1);
                // Prefer page-level source priority over sibling if both align at the exact same line.
                if existing.source == SnapSource::Sibling && t.source != SnapSource::Sibling {
                    existing.source = t.source;
                }
            } else {
                out.push(SnapGuide {
                    axis,
                    coord: t.coord,
                    span_start: s0,
                    span_end: s1,
                    source: t.source,
                    dragged_anchor: d_anchor,
                    target_anchor: t.anchor,
                });
            }
        }
    }
}

/// Split a screen-space line segment `[a, b]` into crisp alternating dashes.
pub fn dash_segments(a: Pos2, b: Pos2, dash_len: f32, gap_len: f32) -> Vec<(Pos2, Pos2)> {
    let delta = b - a;
    let total = delta.length();
    if !total.is_finite() || total < 0.5 || dash_len <= 0.0 || gap_len < 0.0 {
        return Vec::new();
    }
    let dir = delta / total;
    let stride = (dash_len + gap_len).max(dash_len);
    let mut segs = Vec::new();
    let mut dist = 0.0;
    while dist < total {
        let end = (dist + dash_len).min(total);
        segs.push((a + dir * dist, a + dir * end));
        dist += stride;
    }
    segs
}

/// Paint alignment snap guides onto `painter` using `page_to_screen` to transform page coordinates.
///
/// Draws crisp dashed hairlines with subtle perpendicular end-cap ticks (and a centre diamond/tick
/// for page-centre guides). Works cleanly across any zoom level or page rotation.
pub fn paint_guides(painter: &egui::Painter, guides: &[SnapGuide], page_to_screen: impl Fn(Pos2) -> Pos2, accent_color: Color32) {
    if guides.is_empty() {
        return;
    }
    let hairline = Stroke::new(1.0, accent_color);
    let tick_stroke = Stroke::new(1.25, accent_color.gamma_multiply(0.9));

    for g in guides {
        let (p0, p1) = match g.axis {
            SnapAxis::Vertical => (page_to_screen(pos2(g.coord, g.span_start)), page_to_screen(pos2(g.coord, g.span_end))),
            SnapAxis::Horizontal => (page_to_screen(pos2(g.span_start, g.coord)), page_to_screen(pos2(g.span_end, g.coord))),
        };
        if !p0.is_finite() || !p1.is_finite() {
            continue;
        }
        let delta = p1 - p0;
        let len = delta.length();
        if len < 1.0 {
            continue;
        }
        let dir = delta / len;
        let perp = vec2(-dir.y, dir.x);

        // Dashed hairline along the full alignment span.
        for (s0, s1) in dash_segments(p0, p1, DASH_LEN, GAP_LEN) {
            painter.line_segment([s0, s1], hairline);
        }

        // Subtle perpendicular edge ticks at both endpoints.
        for end_pt in [p0, p1] {
            painter.line_segment([end_pt - perp * TICK_HALF_LEN, end_pt + perp * TICK_HALF_LEN], tick_stroke);
        }

        // Subtle midpoint cross-tick for page-centre guides.
        if g.source == SnapSource::PageCenter {
            let mid = p0.lerp(p1, 0.5);
            painter.line_segment([mid - perp * (TICK_HALF_LEN + 1.5), mid + perp * (TICK_HALF_LEN + 1.5)], tick_stroke);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letter_page() -> Rect {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(612.0, 792.0))
    }

    #[test]
    fn snaps_to_page_center_and_margins_within_threshold() {
        let page = letter_page();
        // Dragged box centre X is 309.0 (3 pt from page centre 306.0) and top Y is 39.0 (3 pt from 36.0 margin).
        let dragged = Rect::from_min_size(pos2(259.0, 39.0), vec2(100.0, 40.0));
        let res = snap_rect(dragged, page, &[], false);

        assert!((res.snapped_rect.center().x - 306.0).abs() < 1e-3);
        assert!((res.snapped_rect.top() - 36.0).abs() < 1e-3);
        assert_eq!(res.snapped_rect.size(), dragged.size(), "size never distorts");
        assert!(res.guides.iter().any(|g| g.axis == SnapAxis::Vertical && g.source == SnapSource::PageCenter));
        assert!(res.guides.iter().any(|g| g.axis == SnapAxis::Horizontal && g.source == SnapSource::PageMargin));
    }

    #[test]
    fn snaps_to_sibling_left_center_right_and_top_middle_bottom() {
        let page = letter_page();
        let sibling = Rect::from_min_size(pos2(120.0, 200.0), vec2(140.0, 60.0));

        // Left-to-left snap (within 4 pt) and bottom-to-top snap (within 2.5 pt).
        let dragged = Rect::from_min_size(pos2(124.0, 147.5), vec2(80.0, 50.0));
        let res = snap_rect(dragged, page, &[sibling], false);
        assert!((res.snapped_rect.left() - 120.0).abs() < 1e-3);
        assert!((res.snapped_rect.bottom() - 200.0).abs() < 1e-3);
        let v = res.guides.iter().find(|g| g.axis == SnapAxis::Vertical).expect("vertical guide");
        assert_eq!(v.source, SnapSource::Sibling);
        assert_eq!(v.dragged_anchor, SnapAnchor::Min);
        assert_eq!(v.target_anchor, SnapAnchor::Min);
        // Span unions dragged and sibling vertically.
        assert!((v.span_start - 150.0).abs() < 1e-3);
        assert!((v.span_end - 260.0).abs() < 1e-3);

        // Centre-to-centre X snap and middle-to-middle Y snap.
        let dragged_c = Rect::from_min_size(pos2(163.0, 212.0), vec2(60.0, 40.0)); // centre (193, 232) vs sibling centre (190, 230)
        let res_c = snap_rect(dragged_c, page, &[sibling], false);
        assert!((res_c.snapped_rect.center().x - 190.0).abs() < 1e-3);
        assert!((res_c.snapped_rect.center().y - 230.0).abs() < 1e-3);
    }

    #[test]
    fn alt_held_bypasses_all_snapping() {
        let page = letter_page();
        let sibling = Rect::from_min_size(pos2(120.0, 200.0), vec2(140.0, 60.0));
        let dragged = Rect::from_min_size(pos2(121.0, 201.0), vec2(80.0, 50.0));

        let res = snap_rect(dragged, page, &[sibling], true);
        assert_eq!(res.snapped_rect, dragged);
        assert!(res.guides.is_empty());
        assert_eq!(res.dx, 0.0);
        assert_eq!(res.dy, 0.0);
    }

    #[test]
    fn outside_threshold_does_not_snap() {
        let page = letter_page();
        let dragged = Rect::from_min_size(pos2(150.0, 150.0), vec2(80.0, 40.0));
        let res = snap_rect(dragged, page, &[], false);
        assert_eq!(res.snapped_rect, dragged);
        assert!(res.guides.is_empty());
    }

    #[test]
    fn collinear_sibling_guides_deduplicate_and_merge_spans() {
        let page = letter_page();
        let sib_a = Rect::from_min_size(pos2(120.0, 100.0), vec2(80.0, 30.0));
        let sib_b = Rect::from_min_size(pos2(120.0, 400.0), vec2(90.0, 40.0));
        let dragged = Rect::from_min_size(pos2(122.0, 250.0), vec2(60.0, 30.0));
        let res = snap_rect(dragged, page, &[sib_a, sib_b], false);

        let vertical: Vec<_> = res.guides.iter().filter(|g| g.axis == SnapAxis::Vertical).collect();
        assert_eq!(vertical.len(), 1, "merged into one guide");
        assert!((vertical[0].span_start - 100.0).abs() < 1e-3);
        assert!((vertical[0].span_end - 440.0).abs() < 1e-3);
    }

    #[test]
    fn dash_segments_and_paint_guides_work_for_normal_and_rotated_transforms() {
        let segs = dash_segments(pos2(0.0, 0.0), pos2(20.0, 0.0), 5.0, 5.0);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0], (pos2(0.0, 0.0), pos2(5.0, 0.0)));
        assert_eq!(segs[1], (pos2(10.0, 0.0), pos2(15.0, 0.0)));
        assert!(dash_segments(pos2(5.0, 5.0), pos2(5.0, 5.0), 5.0, 5.0).is_empty());

        let ctx = egui::Context::default();
        let guides = vec![
            SnapGuide {
                axis: SnapAxis::Vertical,
                coord: 306.0,
                span_start: 0.0,
                span_end: 792.0,
                source: SnapSource::PageCenter,
                dragged_anchor: SnapAnchor::Center,
                target_anchor: SnapAnchor::Center,
            },
            SnapGuide {
                axis: SnapAxis::Horizontal,
                coord: 36.0,
                span_start: 0.0,
                span_end: 612.0,
                source: SnapSource::PageMargin,
                dragged_anchor: SnapAnchor::Min,
                target_anchor: SnapAnchor::Min,
            },
        ];
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            // Normal scale + 90-degree rotated mapping both paint without panicking.
            paint_guides(painter, &guides, |p| pos2(p.x * 1.5, p.y * 1.5), DEFAULT_GUIDE_COLOR);
            paint_guides(painter, &guides, |p| pos2(792.0 - p.y, p.x), DEFAULT_GUIDE_COLOR);
        });
        output.drop_without_applying_deltas();
    }
}
