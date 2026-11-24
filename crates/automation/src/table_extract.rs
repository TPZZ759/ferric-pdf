//! Deterministic offline structured table extraction from native and OCR'd PDF pages.
//!
//! Uses `pdfcraft_render::PageText` glyph/word bounding boxes (in top-left-origin page view space)
//! plus vector ruling lines from `pdfcraft_engine::Document::path_objects` when available.
//! Clusters words into visual rows by Y-coordinate tolerance, segments cell fragments by
//! column-gap and vertical rules, detects collision-free column X-bands, and formats structured
//! tables as JSON, RFC 4180 CSV, or GitHub-Flavored Markdown — zero external LLM required.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::sync::Arc;

use pdfcraft_engine::{Document, Session};
use pdfcraft_render::{PageInfo, PageRenderer, PageText, RenderConfig, RenderRequest, RequestKind};
use serde_json::{Value, json};

use crate::{Args, Automation, Result, ToolError, failed};

/// Output format for [`table_extract`](Automation::table_extract) and `pdfcraft-cli extract-tables`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableFormat {
    #[default]
    Json,
    Csv,
    Markdown,
}

impl TableFormat {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "json" => Some(Self::Json),
            "csv" => Some(Self::Csv),
            "markdown" | "md" => Some(Self::Markdown),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Csv => "csv",
            Self::Markdown => "markdown",
        }
    }
}

/// Tuning parameters for deterministic table extraction.
#[derive(Clone, Debug)]
pub struct TableExtractOptions {
    /// Minimum rows required for a region to be emitted as a table (default: 2).
    pub min_rows: usize,
    /// Minimum columns required for a region to be emitted as a table (default: 2).
    pub min_cols: usize,
    /// Optional Y-center clustering tolerance in points (default: adaptive from median word height).
    pub row_tolerance: Option<f32>,
    /// Optional minimum horizontal gap in points separating adjacent columns (default: adaptive).
    pub col_gap: Option<f32>,
    /// Optional clip rectangle `[x0, y0, x1, y1]` in top-left-origin view points.
    pub region: Option<[f32; 4]>,
}

impl Default for TableExtractOptions {
    fn default() -> Self {
        Self { min_rows: 2, min_cols: 2, row_tolerance: None, col_gap: None, region: None }
    }
}

/// A horizontal or vertical ruling line in page view space (points, origin top-left).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RulingLine {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

/// One extracted table on a PDF page.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtractedTable {
    /// 1-based page number.
    pub page: usize,
    /// 1-based table index within the page.
    pub index: usize,
    /// Bounding box `[x0, y0, x1, y1]` in points (origin top-left).
    pub bbox: [f64; 4],
    pub columns: usize,
    /// First row as header labels (empty if `rows` is empty).
    pub headers: Vec<String>,
    /// Rectangular 2D grid (`rows.len() × columns`).
    pub rows: Vec<Vec<String>>,
    /// Whether vector ruling lines contributed to column/row detection.
    pub has_ruling_lines: bool,
}

impl ExtractedTable {
    pub fn to_json(&self) -> Value {
        json!({
            "page": self.page,
            "index": self.index,
            "bbox": self.bbox,
            "rows_count": self.rows.len(),
            "cols_count": self.columns,
            "has_ruling_lines": self.has_ruling_lines,
            "headers": self.headers,
            "rows": self.rows,
        })
    }

    /// Format this table as RFC 4180 CSV (LF line endings).
    pub fn to_csv(&self) -> String {
        let mut out = String::new();
        for row in &self.rows {
            for (ci, cell) in row.iter().enumerate() {
                if ci > 0 {
                    out.push(',');
                }
                write_csv_field(&mut out, cell);
            }
            out.push('\n');
        }
        out
    }

    /// Format this table as a GitHub-Flavored Markdown table.
    pub fn to_markdown(&self) -> String {
        if self.rows.is_empty() || self.columns == 0 {
            return String::new();
        }
        let mut out = String::new();
        let format_row = |out: &mut String, row: &[String]| {
            out.push('|');
            for ci in 0..self.columns {
                let cell = row.get(ci).map(String::as_str).unwrap_or("");
                let escaped = escape_md_cell(cell);
                out.push(' ');
                out.push_str(&escaped);
                out.push_str(" |");
            }
            out.push('\n');
        };
        if let Some(first) = self.rows.first() {
            format_row(&mut out, first);
            out.push('|');
            for _ in 0..self.columns {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
        for row in self.rows.iter().skip(1) {
            format_row(&mut out, row);
        }
        out
    }
}

/// Aggregated result across all requested pages of a PDF.
#[derive(Clone, Debug, PartialEq)]
pub struct TableExtractResult {
    /// 1-based page numbers scanned.
    pub pages_scanned: Vec<usize>,
    pub tables: Vec<ExtractedTable>,
}

impl TableExtractResult {
    pub fn to_json(&self) -> Value {
        json!({
            "pages_scanned": self.pages_scanned,
            "table_count": self.tables.len(),
            "tables": self.tables.iter().map(ExtractedTable::to_json).collect::<Vec<_>>(),
        })
    }

    pub fn to_csv(&self) -> String {
        if self.tables.is_empty() {
            return String::new();
        }
        if self.tables.len() == 1 {
            return self.tables[0].to_csv();
        }
        let mut out = String::new();
        for (i, table) in self.tables.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&format!("# Page {}, Table {}\n", table.page, table.index));
            out.push_str(&table.to_csv());
        }
        out
    }

    pub fn to_markdown(&self) -> String {
        if self.tables.is_empty() {
            return String::new();
        }
        if self.tables.len() == 1 {
            return self.tables[0].to_markdown();
        }
        let mut out = String::new();
        for (i, table) in self.tables.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&format!("### Page {} — Table {}\n\n", table.page, table.index));
            out.push_str(&table.to_markdown());
        }
        out
    }
}

fn write_csv_field(out: &mut String, field: &str) {
    let needs_quotes = field.contains(',') || field.contains('"') || field.contains('\n') || field.contains('\r');
    if !needs_quotes {
        out.push_str(field);
        return;
    }
    out.push('"');
    for ch in field.chars() {
        if ch == '"' {
            out.push_str("\"\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
}

fn escape_md_cell(cell: &str) -> String {
    cell.replace('|', "\\|").replace('\r', "").replace('\n', "<br>")
}

fn round2(v: f32) -> f64 {
    (f64::from(v) * 100.0).round() / 100.0
}

/// Extract horizontal and vertical ruling lines from a `Document` page's vector path objects.
pub fn extract_ruling_lines_from_doc(doc: &Document, page: usize) -> (Vec<RulingLine>, Vec<RulingLine>) {
    let Some(info) = doc.info.pages.get(page) else {
        return (Vec::new(), Vec::new());
    };
    let mut horiz = Vec::new();
    let mut vert = Vec::new();
    for shape in doc.path_objects(page) {
        if shape.inline_image || (!shape.stroked && !shape.filled) {
            continue;
        }
        let r = user_rect_to_view(info, shape.visible_rect);
        let w = r[2] - r[0];
        let h = r[3] - r[1];
        if !w.is_finite() || !h.is_finite() {
            continue;
        }
        if h <= 4.0 && w >= 24.0 {
            let y = (r[1] + r[3]) * 0.5;
            horiz.push(RulingLine { x0: r[0], y0: y, x1: r[2], y1: y });
        } else if w <= 4.0 && h >= 14.0 {
            let x = (r[0] + r[2]) * 0.5;
            vert.push(RulingLine { x0: x, y0: r[1], x1: x, y1: r[3] });
        } else if shape.stroked && !shape.filled && w >= 24.0 && h >= 10.0 {
            // A stroked cell/table border rectangle provides both horizontal and vertical edges.
            horiz.push(RulingLine { x0: r[0], y0: r[1], x1: r[2], y1: r[1] });
            horiz.push(RulingLine { x0: r[0], y0: r[3], x1: r[2], y1: r[3] });
            vert.push(RulingLine { x0: r[0], y0: r[1], x1: r[0], y1: r[3] });
            vert.push(RulingLine { x0: r[2], y0: r[1], x1: r[2], y1: r[3] });
        }
    }
    (horiz, vert)
}

fn user_rect_to_view(info: &PageInfo, rect: [f64; 4]) -> [f32; 4] {
    let a = info.user_to_view(rect[0] as f32, rect[1] as f32);
    let b = info.user_to_view(rect[2] as f32, rect[3] as f32);
    [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
}

#[derive(Clone, Debug)]
struct WordBox {
    text: String,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl WordBox {
    fn y_center(&self) -> f32 {
        (self.y0 + self.y1) * 0.5
    }

    fn height(&self) -> f32 {
        (self.y1 - self.y0).max(1.0)
    }
}

#[derive(Clone, Debug)]
struct CellFragment {
    text: String,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

#[derive(Clone, Debug)]
struct VisualRow {
    y0: f32,
    y1: f32,
    fragments: Vec<CellFragment>,
}

/// Assemble horizontal word boxes from `PageText` glyphs (optionally clipped to `region`).
fn assemble_words(page_text: &PageText, region: Option<[f32; 4]>) -> Vec<WordBox> {
    let mut words: Vec<WordBox> = Vec::new();
    let mut current: Option<(u32, WordBox)> = None;

    for (i, glyph) in page_text.glyphs.iter().enumerate() {
        let trimmed = glyph.text.trim();
        if trimmed.is_empty() {
            if let Some((_, w)) = current.take() {
                words.push(w);
            }
            continue;
        }
        // Skip strongly vertical/rotated text (e.g. margin stamps or diagonal watermarks).
        if glyph.direction[1].abs() > 0.35 {
            continue;
        }
        let r = glyph.rect;
        if !r.iter().all(|v| v.is_finite()) || r[2] <= r[0] || r[3] <= r[1] {
            continue;
        }
        if let Some(clip) = region {
            let cx = (r[0] + r[2]) * 0.5;
            let cy = (r[1] + r[3]) * 0.5;
            if cx < clip[0] || cx > clip[2] || cy < clip[1] || cy > clip[3] {
                continue;
            }
        }
        let line_id = page_text.line_of.get(i).copied().unwrap_or(0);
        let space_before = page_text.space_before.get(i).copied().unwrap_or(false);
        let join = match &current {
            Some((prev_line, prev)) if *prev_line == line_id && !space_before => {
                let h = prev.height().max(r[3] - r[1]);
                let gap = r[0] - prev.x1;
                let same_y = (prev.y_center() - (r[1] + r[3]) * 0.5).abs() <= h * 0.5;
                same_y && gap >= -h * 0.4 && gap <= h * 0.45
            }
            _ => false,
        };
        if join {
            if let Some((_, w)) = current.as_mut() {
                w.text.push_str(&glyph.text);
                w.x0 = w.x0.min(r[0]);
                w.y0 = w.y0.min(r[1]);
                w.x1 = w.x1.max(r[2]);
                w.y1 = w.y1.max(r[3]);
            }
        } else {
            if let Some((_, w)) = current.take() {
                words.push(w);
            }
            current = Some((line_id, WordBox { text: glyph.text.clone(), x0: r[0], y0: r[1], x1: r[2], y1: r[3] }));
        }
    }
    if let Some((_, w)) = current {
        words.push(w);
    }
    for w in &mut words {
        w.text = w.text.trim().to_owned();
    }
    words.retain(|w| !w.text.is_empty());
    words
}

fn median_f32(values: &mut [f32]) -> f32 {
    if values.is_empty() {
        return 10.0;
    }
    values.sort_by(f32::total_cmp);
    values[values.len() / 2]
}

/// True if a vertical ruling line crosses between `x_left` and `x_right` within the row's vertical band.
fn has_vertical_rule_between(vert_rules: &[RulingLine], x_left: f32, x_right: f32, y0: f32, y1: f32) -> bool {
    let row_h = (y1 - y0).max(1.0);
    vert_rules.iter().any(|rule| {
        let rx = (rule.x0 + rule.x1) * 0.5;
        if rx < x_left - 1.0 || rx > x_right + 1.0 {
            return false;
        }
        let overlap = y1.min(rule.y1) - y0.max(rule.y0);
        overlap >= row_h * 0.35
    })
}

/// Group words into visual rows and segment each row into cell fragments.
fn build_visual_rows(mut words: Vec<WordBox>, vert_rules: &[RulingLine], options: &TableExtractOptions) -> (Vec<VisualRow>, f32, f32) {
    if words.is_empty() {
        return (Vec::new(), 10.0, 12.0);
    }
    let mut heights: Vec<f32> = words.iter().map(WordBox::height).collect();
    let median_h = median_f32(&mut heights).clamp(4.0, 48.0);
    let row_tol = options.row_tolerance.unwrap_or_else(|| (median_h * 0.55).clamp(3.0, 14.0));
    let col_gap = options.col_gap.unwrap_or_else(|| (median_h * 1.25).max(9.0));

    words.sort_by(|a, b| a.y_center().total_cmp(&b.y_center()).then_with(|| a.x0.total_cmp(&b.x0)));

    let mut raw_rows: Vec<(f32, f32, f32, Vec<WordBox>)> = Vec::new();
    for word in words {
        let wy = word.y_center();
        let joins = raw_rows.last().is_some_and(|(ry0, ry1, rcy, _)| {
            let y_diff = (wy - *rcy).abs();
            let overlap = ry1.min(word.y1) - ry0.max(word.y0);
            let min_h = (ry1 - ry0).min(word.height()).max(1.0);
            y_diff <= row_tol || overlap >= min_h * 0.45
        });
        if joins {
            if let Some((ry0, ry1, rcy, list)) = raw_rows.last_mut() {
                *ry0 = ry0.min(word.y0);
                *ry1 = ry1.max(word.y1);
                let n = list.len() as f32;
                *rcy = (*rcy * n + wy) / (n + 1.0);
                list.push(word);
            }
        } else {
            raw_rows.push((word.y0, word.y1, wy, vec![word]));
        }
    }

    let mut rows = Vec::with_capacity(raw_rows.len());
    for (ry0, ry1, _rcy, mut list) in raw_rows {
        list.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        let mut frags: Vec<CellFragment> = Vec::new();
        for w in list {
            let merge = frags.last().is_some_and(|prev| {
                let gap = w.x0 - prev.x1;
                gap <= col_gap && !has_vertical_rule_between(vert_rules, prev.x1, w.x0, ry0, ry1)
            });
            if merge {
                if let Some(prev) = frags.last_mut() {
                    if !prev.text.is_empty() {
                        prev.text.push(' ');
                    }
                    prev.text.push_str(&w.text);
                    prev.x0 = prev.x0.min(w.x0);
                    prev.y0 = prev.y0.min(w.y0);
                    prev.x1 = prev.x1.max(w.x1);
                    prev.y1 = prev.y1.max(w.y1);
                }
            } else {
                frags.push(CellFragment { text: w.text, x0: w.x0, y0: w.y0, x1: w.x1, y1: w.y1 });
            }
        }
        rows.push(VisualRow { y0: ry0, y1: ry1, fragments: frags });
    }
    (rows, median_h, col_gap)
}

/// Partition visual rows into contiguous table bands.
fn group_table_bands(rows: &[VisualRow], median_h: f32, min_cols: usize) -> Vec<Vec<usize>> {
    let mut bands: Vec<Vec<usize>> = Vec::new();
    let max_row_gap = (median_h * 3.2).max(28.0);
    let mut current: Vec<usize> = Vec::new();

    for (idx, row) in rows.iter().enumerate() {
        let is_multi = row.fragments.len() >= min_cols;
        if is_multi {
            if let Some(&last_idx) = current.last() {
                let gap = row.y0 - rows[last_idx].y1;
                if gap > max_row_gap {
                    bands.push(std::mem::take(&mut current));
                }
            }
            current.push(idx);
        } else if !current.is_empty() {
            // Allow a single narrow wrapped-cell continuation row if another multi-column row sits
            // immediately beneath it within normal line spacing.
            let prev = &rows[*current.last().unwrap_or(&0)];
            let next_is_multi = rows.get(idx + 1).is_some_and(|n| n.fragments.len() >= min_cols && (n.y0 - row.y1) <= max_row_gap * 0.75);
            let tight_below_prev = (row.y0 - prev.y1) <= (median_h * 1.6).max(16.0);
            let single_narrow = row.fragments.len() == 1 && {
                let f = &row.fragments[0];
                let prev_span = prev.fragments.last().map_or(0.0, |l| l.x1) - prev.fragments.first().map_or(0.0, |f0| f0.x0);
                (f.x1 - f.x0) < prev_span * 0.65
            };
            if next_is_multi && tight_below_prev && single_narrow {
                current.push(idx);
            } else {
                bands.push(std::mem::take(&mut current));
            }
        }
    }
    if !current.is_empty() {
        bands.push(current);
    }
    bands
}

/// Derive column X-bands from vertical ruling lines spanning the table band, if enough exist.
fn columns_from_vertical_rules(band_rows: &[&VisualRow], vert_rules: &[RulingLine], y0: f32, y1: f32, x0: f32, x1: f32) -> Option<Vec<(f32, f32)>> {
    let table_h = (y1 - y0).max(1.0);
    let mut cuts: Vec<f32> = vert_rules
        .iter()
        .filter_map(|r| {
            let rx = (r.x0 + r.x1) * 0.5;
            let overlap = y1.min(r.y1) - y0.max(r.y0);
            (rx >= x0 - 6.0 && rx <= x1 + 6.0 && overlap >= table_h * 0.4).then_some(rx)
        })
        .collect();
    if cuts.is_empty() {
        return None;
    }
    cuts.sort_by(f32::total_cmp);
    // Deduplicate nearby parallel lines within 4 pt.
    let mut dedup: Vec<f32> = Vec::new();
    for x in cuts {
        if dedup.last().is_none_or(|prev| (x - *prev).abs() > 4.0) {
            dedup.push(x);
        }
    }
    // Ensure outer table boundaries bracket all text fragments.
    if dedup.first().is_none_or(|&first| first > x0 + 6.0) {
        dedup.insert(0, x0 - 1.0);
    }
    if dedup.last().is_none_or(|&last| last < x1 - 6.0) {
        dedup.push(x1 + 1.0);
    }
    if dedup.len() < 3 {
        return None;
    }
    let mut bands: Vec<(f32, f32)> = dedup.windows(2).map(|w| (w[0], w[1])).collect();
    // Keep only columns that actually contain at least one cell fragment.
    bands.retain(|&(bx0, bx1)| {
        band_rows.iter().any(|row| {
            row.fragments.iter().any(|f| {
                let cx = (f.x0 + f.x1) * 0.5;
                cx >= bx0 - 2.0 && cx <= bx1 + 2.0
            })
        })
    });
    (bands.len() >= 2).then_some(bands)
}

#[derive(Clone, Debug)]
struct ColCluster {
    x0: f32,
    x1: f32,
    rows: HashSet<usize>,
}

/// Collision-free 1D X-interval clustering across rows of a table band.
fn columns_from_text_intervals(band_rows: &[&VisualRow], col_gap: f32) -> Vec<(f32, f32)> {
    // Collect all cell fragments with their local row index.
    let mut items: Vec<(usize, f32, f32)> = Vec::new();
    for (ri, row) in band_rows.iter().enumerate() {
        for f in &row.fragments {
            items.push((ri, f.x0, f.x1));
        }
    }
    // Filter out obvious wide spanning fragments (wider than 2 non-overlapping fragments on another row)
    // during column discovery; they will still be placed into the best column afterwards.
    let mut discovery: Vec<(usize, f32, f32)> = items
        .iter()
        .copied()
        .filter(|&(ri, x0, x1)| {
            let overlaps_two_in_same_row = band_rows.iter().enumerate().any(|(other_ri, other_row)| {
                if other_ri == ri {
                    return false;
                }
                let hits = other_row
                    .fragments
                    .iter()
                    .filter(|f| {
                        let ov = x1.min(f.x1) - x0.max(f.x0);
                        ov > 2.0
                    })
                    .count();
                hits >= 2
            });
            !overlaps_two_in_same_row
        })
        .collect();
    if discovery.is_empty() {
        discovery = items;
    }

    // Seed clusters from narrower fragments first so wide cells don't swallow neighbours.
    discovery.sort_by(|a, b| (a.2 - a.1).total_cmp(&(b.2 - b.1)).then_with(|| a.1.total_cmp(&b.1)));

    let mut clusters: Vec<ColCluster> = Vec::new();
    for (ri, x0, x1) in discovery {
        // Find best existing cluster that overlaps horizontally (within 1.5 pt) and does not collide on row `ri`.
        let best = clusters
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.rows.contains(&ri) && x0 <= c.x1 + 1.5 && c.x0 <= x1 + 1.5)
            .max_by(|(_, a), (_, b)| {
                let ov_a = a.x1.min(x1) - a.x0.max(x0);
                let ov_b = b.x1.min(x1) - b.x0.max(x0);
                ov_a.total_cmp(&ov_b)
            })
            .map(|(i, _)| i);
        if let Some(ci) = best {
            let c = &mut clusters[ci];
            c.x0 = c.x0.min(x0);
            c.x1 = c.x1.max(x1);
            c.rows.insert(ri);
        } else {
            let mut rows = HashSet::new();
            rows.insert(ri);
            clusters.push(ColCluster { x0, x1, rows });
        }
    }

    clusters.sort_by(|a, b| a.x0.total_cmp(&b.x0));

    // Second pass: merge adjacent clusters that never appear on the same row and sit very close
    // (e.g. a narrow right-aligned value just to the right of its column header).
    let merge_gap = (col_gap * 0.45).clamp(2.0, 8.0);
    let mut merged: Vec<ColCluster> = Vec::new();
    for c in clusters {
        let can_merge = merged.last().is_some_and(|prev| (c.x0 - prev.x1) <= merge_gap && prev.rows.is_disjoint(&c.rows));
        if can_merge {
            if let Some(prev) = merged.last_mut() {
                prev.x0 = prev.x0.min(c.x0);
                prev.x1 = prev.x1.max(c.x1);
                prev.rows.extend(c.rows);
            }
        } else {
            merged.push(c);
        }
    }

    merged.into_iter().map(|c| (c.x0, c.x1)).collect()
}

/// Assign a cell fragment to the column band with greatest horizontal overlap (or closest center).
fn assign_column(frag: &CellFragment, col_bands: &[(f32, f32)]) -> usize {
    let f_cx = (frag.x0 + frag.x1) * 0.5;
    let mut best_col = 0usize;
    let mut best_overlap = f32::NEG_INFINITY;
    let mut best_dist = f32::INFINITY;
    for (ci, &(bx0, bx1)) in col_bands.iter().enumerate() {
        let overlap = frag.x1.min(bx1) - frag.x0.max(bx0);
        let dist = (f_cx - (bx0 + bx1) * 0.5).abs();
        if overlap > best_overlap + 0.01 || ((overlap - best_overlap).abs() <= 0.01 && dist < best_dist) {
            best_overlap = overlap;
            best_dist = dist;
            best_col = ci;
        }
    }
    best_col
}

/// Extract structured tables from a single page's `PageText` and optional ruling lines.
pub fn extract_tables_from_page(
    page_1based: usize,
    page_text: &PageText,
    horiz_rules: &[RulingLine],
    vert_rules: &[RulingLine],
    options: &TableExtractOptions,
) -> Vec<ExtractedTable> {
    let min_rows = options.min_rows.max(1);
    let min_cols = options.min_cols.max(2);
    let words = assemble_words(page_text, options.region);
    if words.is_empty() {
        return Vec::new();
    }
    let (visual_rows, median_h, col_gap) = build_visual_rows(words, vert_rules, options);
    let bands = group_table_bands(&visual_rows, median_h, min_cols);

    let mut tables = Vec::new();
    for band in bands {
        if band.len() < min_rows {
            continue;
        }
        let band_rows: Vec<&VisualRow> = band.iter().filter_map(|&i| visual_rows.get(i)).collect();
        let mut bx0 = f32::INFINITY;
        let mut by0 = f32::INFINITY;
        let mut bx1 = f32::NEG_INFINITY;
        let mut by1 = f32::NEG_INFINITY;
        for row in &band_rows {
            by0 = by0.min(row.y0);
            by1 = by1.max(row.y1);
            for f in &row.fragments {
                bx0 = bx0.min(f.x0);
                bx1 = bx1.max(f.x1);
            }
        }
        if !bx0.is_finite() || !by0.is_finite() || !bx1.is_finite() || !by1.is_finite() {
            continue;
        }

        let ruled_cols = columns_from_vertical_rules(&band_rows, vert_rules, by0, by1, bx0, bx1);
        let has_horiz_rules =
            horiz_rules.iter().any(|r| r.y0 >= by0 - 8.0 && r.y0 <= by1 + 8.0 && (r.x1.min(bx1) - r.x0.max(bx0)) >= (bx1 - bx0) * 0.4);
        let has_ruling_lines = ruled_cols.is_some() || has_horiz_rules;
        let col_bands = ruled_cols.unwrap_or_else(|| columns_from_text_intervals(&band_rows, col_gap));
        if col_bands.len() < min_cols {
            continue;
        }

        let mut grid: Vec<Vec<String>> = Vec::with_capacity(band_rows.len());
        for row in &band_rows {
            let mut cells = vec![String::new(); col_bands.len()];
            for frag in &row.fragments {
                let ci = assign_column(frag, &col_bands);
                if let Some(slot) = cells.get_mut(ci) {
                    if !slot.is_empty() {
                        slot.push(' ');
                    }
                    slot.push_str(frag.text.trim());
                }
            }
            if cells.iter().any(|c| !c.is_empty()) {
                grid.push(cells);
            }
        }

        // Prune columns that ended up entirely empty across all rows.
        let keep_cols: Vec<usize> = (0..col_bands.len()).filter(|&ci| grid.iter().any(|r| !r[ci].is_empty())).collect();
        if keep_cols.len() < min_cols || grid.len() < min_rows {
            continue;
        }
        let compacted: Vec<Vec<String>> = grid.into_iter().map(|r| keep_cols.iter().map(|&ci| r[ci].clone()).collect()).collect();
        let headers = compacted.first().cloned().unwrap_or_default();
        let index = tables.len() + 1;
        tables.push(ExtractedTable {
            page: page_1based,
            index,
            bbox: [round2(bx0), round2(by0), round2(bx1), round2(by1)],
            columns: keep_cols.len(),
            headers,
            rows: compacted,
            has_ruling_lines,
        });
    }
    tables
}

/// Extract structured tables from an open `pdfcraft_engine::Document` on 0-based `pages`.
pub fn extract_tables_from_document(
    doc: &Document,
    pages: &[usize],
    options: &TableExtractOptions,
) -> std::result::Result<TableExtractResult, String> {
    let total_pages = doc.info.pages.len();
    let config = RenderConfig { password: doc.password.as_deref().map(Arc::from), ..Default::default() };
    let mut renderer = PageRenderer::new(doc.bytes.clone(), config);
    let mut tables = Vec::new();
    let mut scanned = Vec::with_capacity(pages.len());

    for &page in pages {
        if page >= total_pages {
            return Err(format!("page {} is out of range: the document has {total_pages} pages", page + 1));
        }
        scanned.push(page + 1);
        let rendered = renderer.render(RenderRequest { page, kind: RequestKind::Text, tile: None, scale: 1.0, tag: 0, preview: false });
        if let Some(err) = rendered.error {
            return Err(format!("page {}: {err}", page + 1));
        }
        let Some(page_text) = rendered.text else { continue };
        let (horiz, vert) = extract_ruling_lines_from_doc(doc, page);
        tables.extend(extract_tables_from_page(page + 1, &page_text, &horiz, &vert, options));
    }

    Ok(TableExtractResult { pages_scanned: scanned, tables })
}

/// Extract structured tables directly from PDF bytes (used by `pdfcraft-cli extract-tables` and
/// `table_extract` with a `path` argument).
pub fn extract_tables_from_bytes(
    bytes: Arc<Vec<u8>>,
    password: Option<&str>,
    pages: Option<&[usize]>,
    options: &TableExtractOptions,
) -> std::result::Result<TableExtractResult, String> {
    let mut session = Session::new();
    if let Ok(id) = session.open("tables.pdf", None, bytes.clone(), password)
        && let Some(doc) = session.get(id)
    {
        doc.check_copying().map_err(|e| e.to_string())?;
        let chosen: Vec<usize> = match pages {
            Some(p) => p.to_vec(),
            None => (0..doc.info.pages.len()).collect(),
        };
        return extract_tables_from_document(doc, &chosen, options);
    }

    // Fallback: extract text directly via PageRenderer if Session couldn't open for editing.
    let config = RenderConfig { password: password.map(Arc::from), ..Default::default() };
    let mut renderer = PageRenderer::new(bytes, config);
    let total = renderer.page_count();
    if total == 0 {
        return Err("could not open PDF document for table extraction".into());
    }
    let chosen: Vec<usize> = match pages {
        Some(p) => p.to_vec(),
        None => (0..total).collect(),
    };
    let mut tables = Vec::new();
    let mut scanned = Vec::with_capacity(chosen.len());
    for page in chosen {
        if page >= total {
            return Err(format!("page {} is out of range: the document has {total} pages", page + 1));
        }
        scanned.push(page + 1);
        let rendered = renderer.render(RenderRequest { page, kind: RequestKind::Text, tile: None, scale: 1.0, tag: 0, preview: false });
        if let Some(err) = rendered.error {
            return Err(format!("page {}: {err}", page + 1));
        }
        if let Some(page_text) = rendered.text {
            tables.extend(extract_tables_from_page(page + 1, &page_text, &[], &[], options));
        }
    }
    Ok(TableExtractResult { pages_scanned: scanned, tables })
}

impl Automation {
    pub(crate) fn table_extract(&mut self, a: &Args) -> Result<Value> {
        let has_doc = a.get("doc").is_some();
        let has_path = a.get("path").is_some();
        // Resolve `path` first when supplied so `--root` confinement is enforced before anything else.
        let resolved_path = if has_path {
            let raw = a.str("path")?;
            if raw.trim().is_empty() || raw.contains('\0') {
                return Err(ToolError::InvalidArgs("path must be a non-empty file path".into()));
            }
            Some(self.resolve(raw, false)?)
        } else {
            None
        };
        if has_doc == has_path {
            return Err(ToolError::InvalidArgs("table_extract requires either `doc` (open document id) or `path`, not both".into()));
        }

        let format = match a.opt_str("format")? {
            None => TableFormat::Json,
            Some(f) => TableFormat::parse(f).ok_or_else(|| ToolError::InvalidArgs(format!("unknown format {f:?} (json, csv, markdown)")))?,
        };
        let min_rows = match a.opt_int("min_rows")? {
            None => 2,
            Some(n) if (1..=100).contains(&n) => n as usize,
            Some(n) => return Err(ToolError::InvalidArgs(format!("min_rows must be between 1 and 100 (got {n})"))),
        };
        let min_cols = match a.opt_int("min_cols")? {
            None => 2,
            Some(n) if (2..=50).contains(&n) => n as usize,
            Some(n) => return Err(ToolError::InvalidArgs(format!("min_cols must be between 2 and 50 (got {n})"))),
        };
        let row_tolerance = match a.opt_num("row_tolerance")? {
            None => None,
            Some(t) if (1.0..=50.0).contains(&t) => Some(t as f32),
            Some(t) => return Err(ToolError::InvalidArgs(format!("row_tolerance must be between 1 and 50 points (got {t})"))),
        };
        let col_gap = match a.opt_num("col_gap")? {
            None => None,
            Some(g) if (2.0..=200.0).contains(&g) => Some(g as f32),
            Some(g) => return Err(ToolError::InvalidArgs(format!("col_gap must be between 2 and 200 points (got {g})"))),
        };
        let region = match a.nums::<4>("rect")? {
            None => None,
            Some(r) if r[2] > r[0] && r[3] > r[1] => Some(r.map(|v| v as f32)),
            Some(_) => return Err(ToolError::InvalidArgs("rect must satisfy x1 > x0 and y1 > y0".into())),
        };
        let password = a.opt_str("password")?;
        let options = TableExtractOptions { min_rows, min_cols, row_tolerance, col_gap, region };

        let result = if let Some(path) = resolved_path {
            let pages = match a.opt_ints("pages")? {
                Some(p) => {
                    if p.is_empty() {
                        return Err(ToolError::InvalidArgs("pages must list at least one page".into()));
                    }
                    Some(crate::one_based(&p)?)
                }
                None => None,
            };
            let bytes = Arc::new(std::fs::read(&path).map_err(|e| failed(format!("{}: {e}", path.display())))?);
            extract_tables_from_bytes(bytes, password, pages.as_deref(), &options).map_err(failed)?
        } else {
            let doc = self.doc_to_copy(a)?;
            let pages = match a.opt_ints("pages")? {
                Some(_) => self.pages(a, "pages")?,
                None => (0..doc.info.pages.len()).collect(),
            };
            extract_tables_from_document(doc, &pages, &options).map_err(failed)?
        };

        Ok(match format {
            TableFormat::Json => {
                let mut v = result.to_json();
                v["format"] = json!("json");
                v
            }
            TableFormat::Csv => json!({
                "format": "csv",
                "pages_scanned": result.pages_scanned,
                "table_count": result.tables.len(),
                "csv": result.to_csv(),
            }),
            TableFormat::Markdown => json!({
                "format": "markdown",
                "pages_scanned": result.pages_scanned,
                "table_count": result.tables.len(),
                "markdown": result.to_markdown(),
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Content;

    /// Build a real multi-column PDF with a prose heading + 4-column invoice table (with empty cell
    /// & vector ruling lines) so extraction is tested end-to-end through `pdfcraft_render` & `pdfcraft_engine`.
    fn invoice_table_pdf() -> Vec<u8> {
        let mut stream = String::new();
        // Title paragraph (single column, should not become part of the table)
        stream.push_str("BT /F1 16 Tf 50 750 Td (Quarterly Invoice Summary) Tj ET\n");
        // Horizontal ruling lines around table header and rows
        stream.push_str("0.5 w 45 690 m 520 690 l S\n");
        stream.push_str("0.5 w 45 665 m 520 665 l S\n");
        stream.push_str("0.5 w 45 585 m 520 585 l S\n");
        // Table rows (y descends in PDF user space: 672, 648, 624, 600)
        let rows: &[(&str, &str, &str, &str, f32)] = &[
            ("Item", "Qty", "Unit Price", "Total", 672.0),
            ("Widget Alpha", "2", "$15.00", "$30.00", 648.0),
            ("Widget Pro, XL", "10", "$25.50", "$255.00", 624.0),
            ("Shipping", "", "", "$12.00", 600.0),
        ];
        for &(c0, c1, c2, c3, y) in rows {
            for (x, text) in [(50.0, c0), (220.0, c1), (310.0, c2), (430.0, c3)] {
                if !text.is_empty() {
                    let esc = text.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
                    stream.push_str(&format!("BT /F1 11 Tf {x} {y} Td ({esc}) Tj ET\n"));
                }
            }
        }
        let objs: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [4 0 R] /Count 1 /MediaBox [0 0 612 792] >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
            "<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F1 3 0 R >> >> >>".into(),
            format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offsets {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    #[test]
    fn extracts_multi_column_table_with_empty_cells_into_json_csv_and_markdown() {
        let bytes = Arc::new(invoice_table_pdf());
        let res = extract_tables_from_bytes(bytes, None, None, &TableExtractOptions::default()).unwrap();
        assert_eq!(res.pages_scanned, vec![1]);
        assert_eq!(res.tables.len(), 1, "tables: {:#?}", res.tables);

        let t = &res.tables[0];
        assert_eq!(t.page, 1);
        assert_eq!(t.columns, 4);
        assert!(t.has_ruling_lines);
        assert_eq!(t.headers, vec!["Item", "Qty", "Unit Price", "Total"]);
        assert_eq!(
            t.rows,
            vec![
                vec!["Item", "Qty", "Unit Price", "Total"],
                vec!["Widget Alpha", "2", "$15.00", "$30.00"],
                vec!["Widget Pro, XL", "10", "$25.50", "$255.00"],
                vec!["Shipping", "", "", "$12.00"],
            ]
        );

        // CSV properly quotes comma-containing cell ("Widget Pro, XL")
        let csv = res.to_csv();
        assert!(csv.contains("Item,Qty,Unit Price,Total\n"), "{csv}");
        assert!(csv.contains("\"Widget Pro, XL\",10,$25.50,$255.00\n"), "{csv}");
        assert!(csv.contains("Shipping,,,$12.00\n"), "{csv}");

        // Markdown formats clean GFM table
        let md = res.to_markdown();
        assert!(md.contains("| Item | Qty | Unit Price | Total |\n| --- | --- | --- | --- |\n"), "{md}");
        assert!(md.contains("| Shipping |  |  | $12.00 |\n"), "{md}");
    }

    #[test]
    fn table_extract_tool_supports_doc_and_path_with_root_confinement() {
        let dir = std::env::temp_dir().join(format!("pdfcraft-table-extract-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("invoice.pdf"), invoice_table_pdf()).unwrap();

        let mut auto = Automation::new().with_root(&dir).unwrap();

        // By path (markdown)
        let md_out = match auto.call("table_extract", &json!({ "path": "invoice.pdf", "format": "markdown" })).unwrap().remove(0) {
            Content::Json(v) => v,
            other => panic!("expected JSON, got {other:?}"),
        };
        assert_eq!(md_out["table_count"], 1);
        assert!(md_out["markdown"].as_str().unwrap().contains("Widget Alpha"));

        // By open doc id (csv)
        let opened = match auto.call("doc_open", &json!({ "path": "invoice.pdf" })).unwrap().remove(0) {
            Content::Json(v) => v,
            other => panic!("expected JSON, got {other:?}"),
        };
        let doc_id = opened["doc"].as_u64().unwrap();
        let csv_out = match auto.call("table_extract", &json!({ "doc": doc_id, "format": "csv" })).unwrap().remove(0) {
            Content::Json(v) => v,
            other => panic!("expected JSON, got {other:?}"),
        };
        assert_eq!(csv_out["table_count"], 1);
        assert!(csv_out["csv"].as_str().unwrap().contains("\"Widget Pro, XL\""));

        // Passing both doc and path or escaping root fails cleanly
        assert!(auto.call("table_extract", &json!({ "doc": doc_id, "path": "invoice.pdf" })).is_err());
        assert!(auto.call("table_extract", &json!({ "path": "../outside.pdf" })).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
