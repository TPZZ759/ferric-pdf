//! Automation / MCP tools for Handwriting Studio & Zero-Metadata Clean Polish:
//! - `handwriting_extract`: offline hybrid PP-OCRv6 + TrOCR handwriting extraction + ink/vector export.
//! - `handwriting_analyze_style`: measure pen colour, stroke width, slant, blur, rules & matched face.
//! - `handwriting_edit`: style-matched in-place handwriting editing (match writer / preset / typed).
//! - `handwriting_ink_op`: lift/move/resize/rotate/recolor/weight/erase/vectorize/freehand pen.
//! - `doc_polish`: zero-metadata deep sanitize + optional uniform clean flatten + byte-level audit.

use std::sync::Arc;

use pdfcraft_engine::handwriting::{HandwritingEditMode, HandwritingExtractSettings, encode_ink_layer_png, export_vector_ink_pdf};
use pdfcraft_engine::polish::{PolishOptions, PolishSettings, polish_pdf_bytes};
use pdfcraft_engine::{Edit, FreehandStroke, InkOp, InkSelection};
use serde_json::{Value, json};

use crate::comments::parse_color;
use crate::{Args, Automation, Result, ToolError, failed, write_atomic};

fn view_rect_to_user_box(info: &pdfcraft_render::PageInfo, r: [f64; 4]) -> [f64; 4] {
    let a = info.view_to_user(r[0] as f32, r[1] as f32);
    let b = info.view_to_user(r[2] as f32, r[3] as f32);
    [f64::from(a[0].min(b[0])), f64::from(a[1].min(b[1])), f64::from(a[0].max(b[0])), f64::from(a[1].max(b[1]))]
}

fn parse_rgb_u8(color: &str) -> Result<[u8; 3]> {
    let rgb = parse_color(color)?;
    Ok([
        (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    ])
}

fn rgb_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

fn parse_selection(a: &Args, info: &pdfcraft_render::PageInfo) -> Result<InkSelection> {
    if let Some(val) = a.get("rect") {
        let arr = val.as_array().ok_or_else(|| ToolError::InvalidArgs("rect must be [x0, y0, x1, y1]".into()))?;
        let nums: Vec<f64> = arr.iter().filter_map(Value::as_f64).collect();
        let r = <[f64; 4]>::try_from(nums).map_err(|_| ToolError::InvalidArgs("rect must be 4 numbers".into()))?;
        return Ok(InkSelection::Rect(view_rect_to_user_box(info, r)));
    }
    if let Some(val) = a.get("lasso") {
        let arr = val.as_array().ok_or_else(|| ToolError::InvalidArgs("lasso must be [[x, y], ...]".into()))?;
        let mut pts = Vec::with_capacity(arr.len());
        for p in arr {
            let pair = p.as_array().ok_or_else(|| ToolError::InvalidArgs("lasso points must be [x, y]".into()))?;
            let (Some(x), Some(y)) = (pair.first().and_then(Value::as_f64), pair.get(1).and_then(Value::as_f64)) else {
                return Err(ToolError::InvalidArgs("lasso points must be [x, y] numbers".into()));
            };
            let [ux, uy] = info.view_to_user(x as f32, y as f32);
            pts.push([f64::from(ux), f64::from(uy)]);
        }
        return Ok(InkSelection::Lasso(pts));
    }
    if let Some(val) = a.get("brush_points") {
        let arr = val.as_array().ok_or_else(|| ToolError::InvalidArgs("brush_points must be [[x, y], ...]".into()))?;
        let mut pts = Vec::with_capacity(arr.len());
        for p in arr {
            let pair = p.as_array().ok_or_else(|| ToolError::InvalidArgs("brush points must be [x, y]".into()))?;
            let (Some(x), Some(y)) = (pair.first().and_then(Value::as_f64), pair.get(1).and_then(Value::as_f64)) else {
                return Err(ToolError::InvalidArgs("brush points must be [x, y] numbers".into()));
            };
            let [ux, uy] = info.view_to_user(x as f32, y as f32);
            pts.push([f64::from(ux), f64::from(uy)]);
        }
        let radius_pt = a.opt_num("brush_radius")?.unwrap_or(8.0);
        return Ok(InkSelection::BrushStroke { points: pts, radius_pt });
    }
    Err(ToolError::InvalidArgs("pass one of rect, lasso, or brush_points".into()))
}

impl Automation {
    pub(crate) fn handwriting_extract(&mut self, a: &Args) -> Result<Value> {
        let doc = self.doc(a)?;
        let id = doc.id;
        let pages: Vec<usize> = match a.opt_ints("pages")? {
            Some(_) => self.pages(a, "pages")?,
            None => Vec::new(),
        };
        let mut settings = HandwritingExtractSettings::default();
        if let Some(dpi) = a.opt_num("dpi")? {
            settings.dpi = dpi as f32;
        }
        if let Some(v) = a.opt_bool("suppress_rules")? {
            settings.options.suppress_rules = v;
        }
        if let Some(v) = a.opt_bool("enhance_chromatic_ink")? {
            settings.options.enhance_chromatic_ink = v;
        }
        if let Some(v) = a.opt_bool("use_trocr_fusion")? {
            settings.options.use_trocr_fusion = v;
        }
        if let Some(v) = a.opt_bool("force_all_handwritten")? {
            settings.options.force_all_handwritten = v;
        }
        if let Some(v) = a.opt_bool("apply_searchable_layer")? {
            settings.apply_searchable_layer = v;
        }
        let out_ink_png = a.opt_str("out_ink_png")?.map(str::to_owned);
        let out_vector_pdf = a.opt_str("out_vector_pdf")?.map(str::to_owned);
        if out_ink_png.is_some() {
            settings.options.extract_ink_layer = true;
        }
        if out_vector_pdf.is_some() {
            settings.options.vectorize_ink = true;
        }

        let extracted = self.session.extract_handwriting(id, &pages, settings).map_err(failed)?;
        let mut saved_ink_pngs = Vec::new();
        if let Some(ref base) = out_ink_png {
            for (idx, ep) in extracted.iter().enumerate() {
                if let Some(ref layer) = ep.ink_layer {
                    let png = encode_ink_layer_png(layer).map_err(failed)?;
                    let path_str = if extracted.len() == 1 {
                        base.clone()
                    } else {
                        let stem = base.trim_end_matches(".png");
                        format!("{stem}_p{}.png", idx + 1)
                    };
                    let target = self.resolve(&path_str, true)?;
                    write_atomic(&target, &png)?;
                    saved_ink_pngs.push(target.display().to_string());
                }
            }
        }
        let mut saved_vector_pdf = None;
        if let Some(ref vpath) = out_vector_pdf {
            let pdf_bytes = export_vector_ink_pdf(&extracted).map_err(failed)?;
            let target = self.resolve(vpath, true)?;
            write_atomic(&target, &pdf_bytes)?;
            saved_vector_pdf = Some(target.display().to_string());
        }

        let page_json: Vec<Value> = extracted
            .iter()
            .map(|ep| {
                let scale = ep.px_width as f32 / ep.width_pt.max(1e-3);
                let lines: Vec<Value> = ep
                    .lines
                    .iter()
                    .map(|hl| {
                        let bbox = hl.line.words.iter().fold([f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY], |b, w| {
                            [b[0].min(w.rect[0]), b[1].min(w.rect[1]), b[2].max(w.rect[2]), b[3].max(w.rect[3])]
                        });
                        let rect_pt = if bbox.iter().all(|v| v.is_finite()) && scale > 0.0 {
                            bbox.map(|v| (f64::from(v / scale) * 100.0).round() / 100.0)
                        } else {
                            [0.0; 4]
                        };
                        json!({
                            "text": hl.line.text(),
                            "script_kind": hl.style.kind.as_str(),
                            "handwriting_score": (hl.style.handwriting_score * 100.0).round() / 100.0,
                            "ink_hex": rgb_hex(hl.style.ink_rgb),
                            "slant_deg": (hl.style.slant_deg * 10.0).round() / 10.0,
                            "stroke_width_px": (hl.style.stroke_width_px * 10.0).round() / 10.0,
                            "rect": rect_pt,
                            "ppocr_text": hl.ppocr_text,
                            "trocr_text": hl.trocr_text,
                        })
                    })
                    .collect();
                json!({
                    "page": ep.page + 1,
                    "mean_confidence": (ep.mean_confidence * 1000.0).round() / 1000.0,
                    "handwritten_lines": ep.handwritten_lines,
                    "printed_lines": ep.printed_lines,
                    "trocr_used": ep.trocr_used,
                    "rules_suppressed": ep.rules_suppressed,
                    "text": ep.plain_text(),
                    "markdown": ep.markdown(),
                    "lines": lines,
                    "error": ep.error,
                })
            })
            .collect();

        let full_text = extracted.iter().map(|e| e.plain_text()).collect::<Vec<_>>().join("\n\n");
        let full_markdown = extracted.iter().map(|e| e.markdown()).collect::<Vec<_>>().join("\n\n---\n\n");
        Ok(json!({
            "pages_processed": extracted.len(),
            "text": full_text,
            "markdown": full_markdown,
            "ink_pngs": saved_ink_pngs,
            "vector_pdf": saved_vector_pdf,
            "pages": page_json,
        }))
    }

    pub(crate) fn handwriting_analyze_style(&self, a: &Args) -> Result<Value> {
        let page = self.page(a)?;
        let doc = self.doc(a)?;
        let id = doc.id;
        let info = doc.info.pages.get(page).ok_or_else(|| failed("no such page"))?;
        let rect_arr = a.get("rect").and_then(Value::as_array).ok_or_else(|| ToolError::InvalidArgs("rect must be [x0, y0, x1, y1]".into()))?;
        let nums: Vec<f64> = rect_arr.iter().filter_map(Value::as_f64).collect();
        let r = <[f64; 4]>::try_from(nums).map_err(|_| ToolError::InvalidArgs("rect must be 4 numbers".into()))?;
        let user_box = view_rect_to_user_box(info, r);
        let style = self.session.analyze_handwriting(id, page, user_box).map_err(failed)?;
        Ok(json!({
            "page": page + 1,
            "ink_rgb": style.ink_rgb,
            "ink_hex": rgb_hex(style.ink_rgb),
            "paper_rgb": style.paper_rgb,
            "paper_hex": rgb_hex(style.paper_rgb),
            "stroke_px": (style.stroke_px * 100.0).round() / 100.0,
            "slant_deg": (style.slant_deg * 10.0).round() / 10.0,
            "cap_height_px": (style.cap_height_px * 10.0).round() / 10.0,
            "x_height_px": (style.x_height_px * 10.0).round() / 10.0,
            "blur_sigma": (style.blur_sigma * 100.0).round() / 100.0,
            "matched_face": style.matched_face,
            "rules_detected": style.rules_detected,
        }))
    }

    pub(crate) fn handwriting_edit(&mut self, a: &Args) -> Result<Value> {
        let page = self.page(a)?;
        let info = self.doc(a)?.info.pages.get(page).cloned().ok_or_else(|| failed("no such page"))?;
        let rect_arr = a.get("rect").and_then(Value::as_array).ok_or_else(|| ToolError::InvalidArgs("rect must be [x0, y0, x1, y1]".into()))?;
        let nums: Vec<f64> = rect_arr.iter().filter_map(Value::as_f64).collect();
        let r = <[f64; 4]>::try_from(nums).map_err(|_| ToolError::InvalidArgs("rect must be 4 numbers".into()))?;
        let user_box = view_rect_to_user_box(&info, r);
        let text = a.str("text")?.to_string();
        let mode = match a.opt_str("mode")?.unwrap_or("match_writer") {
            "match_writer" => HandwritingEditMode::MatchWriter,
            "preset" => {
                let face = a.opt_str("style")?.unwrap_or("Caveat").to_string();
                HandwritingEditMode::StylePreset(face)
            }
            "typed" => HandwritingEditMode::ConvertToTyped { family: a.opt_str("style")?.map(str::to_owned) },
            other => return Err(ToolError::InvalidArgs(format!("unknown mode {other:?} (match_writer, preset, typed)"))),
        };
        let mut out = self.apply(a, Edit::EditHandwriting { page, rect: user_box, text, mode })?;
        out["page"] = json!(page + 1);
        Ok(out)
    }

    pub(crate) fn handwriting_ink_op(&mut self, a: &Args) -> Result<Value> {
        let page = self.page(a)?;
        let info = self.doc(a)?.info.pages.get(page).cloned().ok_or_else(|| failed("no such page"))?;
        let kind = a.str("op")?;
        let op = match kind {
            "erase" => InkOp::Erase { selection: parse_selection(a, &info)? },
            "recolor" => {
                let selection = parse_selection(a, &info)?;
                let target_rgb = parse_rgb_u8(a.str("color")?)?;
                InkOp::Recolor { selection, target_rgb }
            }
            "transform" | "move" => {
                let selection = parse_selection(a, &info)?;
                let offset_view = a
                    .get("offset")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        let v: Vec<f64> = arr.iter().filter_map(Value::as_f64).collect();
                        <[f64; 2]>::try_from(v).unwrap_or([0.0, 0.0])
                    })
                    .unwrap_or([0.0, 0.0]);
                // Convert view delta (y down) to user-space delta via two points.
                let o0 = info.view_to_user(0.0, 0.0);
                let o1 = info.view_to_user(offset_view[0] as f32, offset_view[1] as f32);
                let offset_pt = [f64::from(o1[0] - o0[0]), f64::from(o1[1] - o0[1])];
                let scale = a
                    .get("scale")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        let v: Vec<f64> = arr.iter().filter_map(Value::as_f64).collect();
                        <[f64; 2]>::try_from(v).unwrap_or([1.0, 1.0])
                    })
                    .unwrap_or([1.0, 1.0]);
                let rotate_deg = a.opt_num("rotate_deg")?.unwrap_or(0.0);
                let duplicate = a.opt_bool("duplicate")?.unwrap_or(false);
                InkOp::Transform { selection, offset_pt, scale, rotate_deg, duplicate }
            }
            "weight_clean" => {
                let selection = parse_selection(a, &info)?;
                let delta_px = a.opt_num("delta_px")?.unwrap_or(0.0) as f32;
                let sharpen = a.opt_num("sharpen")?.unwrap_or(0.0) as f32;
                let clean_smudges = a.opt_bool("clean_smudges")?.unwrap_or(true);
                InkOp::WeightAndClean { selection, delta_px, sharpen, clean_smudges }
            }
            "vectorize" => {
                let selection = parse_selection(a, &info)?;
                let color_override = match a.opt_str("color")? {
                    Some(c) => Some(parse_rgb_u8(c)?),
                    None => None,
                };
                InkOp::Vectorize { selection, color_override }
            }
            "freehand_pen" => {
                let raw_strokes = a
                    .get("strokes")
                    .and_then(Value::as_array)
                    .ok_or_else(|| ToolError::InvalidArgs("freehand_pen requires strokes: [[[x, y, pressure?], ...]]".into()))?;
                let mut strokes = Vec::with_capacity(raw_strokes.len());
                for st in raw_strokes {
                    let arr = st.as_array().ok_or_else(|| ToolError::InvalidArgs("each stroke must be an array of points".into()))?;
                    let mut pts = Vec::with_capacity(arr.len());
                    for p in arr {
                        let pa = p.as_array().ok_or_else(|| ToolError::InvalidArgs("stroke points must be [x, y] or [x, y, pressure]".into()))?;
                        let (Some(x), Some(y)) = (pa.first().and_then(Value::as_f64), pa.get(1).and_then(Value::as_f64)) else {
                            return Err(ToolError::InvalidArgs("invalid stroke point".into()));
                        };
                        let pressure = pa.get(2).and_then(Value::as_f64).unwrap_or(1.0);
                        let [ux, uy] = info.view_to_user(x as f32, y as f32);
                        pts.push([f64::from(ux), f64::from(uy), pressure]);
                    }
                    strokes.push(FreehandStroke { points: pts });
                }
                let width_pt = a.opt_num("width_pt")?.unwrap_or(1.8);
                let color = match a.opt_str("color")? {
                    Some(c) => Some(parse_rgb_u8(c)?),
                    None => None,
                };
                let bake_into_scan = a.opt_bool("bake_into_scan")?.unwrap_or(true);
                InkOp::FreehandPen { strokes, width_pt, color, bake_into_scan }
            }
            other => {
                return Err(ToolError::InvalidArgs(format!(
                    "unknown op {other:?} (erase, recolor, transform, move, weight_clean, vectorize, freehand_pen)"
                )));
            }
        };
        let mut out = self.apply(a, Edit::HandwritingInkOp { page, op })?;
        out["page"] = json!(page + 1);
        out["op"] = json!(kind);
        Ok(out)
    }

    pub(crate) fn doc_polish(&mut self, a: &Args) -> Result<Value> {
        let mut options = if a.opt_bool("maximum")?.unwrap_or(false) { PolishOptions::maximum() } else { PolishOptions::default() };
        if let Some(v) = a.opt_bool("keep_searchable_text")? {
            options.keep_searchable_text = v;
        }
        if let Some(v) = a.opt_bool("strip_bookmarks")? {
            options.strip_bookmarks = v;
        }
        if let Some(v) = a.opt_bool("flatten_annotations_and_forms")? {
            options.flatten_annotations_and_forms = v;
        }
        if let Some(v) = a.opt_bool("strip_image_metadata")? {
            options.strip_image_metadata = v;
        }
        let uniform_flatten_dpi = a.opt_num("uniform_flatten_dpi")?.map(|v| v as f32);
        let settings = PolishSettings { options, uniform_flatten_dpi, flatten_jpeg_quality: 92 };

        let outcome = if let Some(in_path) = a.opt_str("path")? {
            let resolved = self.resolve(in_path, false)?;
            let raw = std::fs::read(&resolved).map_err(|e| failed(format!("{in_path}: {e}")))?;
            polish_pdf_bytes(Arc::new(raw), a.opt_str("password")?, &settings).map_err(failed)?
        } else {
            let id = self.doc(a)?.id;
            self.session.polish_bytes(id, &settings).map_err(failed)?
        };

        let out_path = a.str("out")?;
        let target = self.resolve(out_path, true)?;
        write_atomic(&target, &outcome.bytes)?;

        Ok(json!({
            "saved": target.display().to_string(),
            "bytes": outcome.bytes.len(),
            "report": {
                "info_entries_removed": outcome.report.info_entries_removed,
                "xmp_streams_removed": outcome.report.xmp_streams_removed,
                "private_data_removed": outcome.report.private_data_removed,
                "thumbnails_removed": outcome.report.thumbnails_removed,
                "editor_markers_removed": outcome.report.editor_markers_removed,
                "resources_normalized": outcome.report.resources_normalized,
                "pages_consolidated": outcome.report.pages_consolidated,
                "image_metadata_segments_removed": outcome.report.image_metadata_segments_removed,
                "hidden_items_removed": outcome.report.hidden_items_removed,
            },
            "audit": {
                "passed": outcome.audit.passed,
                "pages": outcome.audit.pages,
                "output_bytes": outcome.audit.output_bytes,
                "eof_count": outcome.audit.eof_count,
                "info_keys": outcome.audit.info_keys,
                "xmp_streams": outcome.audit.xmp_streams,
                "piece_info_count": outcome.audit.piece_info_count,
                "thumbnails_remaining": outcome.audit.thumbnails_remaining,
                "editor_markers": outcome.audit.editor_markers,
                "image_metadata_segments": outcome.audit.image_metadata_segments,
                "multi_stream_pages": outcome.audit.multi_stream_pages,
                "annotations_remaining": outcome.audit.annotations_remaining,
                "form_fields_remaining": outcome.audit.form_fields_remaining,
                "attachments_remaining": outcome.audit.attachments_remaining,
                "javascript_remaining": outcome.audit.javascript_remaining,
            }
        }))
    }
}
