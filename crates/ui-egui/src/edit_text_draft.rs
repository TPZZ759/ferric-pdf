//! What the inline text editor shows: the paragraph as Apply/Save will write it.
//!
//! Each change of the draft is rewritten by the engine exactly as committing it would
//! (`rewrite_block`, its in-place patch path included) on a copy of the document, off the UI
//! thread, and the page renderer draws the region around the paragraph. The editor paints that
//! picture in place of the page there, so what is typed appears in the document's own fonts,
//! sizes, colours and spacing (or in the matched fallback the engine picks for a character the
//! font lacks, which is what the saved file will show too). egui's text field stays on top for
//! the caret, selection and input, with its own glyphs hidden and each character placed where
//! the renderer drew it ([`CharMap`]). While a newer draft is being rendered the last one stays
//! on screen and the caret follows the typed text by estimate ([`CharMap::patched`]).

use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use egui::{Pos2, Rect};
use pdfcraft_engine::BlockStyle;
use pdfcraft_render::{RequestKind, Tile};

/// Where each character of a draft stands on its page (view space: points, y down).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CharMap {
    pub text: String,
    /// One per `char` of `text` (a `\n` sits at its row's end, with no width).
    pub chars: Vec<CharBox>,
    pub rows: Vec<RowBox>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CharBox {
    pub row: usize,
    pub x0: f32,
    pub x1: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RowBox {
    pub top: f32,
    pub bottom: f32,
}

/// A rendered glyph: its text and box (view space).
pub(crate) type PlacedGlyph = (String, [f32; 4]);

impl CharMap {
    /// Match `text` to the glyphs the renderer drew for it (upright, left-to-right text): rows by
    /// their vertical place, characters in order along each row. `None` when the drawn glyphs
    /// don't account for the text's characters one for one.
    pub fn from_glyphs(text: &str, glyphs: &[PlacedGlyph]) -> Option<CharMap> {
        let mut glyphs: Vec<&PlacedGlyph> =
            glyphs.iter().filter(|(t, r)| t.chars().any(|c| !c.is_whitespace()) && r.iter().all(|v| v.is_finite())).collect();
        glyphs.sort_by(|a, b| ((a.1[1] + a.1[3]) / 2.0).total_cmp(&((b.1[1] + b.1[3]) / 2.0)));
        // Rows: a glyph whose middle lies within the row's band joins it.
        let mut rows: Vec<(RowBox, Vec<&PlacedGlyph>)> = Vec::new();
        for g in glyphs {
            let mid = (g.1[1] + g.1[3]) / 2.0;
            match rows.last_mut() {
                Some((r, members)) if mid >= r.top && mid <= r.bottom => {
                    r.top = r.top.min(g.1[1]);
                    r.bottom = r.bottom.max(g.1[3]);
                    members.push(g);
                }
                _ => rows.push((RowBox { top: g.1[1], bottom: g.1[3] }, vec![g])),
            }
        }
        // Every non-space character drawn, in reading order: (row, x0, x1).
        let mut drawn = Vec::new();
        for (index, (_, members)) in rows.iter_mut().enumerate() {
            members.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
            for (t, r) in members.iter() {
                let n = t.chars().filter(|c| !c.is_whitespace()).count().max(1) as f32;
                let w = (r[2] - r[0]) / n;
                for k in 0..n as usize {
                    drawn.push((index, r[0] + w * k as f32, r[0] + w * (k + 1) as f32));
                }
            }
        }
        let wanted = text.chars().filter(|c| !c.is_whitespace()).count();
        if wanted == 0 || wanted != drawn.len() {
            return None;
        }
        let rows: Vec<RowBox> = rows.into_iter().map(|(r, _)| r).collect();
        let chars: Vec<char> = text.chars().collect();
        let mut out = Vec::with_capacity(chars.len());
        let mut next = 0;
        let mut last: Option<(usize, f32)> = None;
        // The row a typed row break ended: the next character must be drawn on a later one.
        let mut broke: Option<usize> = None;
        for c in &chars {
            if !c.is_whitespace() {
                let (row, x0, x1) = *drawn.get(next)?;
                if broke.is_some_and(|r| row <= r) {
                    return None;
                }
                broke = None;
                out.push(CharBox { row, x0, x1: x1.max(x0) });
                last = Some((row, x1));
                next += 1;
                continue;
            }
            let following = drawn.get(next).copied();
            let height = |row: usize| rows.get(row).map_or(10.0, |r| r.bottom - r.top);
            let b = match (last, following) {
                (_, _) if *c == '\n' => {
                    let (row, x) = last.or(following.map(|f| (f.0, f.1)))?;
                    CharBox { row, x0: x, x1: x }
                }
                (Some((row, x)), Some((next_row, next_x0, _))) if next_row == row => CharBox { row, x0: x, x1: next_x0.max(x) },
                (Some((row, x)), _) => CharBox { row, x0: x, x1: x + height(row) * 0.25 },
                (None, Some((row, x0, _))) => {
                    let w = height(row) * 0.25;
                    CharBox { row, x0: x0 - w, x1: x0 }
                }
                (None, None) => return None,
            };
            if *c == '\n' {
                broke = Some(b.row);
            } else {
                last = Some((b.row, b.x1));
            }
            out.push(b);
        }
        Some(CharMap { text: text.to_owned(), chars: out, rows })
    }

    /// This map moved onto `text`, an edit of its own text: unchanged characters keep their place,
    /// typed ones take the width `width` gives them (points) after what precedes them, and the
    /// rest of their row moves along. `None` when the change crosses rows.
    pub fn patched(&self, text: &str, width: impl Fn(char) -> f32) -> Option<CharMap> {
        if text == self.text {
            return Some(self.clone());
        }
        let old: Vec<char> = self.text.chars().collect();
        let new: Vec<char> = text.chars().collect();
        if old.len() != self.chars.len() || self.chars.is_empty() {
            return None;
        }
        let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let room = old.len().min(new.len()) - prefix;
        let suffix = old.iter().rev().zip(new.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
        let removed = prefix..old.len() - suffix;
        let inserted = prefix..new.len() - suffix;
        if old.get(removed.clone())?.contains(&'\n') || new.get(inserted.clone())?.contains(&'\n') {
            return None;
        }
        let removed_boxes = self.chars.get(removed.clone())?;
        if removed_boxes.windows(2).any(|w| w[0].row != w[1].row) {
            return None;
        }
        // Where the change starts: on the removed text, else after the character before it, else
        // before the one after it.
        let (row, x) = match (removed_boxes.first(), prefix.checked_sub(1).and_then(|i| self.chars.get(i)), self.chars.get(removed.end)) {
            (Some(b), _, _) => (b.row, b.x0),
            (None, Some(b), _) if old.get(prefix - 1) != Some(&'\n') => (b.row, b.x1),
            (None, _, Some(b)) => (b.row, b.x0),
            (None, Some(b), None) => (b.row, b.x1),
            (None, None, None) => return None,
        };
        let removed_width = removed_boxes.first().zip(removed_boxes.last()).map_or(0.0, |(a, b)| b.x1 - a.x0);
        let mut chars = Vec::with_capacity(new.len());
        chars.extend_from_slice(self.chars.get(..prefix)?);
        let mut at = x;
        for c in new.get(inserted)? {
            let w = width(*c).max(0.0);
            chars.push(CharBox { row, x0: at, x1: at + w });
            at += w;
        }
        let delta = at - x - removed_width;
        chars.extend(
            self.chars.get(removed.end..)?.iter().map(|b| if b.row == row { CharBox { x0: b.x0 + delta, x1: b.x1 + delta, ..*b } } else { *b }),
        );
        Some(CharMap { text: text.to_owned(), chars, rows: self.rows.clone() })
    }
}

/// `template` (egui's layout of `map.text`) with every character moved to where `map` places it,
/// in rows as the renderer set them, and no glyphs painted: caret, selection and clicks follow
/// the document's own lettering drawn underneath. `to_screen` maps view space to the galley's
/// own coordinates.
pub(crate) fn mapped_galley(mut template: Arc<egui::Galley>, map: &CharMap, to_screen: impl Fn(f32, f32) -> Pos2) -> Arc<egui::Galley> {
    let g = Arc::make_mut(&mut template);
    let mut glyphs: Vec<(egui::epaint::text::Glyph, Arc<egui::epaint::text::Row>)> = Vec::new();
    for placed in &g.rows {
        for glyph in &placed.row.glyphs {
            glyphs.push((*glyph, placed.row.clone()));
        }
    }
    let line_breaks = map.text.chars().filter(|c| *c == '\n').count();
    if glyphs.len().saturating_add(line_breaks) != map.chars.len() || map.chars.len() != map.text.chars().count() {
        return template;
    }
    let Some(base_row) = g.rows.first().map(|r| r.row.clone()) else { return template };
    struct Building {
        glyphs: Vec<egui::epaint::text::Glyph>,
        template: Arc<egui::epaint::text::Row>,
        band: RowBox,
        left: Option<f32>,
        right: f32,
        ends_with_newline: bool,
    }
    let mut rows: Vec<Building> = Vec::new();
    let mut source = glyphs.into_iter();
    let mut current_row: Option<usize> = None;
    let mut after_newline = false;
    for (c, b) in map.text.chars().zip(&map.chars) {
        let band = map.rows.get(b.row).copied().unwrap_or(RowBox { top: 0.0, bottom: 10.0 });
        let new_row = rows.is_empty() || after_newline || current_row != Some(b.row) && c != '\n';
        if new_row {
            // A typed blank row has no drawn glyphs: it sits one row below the last.
            let band = match rows.last() {
                Some(prev) if after_newline && current_row == Some(b.row) => {
                    let h = prev.band.bottom - prev.band.top;
                    RowBox { top: prev.band.bottom, bottom: prev.band.bottom + h }
                }
                _ => band,
            };
            rows.push(Building { glyphs: Vec::new(), template: base_row.clone(), band, left: None, right: b.x0, ends_with_newline: false });
            current_row = Some(b.row);
        }
        after_newline = false;
        let Some(row) = rows.last_mut() else { continue };
        if c == '\n' {
            row.ends_with_newline = true;
            after_newline = true;
            continue;
        }
        let Some((mut glyph, template_row)) = source.next() else { return template };
        if row.glyphs.is_empty() {
            row.template = template_row;
        }
        let (x0, x1) = (to_screen(b.x0, row.band.top).x, to_screen(b.x1, row.band.top).x);
        let left = *row.left.get_or_insert(x0);
        glyph.pos.x = x0 - left;
        glyph.advance_width = (x1 - x0).max(0.0);
        glyph.first_vertex = 0;
        row.right = row.right.max(x1);
        row.glyphs.push(glyph);
    }
    let mut out = Vec::with_capacity(rows.len());
    let mut bounds = Rect::NOTHING;
    for r in rows {
        let top = to_screen(0.0, r.band.top).y;
        let height = (to_screen(0.0, r.band.bottom).y - top).max(1.0);
        let left = r.left.unwrap_or_else(|| to_screen(r.right, r.band.top).x);
        let mut row = (*r.template).clone();
        // The baseline sits about 80% down an em box.
        let ascent = height * 0.8;
        row.glyphs = r
            .glyphs
            .into_iter()
            .map(|mut glyph| {
                glyph.pos.y = ascent;
                glyph.font_ascent = ascent;
                glyph.font_height = height;
                glyph.font_face_ascent = ascent;
                glyph.font_face_height = height;
                glyph.line_height = height;
                glyph
            })
            .collect();
        row.size = egui::vec2((r.right - left).max(0.0), height);
        row.visuals = Default::default();
        let pos = Pos2::new(left, top);
        bounds = bounds.union(Rect::from_min_size(pos, row.size));
        out.push(egui::epaint::text::PlacedRow { pos, row: Arc::new(row), ends_with_newline: r.ends_with_newline });
    }
    g.rows = out;
    g.rect = bounds;
    g.mesh_bounds = bounds;
    g.num_vertices = 0;
    g.num_indices = 0;
    template
}

/// `galley` with nothing painted (its caret and selection still work).
pub(crate) fn hide_glyphs(mut galley: Arc<egui::Galley>) -> Arc<egui::Galley> {
    let g = Arc::make_mut(&mut galley);
    for placed in &mut g.rows {
        let row = Arc::make_mut(&mut placed.row);
        row.visuals = Default::default();
        for glyph in &mut row.glyphs {
            glyph.first_vertex = 0;
        }
    }
    g.num_vertices = 0;
    g.num_indices = 0;
    galley
}

/// What identifies a draft: its text and the formatting it asks for.
pub(crate) type DraftKey = (String, BlockStyle);

/// A finished draft on screen.
pub(crate) struct DraftView {
    /// The text it shows.
    pub text: String,
    /// The region around the paragraph as rewritten (`None` for the paragraph as it stands: the
    /// page itself shows it), with its place in device pixels of the page at `scale`.
    pub texture: Option<(egui::TextureHandle, Tile, [u32; 2])>,
    pub map: Option<CharMap>,
    pub draft_rect: Option<[f64; 4]>,
    pub substitutes: Vec<String>,
}

struct DraftOut {
    seq: u64,
    key: DraftKey,
    result: Result<DraftPixels, String>,
}

struct DraftPixels {
    pixels: Option<(pdfcraft_render::Pixels, Tile, [u32; 2])>,
    map: Option<CharMap>,
    draft_rect: Option<[f64; 4]>,
    substitutes: Vec<String>,
}

/// The editor's drafts: the one on screen, the one being made, and the last failure.
#[derive(Default)]
pub(crate) struct Drafts {
    seq: u64,
    requested: Option<(DraftKey, f32)>,
    inbox: Option<Receiver<DraftOut>>,
    pending: usize,
    pub shown: Option<DraftView>,
    /// The draft that couldn't be made (the engine refused it), and why.
    pub failed: Option<(DraftKey, String)>,
}

/// The longest side of a draft picture, in device pixels.
const MAX_DRAFT_SIDE: f32 = 4096.0;

impl Drafts {
    pub fn pending(&self) -> bool {
        self.pending > 0
    }

    /// Ask for `key` drawn at `scale` (device pixels per point) unless it is already shown or on
    /// its way, and take any finished drafts.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        ctx: &egui::Context,
        doc: &pdfcraft_engine::Document,
        page: usize,
        block: usize,
        key: DraftKey,
        scale: f32,
        measure: bool,
    ) {
        let scale_close = |a: f32, b: f32| (a / b.max(1e-6) - 1.0).abs() < 0.01;
        let wanted = self.requested.as_ref().is_none_or(|(k, s)| *k != key || !scale_close(*s, scale));
        // One draft at a time: keystrokes made while one is drawn coalesce into the next.
        if wanted && self.pending == 0 && self.failed.as_ref().is_none_or(|(k, _)| *k != key) {
            self.requested = Some((key.clone(), scale));
            self.seq += 1;
            match doc.text_edit_draft_job(page, block, &key.0, &key.1) {
                Ok(job) => {
                    let (tx, rx) = channel();
                    // Older drafts still running finish into a receiver nobody reads.
                    self.inbox = Some(rx);
                    self.pending = 1;
                    let (seq, key, ctx2) = (self.seq, key.clone(), ctx.clone());
                    let work = move || {
                        let result = draft_pixels(job, scale, measure);
                        let _ = tx.send(DraftOut { seq, key, result });
                        ctx2.request_repaint();
                    };
                    #[cfg(not(target_arch = "wasm32"))]
                    if std::thread::Builder::new().name("pdfcraft-text-draft".into()).spawn(work).is_err() {
                        self.pending = 0;
                    }
                    #[cfg(target_arch = "wasm32")]
                    work();
                }
                Err(e) => self.failed = Some((key.clone(), e)),
            }
        }
        let Some(rx) = &self.inbox else { return };
        loop {
            let out = match rx.try_recv() {
                Ok(out) => out,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    // The worker ended without an answer: let the next change try again.
                    if self.pending > 0 {
                        self.pending = 0;
                        self.failed = self.requested.as_ref().map(|(k, _)| (k.clone(), "the preview could not be drawn".to_string()));
                    }
                    break;
                }
            };
            if out.seq != self.seq {
                continue;
            }
            self.pending = 0;
            match out.result {
                Ok(p) => {
                    let texture = p.pixels.map(|(px, tile, page_px)| {
                        let image = crate::canvas::texture_image([tile.w as usize, tile.h as usize], px);
                        (ctx.load_texture("text-editor-draft", image, egui::TextureOptions::LINEAR), tile, page_px)
                    });
                    self.failed = None;
                    self.shown =
                        Some(DraftView { text: out.key.0.clone(), texture, map: p.map, draft_rect: p.draft_rect, substitutes: p.substitutes });
                }
                Err(e) => self.failed = Some((out.key, e)),
            }
        }
        if self.pending > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }

    /// The text of the draft on screen.
    pub fn shown_text(&self) -> Option<&str> {
        self.shown.as_ref().map(|d| d.text.as_str())
    }

    /// Whether the draft of `key` couldn't be made.
    pub fn failed_for(&self, key: &DraftKey) -> bool {
        self.failed.as_ref().is_some_and(|(k, _)| k == key)
    }

    /// Paint the shown draft over the page at `xf`.
    pub fn paint(&self, painter: &egui::Painter, xf: &crate::canvas::PageXform) {
        let Some((tex, tile, [dw, dh])) = self.shown.as_ref().and_then(|s| s.texture.as_ref()) else { return };
        let (fw, fh) = (*dw as f32, *dh as f32);
        if fw <= 0.0 || fh <= 0.0 {
            return;
        }
        let painter = painter.with_clip_rect(painter.clip_rect().intersect(xf.rect));
        let ppp = painter.ctx().pixels_per_point();
        xf.texel_aligned([*dw as usize, *dh as usize], ppp).paint_image(
            &painter,
            tex.id(),
            tile.x as f32 / fw,
            tile.y as f32 / fh,
            (tile.x + tile.w) as f32 / fw,
            (tile.y + tile.h) as f32 / fh,
        );
    }
}

/// Run a draft and draw it: the region around the paragraph (when it changed) and, for upright
/// text (`measure`), where each character went.
fn draft_pixels(job: pdfcraft_engine::TextDraftJob, scale: f32, measure: bool) -> Result<DraftPixels, String> {
    let text = job_text(&job);
    let draft = job.run()?;
    let info = draft.info.clone().ok_or("the page no longer exists")?;
    let to_view = |r: [f64; 4]| {
        let a = info.user_to_view(r[0] as f32, r[1] as f32);
        let b = info.user_to_view(r[2] as f32, r[3] as f32);
        [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
    };
    let pixels = if draft.changed && scale.is_finite() && scale > 0.0 {
        // Old and new text, with room for glyphs that overhang their boxes.
        let both = draft.draft_rect.map_or(draft.source_rect, |d| {
            let s = draft.source_rect;
            [s[0].min(d[0]), s[1].min(d[1]), s[2].max(d[2]), s[3].max(d[3])]
        });
        let pad = ((both[3] - both[1]).min(both[2] - both[0]) * 0.05).clamp(2.0, 12.0);
        let v = to_view([both[0] - pad, both[1] - pad, both[2] + pad, both[3] + pad]);
        let side = (v[2] - v[0]).max(v[3] - v[1]).max(1.0);
        let scale = scale.min(MAX_DRAFT_SIDE / side);
        let (dw, dh) = (pdfcraft_render::device_pixels(info.width, scale), pdfcraft_render::device_pixels(info.height, scale));
        let x0 = (v[0] * scale).floor().clamp(0.0, dw as f32) as u32;
        let y0 = (v[1] * scale).floor().clamp(0.0, dh as f32) as u32;
        let x1 = (v[2] * scale).ceil().clamp(0.0, dw as f32) as u32;
        let y1 = (v[3] * scale).ceil().clamp(0.0, dh as f32) as u32;
        let tile = Tile { x: x0, y: y0, w: x1.saturating_sub(x0), h: y1.saturating_sub(y0) };
        if tile.w == 0 || tile.h == 0 {
            None
        } else {
            let out = draft.render(RequestKind::Pixels, scale, Some(tile));
            if let Some(e) = out.error {
                return Err(e);
            }
            Some((out.rgba, Tile { w: out.width, h: out.height, ..tile }, [dw, dh]))
        }
    } else {
        None
    };
    let map = if measure {
        let out = draft.render(RequestKind::Text, 1.0, None);
        out.text.and_then(|page_text| {
            let boxes: Vec<[f32; 4]> = draft.lines.iter().map(|r| to_view(*r)).collect();
            let inside = |r: &[f32; 4]| {
                let (cx, cy) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
                boxes.iter().any(|b| cx >= b[0] - 0.5 && cx <= b[2] + 0.5 && cy >= b[1] - 0.5 && cy <= b[3] + 0.5)
            };
            let glyphs: Vec<PlacedGlyph> =
                page_text.glyphs.iter().filter(|g| g.direction[0] > 0.99 && inside(&g.rect)).map(|g| (g.text.clone(), g.rect)).collect();
            CharMap::from_glyphs(&text, &glyphs)
        })
    } else {
        None
    };
    Ok(DraftPixels { pixels, map, draft_rect: draft.draft_rect, substitutes: draft.substitutes })
}

fn job_text(job: &pdfcraft_engine::TextDraftJob) -> String {
    job.text().to_owned()
}
#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(t: &str, x0: f32, y: f32, w: f32) -> PlacedGlyph {
        (t.into(), [x0, y, x0 + w, y + 10.0])
    }

    #[test]
    fn characters_are_placed_where_their_glyphs_were_drawn() {
        let glyphs = [glyph("a", 10.0, 0.0, 5.0), glyph("b", 15.0, 0.0, 5.0), glyph("c", 25.0, 0.0, 5.0), glyph("d", 10.0, 12.0, 6.0)];
        let map = CharMap::from_glyphs("ab c d", &glyphs).unwrap();
        assert_eq!(map.rows.len(), 2);
        let xs: Vec<(usize, f32, f32)> = map.chars.iter().map(|b| (b.row, b.x0, b.x1)).collect();
        assert_eq!(xs, [(0, 10.0, 15.0), (0, 15.0, 20.0), (0, 20.0, 25.0), (0, 25.0, 30.0), (0, 30.0, 32.5), (1, 10.0, 16.0)]);
        // A count that doesn't match the drawn glyphs is not guessed at.
        assert!(CharMap::from_glyphs("abcde", &glyphs).is_none());
    }

    #[test]
    fn a_typed_change_moves_the_rest_of_its_row_along() {
        let glyphs = [glyph("a", 0.0, 0.0, 5.0), glyph("b", 5.0, 0.0, 5.0), glyph("c", 10.0, 0.0, 5.0), glyph("d", 0.0, 12.0, 5.0)];
        let map = CharMap::from_glyphs("abc\nd", &glyphs).unwrap();
        // "b" → "xy" (each 4 pt): "c" moves 3 pt right, the next row stays.
        let patched = map.patched("axyc\nd", |_| 4.0).unwrap();
        let xs: Vec<(usize, f32, f32)> = patched.chars.iter().map(|b| (b.row, b.x0, b.x1)).collect();
        assert_eq!(xs, [(0, 0.0, 5.0), (0, 5.0, 9.0), (0, 9.0, 13.0), (0, 13.0, 18.0), (0, 18.0, 18.0), (1, 0.0, 5.0)]);
        // A change across rows isn't estimated.
        assert!(map.patched("abd", |_| 4.0).is_none());
    }
}
