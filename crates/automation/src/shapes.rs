//! Edit a PDF ▸ vector shapes and the arrangement of objects: list a page's shapes, change one
//! (move, resize, turn, flip, recolour, line width, delete), align and distribute a selection,
//! and change the drawing order. Geometry is in points from the top-left of the displayed page.

use pdfcraft_engine::{Arrange, Edit, ObjectAlign, ObjectKind, ObjectTarget, PathChange, PathStyle};
use serde_json::{Value, json};

use crate::comments::{parse_color, rect_to_view};
use crate::{Args, Automation, Result, ToolError, failed};

fn bad(m: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(m.into())
}

/// `objects` rows `{kind, index}` (index from 1, as `object_list` reports) as targets.
pub(crate) fn parse_targets(a: &Args, max: usize) -> Result<Vec<ObjectTarget>> {
    let rows = a
        .get("objects")
        .and_then(Value::as_array)
        .filter(|r| !r.is_empty() && r.len() <= max)
        .ok_or_else(|| bad(format!("objects must contain 1–{max} references from object_list")))?;
    let mut targets = Vec::with_capacity(rows.len());
    for row in rows {
        let row = row.as_object().ok_or_else(|| bad("each object must contain kind and index"))?;
        if row.keys().any(|k| k != "kind" && k != "index") {
            return Err(bad("an object reference accepts only kind and index"));
        }
        let kind = match row.get("kind").and_then(Value::as_str) {
            Some("added") => ObjectKind::Added,
            Some("text") => ObjectKind::Text,
            Some("image") => ObjectKind::Image,
            Some("path") => ObjectKind::Path,
            _ => return Err(bad("object kind must be added, text, image or path (see object_list)")),
        };
        let index = row
            .get("index")
            .and_then(Value::as_u64)
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| usize::try_from(i).ok())
            .ok_or_else(|| bad("object index must be a positive integer from object_list"))?;
        targets.push(ObjectTarget { kind, index });
    }
    Ok(targets)
}

fn colour_or_none(a: &Args, key: &str) -> Result<Option<Option<[f64; 3]>>> {
    match a.opt_str(key)? {
        None => Ok(None),
        Some(s) if s.eq_ignore_ascii_case("none") => Ok(Some(None)),
        Some(s) => Ok(Some(Some(parse_color(s)?))),
    }
}

fn hex(c: [f64; 3]) -> String {
    let b = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02X}{:02X}{:02X}", b(c[0]), b(c[1]), b(c[2]))
}

impl Automation {
    pub(crate) fn shape_list(&self, a: &Args) -> Result<Value> {
        let page = self.page(a)?;
        let doc = self.doc(a)?;
        let info = doc.info.pages.get(page).ok_or_else(|| bad("the page no longer exists"))?;
        let shapes = doc.path_objects(page);
        let items = shapes
            .iter()
            .map(|s| {
                json!({
                    "shape": s.index + 1,
                    "type": if s.inline_image { "inline_image" } else { "path" },
                    "rect": rect_to_view(info, s.visible_rect.map(|v| v as f32)),
                    "fill": s.filled.then(|| s.fill.map_or("other".to_string(), hex)),
                    "stroke": s.stroked.then(|| s.stroke.map_or("other".to_string(), hex)),
                    "line_width": s.stroked.then_some(s.line_width),
                    "editable": s.editable,
                    "clips": s.clips,
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({"page": page + 1, "generation": doc.edit_generation(), "count": items.len(), "shapes": items}))
    }

    pub(crate) fn shape_edit(&mut self, a: &Args) -> Result<Value> {
        let page = self.page(a)?;
        let k = a.int("shape")?;
        let doc = self.doc(a)?;
        let shapes = doc.path_objects(page);
        if k < 1 || k as usize > shapes.len() {
            return Err(bad(format!("shape {k} is out of range: page {} has {} shapes (see shape_list)", page + 1, shapes.len())));
        }
        let index = k as usize - 1;
        let shape = shapes.get(index).ok_or_else(|| bad("shape out of range"))?;
        let info = doc.info.pages.get(page).ok_or_else(|| bad("the page no longer exists"))?;
        let user_rect = shape.visible_rect;
        let change = match a.str("action")? {
            "move" => {
                let d = a.nums::<2>("offset")?.ok_or_else(|| bad("move needs offset: [dx, dy] in displayed points (right/down)"))?;
                let o = doc.object_move_offset(page, d).map_err(failed)?;
                PathChange::Transform([1.0, 0.0, 0.0, 1.0, o[0], o[1]])
            }
            "resize" => {
                let r = a.nums::<4>("rect")?.ok_or_else(|| bad("resize needs rect: the new box in top-left-origin points"))?;
                let (u0, u1) = (info.view_to_user(r[0] as f32, r[1] as f32), info.view_to_user(r[2] as f32, r[3] as f32));
                let to = [u0[0].min(u1[0]) as f64, u0[1].min(u1[1]) as f64, u0[0].max(u1[0]) as f64, u0[1].max(u1[1]) as f64];
                PathChange::Transform(pdfcraft_engine::rect_to_rect(user_rect, to))
            }
            "rotate" => PathChange::Transform(pdfcraft_engine::rotate_about_centre(user_rect, a.opt_num("degrees")?.unwrap_or(90.0))),
            "flip_horizontal" => PathChange::Transform(pdfcraft_engine::turn_about_centre(user_rect, 0, true, false)),
            "flip_vertical" => PathChange::Transform(pdfcraft_engine::turn_about_centre(user_rect, 0, false, true)),
            "delete" => PathChange::Delete,
            "style" => {
                let style =
                    PathStyle { fill: colour_or_none(a, "fill")?, stroke: colour_or_none(a, "stroke")?, line_width: a.opt_num("line_width")? };
                if style == PathStyle::default() {
                    return Err(bad("style needs fill, stroke (#RRGGBB, a colour name, or none) and/or line_width"));
                }
                PathChange::Style(style)
            }
            other => return Err(bad(format!("unknown action {other:?}"))),
        };
        self.apply(a, Edit::EditPageShape { page, index, change })
    }

    pub(crate) fn object_align(&mut self, a: &Args) -> Result<Value> {
        let page = self.page(a)?;
        let targets = parse_targets(a, 1000)?;
        let mode = match a.str("align")? {
            "left" => ObjectAlign::Left,
            "center" | "centre" => ObjectAlign::CenterHorizontal,
            "right" => ObjectAlign::Right,
            "top" => ObjectAlign::Top,
            "middle" => ObjectAlign::CenterVertical,
            "bottom" => ObjectAlign::Bottom,
            "distribute_horizontal" => ObjectAlign::DistributeHorizontal,
            "distribute_vertical" => ObjectAlign::DistributeVertical,
            other => {
                return Err(bad(format!(
                    "unknown align {other:?}: left, center, right, top, middle, bottom, distribute_horizontal or distribute_vertical"
                )));
            }
        };
        let doc = self.doc(a)?;
        if let Some(g) = a.get("generation") {
            let g = g.as_u64().ok_or_else(|| bad("generation must be a non-negative integer from object_list"))?;
            if g != doc.edit_generation() {
                return Err(failed("the document changed; call object_list again before aligning"));
            }
        }
        let moves = doc.align_moves(page, &targets, mode).map_err(failed)?;
        let count = moves.len();
        let mut result = self.apply(a, Edit::MoveObjectsEach { page, moves, distribute: mode.is_distribute() })?;
        result["moved"] = json!(count);
        Ok(result)
    }

    pub(crate) fn object_arrange(&mut self, a: &Args) -> Result<Value> {
        let page = self.page(a)?;
        let objects = parse_targets(a, 1000)?;
        let how = match a.str("order")? {
            "front" => Arrange::Front,
            "forward" => Arrange::Forward,
            "backward" => Arrange::Backward,
            "back" => Arrange::Back,
            other => return Err(bad(format!("unknown order {other:?}: front, forward, backward or back"))),
        };
        let doc = self.doc(a)?;
        if let Some(g) = a.get("generation") {
            let g = g.as_u64().ok_or_else(|| bad("generation must be a non-negative integer from object_list"))?;
            if g != doc.edit_generation() {
                return Err(failed("the document changed; call object_list again before arranging"));
            }
        }
        self.apply(a, Edit::ArrangeObjects { page, objects, how })
    }
}
