//! The page beneath an inline text editor, with the source glyphs removed on a COS clone.

use std::sync::Arc;

use pdfcraft_render::{PageRenderer, RenderConfig, RenderPool, RenderRequest, RenderedPage};

use crate::{Document, guard};

pub struct TextEditPreview {
    page: usize,
    bytes: Arc<Vec<u8>>,
    config: RenderConfig,
}

impl TextEditPreview {
    pub fn renderer(&self) -> RenderPool {
        RenderPool::new(self.bytes.clone(), 1, self.config.clone())
    }

    pub fn render_background(&self, scale: f32) -> Result<RenderedPage, String> {
        if !scale.is_finite() || scale <= 0.0 {
            return Err("preview scale must be finite and positive".into());
        }
        guard(|| {
            let mut renderer = PageRenderer::new(self.bytes.clone(), self.config.clone());
            let out = renderer.render(RenderRequest { page: self.page, scale, ..Default::default() });
            if let Some(e) = &out.error {
                return Err(e.clone());
            }
            Ok(out)
        })?
    }
}

impl Document {
    /// Measure a draft without changing bytes, dirty state, or undo history.
    pub fn text_edit_layout(
        &self,
        page: usize,
        block: usize,
        text: &str,
        style: &pdfcraft_edit::BlockStyle,
    ) -> Result<pdfcraft_edit::text::TextEditLayout, String> {
        guard(|| {
            let editor = self.editor.as_ref().ok_or("the document can't be read")?;
            pdfcraft_edit::text_edit_layout(&editor.cos, page, block, text, style).map_err(|e| e.to_string())
        })?
    }

    /// Embedded source faces for a text editor, bounded and validated as sfnt programs.
    /// This is read-only; no source font is installed or exported.
    pub fn text_editor_fonts(&self, page: usize) -> Vec<pdfcraft_edit::text::TextEditorFont> {
        self.editor.as_ref().and_then(|e| pdfcraft_edit::text::text_editor_fonts(&e.cos, page).ok()).unwrap_or_default()
    }

    /// Preparing the background never changes working bytes, dirty state or undo history.
    pub fn text_edit_preview(&self, page: usize, block: usize) -> Result<TextEditPreview, String> {
        guard(|| {
            let editor = self.editor.as_ref().ok_or("the document can't be read")?;
            let mut cos = editor.cos.clone();
            pdfcraft_edit::clear_block(&mut cos, page, block).map_err(|e| e.to_string())?;
            let bytes = Arc::new(pdfcraft_cos::write_incremental(&cos, &pdfcraft_cos::SaveOptions::default()).map_err(|e| e.to_string())?);
            Ok(TextEditPreview { page, bytes, config: self.config.clone() })
        })?
    }
}

/// Work for one inline-editor draft, made on the UI thread and run on any thread: the paragraph
/// rewritten exactly as Apply/Save rewrites it (`rewrite_block`, its precise in-place patch
/// path included) on a COS clone, then rendered by the page renderer. What the editor shows is
/// therefore the committed result, in the document's own fonts, not an interface font.
pub struct TextDraftJob {
    page: usize,
    block: usize,
    text: String,
    style: pdfcraft_edit::BlockStyle,
    cos: pdfcraft_cos::Document,
    /// `false` for the paragraph as it stands: nothing to rewrite, its glyphs are only measured.
    changed: bool,
    bytes: Arc<Vec<u8>>,
    config: RenderConfig,
    info: Option<pdfcraft_render::PageInfo>,
}

/// A rewritten paragraph's file and where its text now stands.
pub struct TextDraft {
    pub page: usize,
    /// The whole file with the draft applied (the working file itself when nothing changed).
    pub bytes: Arc<Vec<u8>>,
    pub config: RenderConfig,
    /// Whether the text or style differ from the paragraph (`bytes` is a rewrite).
    pub changed: bool,
    /// The boxes (user space) of the runs the rewrite drew: the paragraph's new text.
    pub lines: Vec<[f64; 4]>,
    /// Their union, and the source paragraph's box.
    pub draft_rect: Option<[f64; 4]>,
    pub source_rect: [f64; 4],
    /// Fonts the rewrite drew new characters in that the paragraph didn't use (`/BaseFont`, without
    /// a subset tag): the document's own font lacked them and a matched fallback stands in.
    pub substitutes: Vec<String>,
    /// The page's size and crop, for placing the result.
    pub info: Option<pdfcraft_render::PageInfo>,
}

/// `/BaseFont` without a subset tag (`ABCDEF+Arial` → `Arial`).
fn untagged(name: &str) -> &str {
    match name.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()) => rest,
        _ => name,
    }
}

/// The page's font resources: name → `/BaseFont` without a subset tag.
fn page_fonts(doc: &pdfcraft_cos::Document, page: usize) -> std::collections::BTreeMap<Vec<u8>, String> {
    let mut out = std::collections::BTreeMap::new();
    let Some(p) = pdfcraft_model::pages(doc).into_iter().nth(page) else { return out };
    let Some(resources) = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()) else { return out };
    let Some(fonts) = resources.get(b"Font").map(|f| doc.resolve(f)).and_then(|f| f.as_dict().cloned()) else { return out };
    for (name, font) in fonts.iter().take(512) {
        let base = doc
            .resolve(font)
            .as_dict()
            .and_then(|d| d.get(b"BaseFont").map(|b| doc.resolve(b)))
            .and_then(|b| b.as_name().map(|n| String::from_utf8_lossy(n).into_owned()));
        out.insert(name.to_vec(), untagged(&base.unwrap_or_default()).to_owned());
    }
    out
}

impl Document {
    /// Prepare a draft of paragraph `block` with `text` and `style` (see [`TextDraftJob`]).
    /// Never changes bytes, dirty state or undo history.
    pub fn text_edit_draft_job(&self, page: usize, block: usize, text: &str, style: &pdfcraft_edit::BlockStyle) -> Result<TextDraftJob, String> {
        let editor = self.editor.as_ref().ok_or("the document can't be read")?;
        let source = self.text_blocks(page).into_iter().nth(block).ok_or("the paragraph no longer exists")?;
        let unchanged = text == source.editor_text && *style == pdfcraft_edit::BlockStyle::default();
        Ok(TextDraftJob {
            page,
            block,
            text: text.to_owned(),
            style: style.clone(),
            cos: editor.cos.clone(),
            changed: !unchanged,
            bytes: self.bytes.clone(),
            config: self.config.clone(),
            info: self.info.pages.get(page).cloned(),
        })
    }
}

impl TextDraftJob {
    /// The draft's text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Rewrite (when something changed) and measure. Safe to call off the UI thread.
    pub fn run(self) -> Result<TextDraft, String> {
        guard(move || {
            let TextDraftJob { page, block, text, style, cos, changed, bytes, config, info } = self;
            let read = |doc: &pdfcraft_cos::Document| pdfcraft_edit::text_lines(doc, page).map_err(|e| e.to_string());
            let before = read(&cos)?;
            let blocks = pdfcraft_edit::text_blocks(&cos, page).map_err(|e| e.to_string())?;
            let source = blocks.get(block).ok_or("the paragraph no longer exists")?;
            let own: Vec<&str> = source.lines.iter().filter_map(|i| before.get(*i)).map(|l| untagged(&l.base_font)).collect();
            if !changed {
                let lines: Vec<[f64; 4]> = source.lines.iter().filter_map(|i| before.get(*i)).map(|l| l.rect).collect();
                return Ok(TextDraft {
                    page,
                    bytes,
                    config,
                    changed: false,
                    draft_rect: Some(source.rect),
                    source_rect: source.rect,
                    lines,
                    substitutes: Vec::new(),
                    info,
                });
            }
            let cos_before = cos.clone();
            let mut draft = cos;
            pdfcraft_edit::rewrite_block(&mut draft, page, block, Some(&text), &style).map_err(|e| e.to_string())?;
            // The runs the rewrite drew are those not left over from the rest of the page, counted
            // by value (a rewrite may split BT/ET or add fonts; equal labels can repeat).
            type Key = (String, String, [u64; 4], u64, [u64; 3]);
            let key = |l: &pdfcraft_edit::TextLine| -> Key {
                (l.text.clone(), l.font.clone(), l.rect.map(f64::to_bits), l.size.to_bits(), l.color.map(f64::to_bits))
            };
            let mut untouched = std::collections::BTreeMap::<Key, usize>::new();
            for (i, l) in before.iter().enumerate() {
                if !source.lines.contains(&i) {
                    *untouched.entry(key(l)).or_insert(0) += 1;
                }
            }
            let mut lines = Vec::new();
            for l in read(&draft)? {
                if let Some(n) = untouched.get_mut(&key(&l)).filter(|n| **n > 0) {
                    *n -= 1;
                    continue;
                }
                if !l.text.trim().is_empty() {
                    lines.push(l.rect);
                }
            }
            // Fonts the rewrite added to the page for characters the paragraph's own lacked (a
            // line names only its first run's font, so the page's resources are compared).
            let before_fonts = page_fonts(&cos_before, page);
            let mut substitutes: Vec<String> = Vec::new();
            for (name, face) in page_fonts(&draft, page) {
                if !before_fonts.contains_key(&name) && !face.is_empty() && !own.contains(&face.as_str()) && !substitutes.contains(&face) {
                    substitutes.push(face);
                }
            }
            let draft_rect = lines.iter().copied().reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]);
            let bytes = Arc::new(pdfcraft_cos::write_incremental(&draft, &pdfcraft_cos::SaveOptions::default()).map_err(|e| e.to_string())?);
            Ok(TextDraft { page, bytes, config, changed: true, lines, draft_rect, source_rect: source.rect, substitutes, info })
        })?
    }
}

impl TextDraft {
    /// The draft's pixels in `tile` (device pixels at `scale`), or its text layer (`RequestKind::Text`).
    pub fn render(&self, kind: pdfcraft_render::RequestKind, scale: f32, tile: Option<pdfcraft_render::Tile>) -> RenderedPage {
        let mut renderer = PageRenderer::new(self.bytes.clone(), self.config.clone());
        renderer.render(RenderRequest { page: self.page, kind, scale, tile, ..Default::default() })
    }
}

#[cfg(test)]
mod tests {
    use crate::Session;

    #[test]
    fn a_draft_is_the_commit_without_touching_the_document() {
        let mut s = Session::new();
        let bytes = s.create_from_text("Draft", "Hello brave world").unwrap();
        let id = s.open("draft.pdf", None, bytes, None).unwrap();
        let doc = s.get(id).unwrap();
        let (source, generation) = (doc.bytes.clone(), doc.edit_generation());
        let block = doc.text_blocks(0).into_iter().position(|b| b.text.contains("brave")).unwrap();
        let text = doc.text_blocks(0)[block].editor_text.replace("brave", "great");
        // As it stands: nothing rewritten, the paragraph's own runs measured.
        let same = doc.text_edit_draft_job(0, block, &doc.text_blocks(0)[block].editor_text, &Default::default()).unwrap().run().unwrap();
        assert!(!same.changed && same.bytes == source && !same.lines.is_empty());
        // Changed: the file Apply/Save would write.
        let draft = doc.text_edit_draft_job(0, block, &text, &Default::default()).unwrap().run().unwrap();
        assert!(draft.changed && draft.substitutes.is_empty() && draft.draft_rect.is_some());
        assert_eq!(doc.bytes, source);
        assert_eq!(doc.edit_generation(), generation);
        assert!(!doc.dirty && doc.can_undo().is_none());
        let mut check = Session::new();
        let cid = check.open("d.pdf", None, draft.bytes.clone(), None).unwrap();
        s.apply(id, crate::Edit::EditTextBlock { page: 0, block, text, style: Default::default() }).unwrap();
        assert_eq!(check.get(cid).unwrap().text_lines(0), s.get(id).unwrap().text_lines(0));
        // Its pixels and text layer come from the page renderer.
        let px = draft.render(pdfcraft_render::RequestKind::Pixels, 1.0, Some(pdfcraft_render::Tile { x: 0, y: 0, w: 50, h: 40 }));
        assert!(px.error.is_none() && px.width == 50 && px.height == 40);
        let layer = draft.render(pdfcraft_render::RequestKind::Text, 1.0, None);
        assert!(layer.text.is_some_and(|t| t.glyphs.iter().any(|g| g.text == "g")));
    }

    #[test]
    fn a_character_the_font_lacks_names_its_stand_in() {
        let mut s = Session::new();
        let bytes = s.create_from_text("Draft", "Plain words").unwrap();
        let id = s.open("draft.pdf", None, bytes, None).unwrap();
        let doc = s.get(id).unwrap();
        let block = doc.text_blocks(0).into_iter().position(|b| b.text.contains("Plain")).unwrap();
        let text = doc.text_blocks(0)[block].editor_text.replace("Plain", "Plaiж");
        match doc.text_edit_draft_job(0, block, &text, &Default::default()).unwrap().run() {
            Ok(draft) => assert!(!draft.substitutes.is_empty(), "a Cyrillic letter in a standard Latin font is drawn in a fallback"),
            // Without the fallback fonts installed the engine refuses it: the editor says so.
            Err(e) => assert!(!e.is_empty()),
        }
    }
}
