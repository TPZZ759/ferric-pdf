//! Edit text ▸ text drawn by Form XObjects and FreeText annotation appearances.
//!
//! A page often draws its text through forms: `/Fm1 Do` runs the form's own content stream,
//! with its own `/Resources` (or the caller's, for forms without any, ISO 32000-2 §8.10.1),
//! its `/Matrix` and `/BBox` clip, and forms nest. Word and InDesign exports, headers and footers
//! stamped as forms, imported pages and annotation appearances all do this. [`crate::text`] reads
//! and rewrites one page's own content streams; this module makes the same code work on a form.
//!
//! **A form as a virtual page.** Each form a page draws (found by walking the page's content and
//! the forms it draws, depth-first in drawing order, bounded like the reading walk by
//! [`text::MAX_FORM_DEPTH`] and [`text::MAX_FORM_VISITS`]) is presented to the page code as the
//! page itself, in a copy of the document: the page's `/Contents` is the form's stream with
//! `a b c d e f cm` put in front (the form's `/Matrix` times the CTM at its `Do`, so the lines
//! come out in page space), and its `/Resources` the form's effective resources. The page's
//! boxes and everything else stay. [`text::text_lines`], [`text::rewrite_block`] and the rest
//! then run unchanged. A FreeText annotation's normal appearance is one more such form, placed
//! by Algorithm 8.1 (its `/BBox` through its `/Matrix` onto the annotation's `/Rect`).
//!
//! **Numbering.** The page's own lines come first, numbered exactly as [`text::text_lines`]
//! numbers them, then each form's lines in drawing order (a form before the forms it draws,
//! annotations last); paragraphs likewise (the page's, then each form's, never one spanning
//! two). So every existing index into the page's own lines and paragraphs stays valid, and
//! engine, automation and UI numbering agree.
//!
//! **Writing back (copy-on-write).** An edit runs on the virtual page; its new content (minus the
//! `cm` in front) and resources become a *new* form object, as edited page streams do: the form
//! may be drawn by other pages or other places, which keep the old one. The level that drew it
//! (the page's resources, written as the page's own; a parent form, itself copied the same way up
//! to the page; or the annotation's `/AP`) is pointed at the copy. When the level above draws the
//! same name more than once, only this `Do` is renamed to the copy. Objects the edit added (fonts)
//! come along. New text outside the form's `/BBox` would be clipped silently: the box (of the form
//! and of every copied form above it) grows to hold the changed lines, and an annotation's
//! `/Rect` grows with its appearance's box. A FreeText annotation's `/Contents` (and its rich
//! text `/RC`, when the changed words are found there exactly once) follows the edit.

use std::sync::Arc;

use pdfcraft_content::{Matrix, Op, Pieces, parse};
use pdfcraft_cos::{Dict, Document, ObjRef, Object, PdfString, Stream};

use crate::EditError;
use crate::text::{self, BlockStyle, LineEdit, TextBlock, TextEditLayout, TextLine};

/// Most forms (and annotation appearances) with text one page lists lines from.
const MAX_SITES: usize = 256;
/// Most annotations of one page looked at.
const MAX_ANNOTS: usize = 1024;
const HIDDEN: i64 = 2;
const NO_VIEW: i64 = 32;

/// One level of the way from a page (or an annotation) down to a form.
#[derive(Clone, Debug)]
struct Step {
    /// The form drawn.
    obj: ObjRef,
    /// The name the level above draws it by, and that `Do`'s index among the level's operators
    /// (empty and 0 for an annotation's appearance).
    name: Vec<u8>,
    op: usize,
    /// Form space → page space: the form's `/Matrix` times the CTM at the `Do`.
    ctm: Matrix,
    /// The resources inside the form (its own, else the ones it was drawn with).
    resources: Dict,
}

/// A form a page draws that shows text: the forms on the way to it, outermost first (the last
/// is the form itself), and the annotation whose appearance the first is, if any.
#[derive(Clone, Debug)]
pub(crate) struct Site {
    annot: Option<ObjRef>,
    chain: Vec<Step>,
}

impl Site {
    fn leaf(&self) -> Result<&Step, EditError> {
        self.chain.last().ok_or_else(|| EditError::Invalid("the form no longer exists".into()))
    }
}

/// A form presented as the page: the copy of the document where it is, and its lines there.
struct Virtual {
    site: Site,
    work: Document,
    lines: Vec<TextLine>,
}

fn shows_text(ops: &[Op]) -> bool {
    ops.iter().any(|o| matches!(o.op.as_slice(), b"Tj" | b"TJ" | b"'" | b"\""))
}

fn finite(m: &Matrix) -> bool {
    m.0.iter().all(|v| v.is_finite())
}

fn nums(doc: &Document, o: Option<&Object>) -> Option<Vec<f64>> {
    let o = doc.resolve(o?);
    let v: Option<Vec<f64>> = o.as_array()?.iter().map(|x| doc.resolve(x).as_f64()).collect();
    v.filter(|v| v.iter().all(|x| x.is_finite()))
}

fn rect_of(doc: &Document, o: Option<&Object>) -> Option<[f64; 4]> {
    let v = nums(doc, o)?;
    let [a, b, c, d] = <[f64; 4]>::try_from(v).ok()?;
    Some([a.min(c), b.min(d), a.max(c), b.max(d)])
}

fn page_resources(doc: &Document, p: &pdfcraft_model::Page) -> Dict {
    p.dict.get(b"Resources").and_then(|r| doc.dict(r)).unwrap_or_default()
}

/// A page's content streams: each object and its decoded bytes.
type Streams = Vec<(Object, Vec<u8>)>;

/// The page's content streams parsed joined (as [`text::text_lines`] parses them).
fn page_ops(doc: &Document, p: &pdfcraft_model::Page) -> (Streams, Pieces, Vec<Op>) {
    let streams = text::content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    (streams, pieces, ops)
}

/// The forms with text page `page` draws, in drawing order, then its FreeText annotations'
/// appearances.
fn sites(doc: &Document, page: usize) -> Result<Vec<Site>, EditError> {
    crate::memo::kept(&crate::memo::SITES, doc, page, || read_sites(doc, page))
}

fn read_sites(doc: &Document, page: usize) -> Result<Vec<Site>, EditError> {
    struct Walk<'a> {
        doc: &'a Document,
        out: Vec<Site>,
        chain: Vec<Step>,
        visits: usize,
        annot: Option<ObjRef>,
    }
    fn walk(w: &mut Walk, ops: &[Op], resources: &Dict, ctm: Matrix) {
        let mut ctm = ctm;
        let mut stack: Vec<Matrix> = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            match op.op.as_slice() {
                b"q" => stack.push(ctm),
                b"Q" => ctm = stack.pop().unwrap_or(ctm),
                b"cm" => {
                    if let Some(m) = op.nums::<6>() {
                        ctm = Matrix(m).then(&ctm);
                    }
                }
                b"Do" => {
                    if w.out.len() >= MAX_SITES {
                        return;
                    }
                    let Some(name) = op.name(0) else { continue };
                    let path: Vec<ObjRef> = w.chain.iter().map(|s| s.obj).collect();
                    let Some(form) = text::form_call(w.doc, resources, name, ctm, &path, &mut w.visits) else { continue };
                    // A form must be an indirect object to be copied and pointed at.
                    let Some(obj) = form.obj else { continue };
                    if !finite(&form.ctm) {
                        continue;
                    }
                    let inner = parse(&form.data).ops;
                    w.chain.push(Step { obj, name: name.to_vec(), op: i, ctm: form.ctm, resources: form.resources.clone() });
                    if shows_text(&inner) {
                        w.out.push(Site { annot: w.annot, chain: w.chain.clone() });
                    }
                    walk(w, &inner, &form.resources, form.ctm);
                    w.chain.pop();
                }
                _ => {}
            }
        }
    }
    let p = text::page_dict(doc, page)?;
    let res = page_resources(doc, &p);
    let (_, _, ops) = page_ops(doc, &p);
    let mut w = Walk { doc, out: Vec::new(), chain: Vec::new(), visits: 0, annot: None };
    walk(&mut w, &ops, &res, Matrix::IDENTITY);
    // FreeText annotations: their normal appearance is a form placed on the annotation's box.
    let annots = p.dict.get(b"Annots").map(|a| doc.resolve(a)).and_then(|a| a.as_array().cloned()).unwrap_or_default();
    for entry in annots.iter().take(MAX_ANNOTS) {
        if w.out.len() >= MAX_SITES || w.visits >= text::MAX_FORM_VISITS {
            break;
        }
        let Some(annot) = entry.as_ref() else { continue };
        let Some(d) = doc.dict(entry) else { continue };
        let flags = d.get(b"F").and_then(|f| doc.resolve(f).as_int()).unwrap_or(0);
        if d.name(b"Subtype") != Some(b"FreeText") || flags & (HIDDEN | NO_VIEW) != 0 {
            continue;
        }
        let Some(ap) = appearance(doc, &d) else { continue };
        let Object::Stream(s) = &*doc.get(ap) else { continue };
        let Some(rect) = rect_of(doc, d.get(b"Rect")) else { continue };
        let Some(ctm) = placement(doc, &s.dict, rect) else { continue };
        let resources = s.dict.get(b"Resources").and_then(|r| doc.dict(r)).unwrap_or_default();
        let inner = parse(&s.decoded().unwrap_or_default()).ops;
        w.visits = w.visits.saturating_add(1);
        w.annot = Some(annot);
        w.chain = vec![Step { obj: ap, name: Vec::new(), op: 0, ctm, resources: resources.clone() }];
        if shows_text(&inner) {
            w.out.push(Site { annot: Some(annot), chain: w.chain.clone() });
        }
        walk(&mut w, &inner, &resources, ctm);
        w.chain.clear();
    }
    Ok(w.out)
}

/// The appearance stream an annotation shows (`/AP /N`, or the state `/AS` selects).
fn appearance(doc: &Document, d: &Dict) -> Option<ObjRef> {
    let ap = doc.dict(d.get(b"AP")?)?;
    let n = ap.get(b"N")?;
    match n {
        Object::Ref(r) if matches!(&*doc.get(*r), Object::Stream(_)) => Some(*r),
        _ => {
            let state = d.name(b"AS")?;
            doc.dict(n)?.get(state)?.as_ref().filter(|r| matches!(&*doc.get(*r), Object::Stream(_)))
        }
    }
}

/// Form space → page space for an annotation appearance: its `/Matrix`, then Algorithm 8.1's
/// mapping of the transformed `/BBox` onto `rect` (ISO 32000-2 §12.5.5).
fn placement(doc: &Document, form: &Dict, rect: [f64; 4]) -> Option<Matrix> {
    let bbox = rect_of(doc, form.get(b"BBox"))?;
    let m = nums(doc, form.get(b"Matrix")).and_then(|m| <[f64; 6]>::try_from(m).ok()).map_or(Matrix::IDENTITY, Matrix);
    let b = m.bbox(bbox);
    if b[2] - b[0] < 1e-9 || b[3] - b[1] < 1e-9 {
        return None;
    }
    let (sx, sy) = ((rect[2] - rect[0]) / (b[2] - b[0]), (rect[3] - rect[1]) / (b[3] - b[1]));
    let a = Matrix([sx, 0.0, 0.0, sy, rect[0] - b[0] * sx, rect[1] - b[1] * sy]);
    let ctm = m.then(&a);
    finite(&ctm).then_some(ctm)
}

/// The operator put in front of a form's content on its virtual page: its CTM, written with
/// every digit (`pdfcraft_content::num` rounds to four decimals, too coarse for scaled forms).
fn prefix(ctm: &Matrix) -> Vec<u8> {
    let mut v = Vec::new();
    for x in ctm.0 {
        v.extend_from_slice(format!("{} ", if x == 0.0 { 0.0 } else { x }).as_bytes());
    }
    v.extend_from_slice(b"cm\n");
    v
}

/// The document as the page would be if it drew only the form `site` leads to (see the module
/// documentation), and the lines on it.
fn virtualize(doc: &Document, page: usize, site: Site) -> Result<Virtual, EditError> {
    let leaf = site.leaf()?;
    let p = text::page_dict(doc, page)?;
    let Object::Stream(s) = &*doc.get(leaf.obj) else { return Err(EditError::Invalid("the form is not a stream".into())) };
    let data = s.decoded().map_err(|e| EditError::Invalid(format!("the form's content can't be read: {e}")))?;
    let mut dict = s.dict.clone();
    for key in [b"Filter".as_slice(), b"DecodeParms", b"Length", b"DL"] {
        dict.remove(key);
    }
    let mut content = prefix(&leaf.ctm);
    content.extend_from_slice(&data);
    let mut work = doc.clone();
    work.set(leaf.obj, Object::Stream(Stream::from_raw(dict, content)));
    let resources = leaf.resources.clone();
    work.update_dict(p.obj, |d| {
        d.set(b"Contents".to_vec(), Object::Ref(leaf.obj));
        d.set(b"Resources".to_vec(), Object::Dict(resources));
    })?;
    let lines = text::text_lines(&work, page)?;
    Ok(Virtual { site, work, lines })
}

/// The virtual pages of every form with text on `page` (forms that can't be read are left out,
/// the same way every time, so numbering stays stable).
fn virtual_pages(doc: &Document, page: usize, sites: Vec<Site>) -> Vec<Virtual> {
    sites.into_iter().filter_map(|s| virtualize(doc, page, s).ok()).collect()
}

/// Where a form's lines paint on the page: where the page draws the outermost form (annotations
/// paint after all page content).
fn paint_at(doc: &Document, page: usize, sites: &[Virtual]) -> Vec<(usize, usize)> {
    let Ok(p) = text::page_dict(doc, page) else { return vec![(usize::MAX, usize::MAX); sites.len()] };
    let (_, pieces, ops) = page_ops(doc, &p);
    sites
        .iter()
        .map(|v| match (v.site.annot, v.site.chain.first()) {
            (None, Some(step)) => ops.get(step.op).map_or((usize::MAX, usize::MAX), |op| (pieces.pieces_of(op).0, step.op)),
            _ => (usize::MAX, usize::MAX),
        })
        .collect()
}

/// The lines of text on a page (0-based): the page's own ([`text::text_lines`]), then the lines
/// of each form it draws and each FreeText annotation's appearance, in drawing order.
pub fn text_lines(doc: &Document, page: usize) -> Result<Vec<TextLine>, EditError> {
    crate::memo::kept(&crate::memo::PAGE_LINES, doc, page, || read_text_lines(doc, page))
}

fn read_text_lines(doc: &Document, page: usize) -> Result<Vec<TextLine>, EditError> {
    let mut lines = text::text_lines(doc, page)?;
    let sites = sites(doc, page)?;
    if sites.is_empty() {
        return Ok(lines);
    }
    let virtuals = virtual_pages(doc, page, sites);
    for (v, at) in virtuals.iter().zip(paint_at(doc, page, &virtuals)) {
        lines.extend(v.lines.iter().cloned().map(|mut l| {
            l.paint_at(at.0, at.1);
            l
        }));
    }
    Ok(lines)
}

/// The paragraphs on a page (0-based): the page's own ([`text::text_blocks`]), then each form's
/// (see [`text_lines`]). Line indexes refer to [`text_lines`].
pub fn text_blocks(doc: &Document, page: usize) -> Result<Vec<TextBlock>, EditError> {
    crate::memo::kept(&crate::memo::PAGE_BLOCKS, doc, page, || read_text_blocks(doc, page))
}

fn read_text_blocks(doc: &Document, page: usize) -> Result<Vec<TextBlock>, EditError> {
    let mut blocks = text::text_blocks(doc, page)?;
    let sites = sites(doc, page)?;
    if sites.is_empty() {
        return Ok(blocks);
    }
    let mut offset = text::text_lines(doc, page)?.len();
    for v in virtual_pages(doc, page, sites) {
        // The form's lines are numbered in `text_lines` whether or not they group.
        if let Ok(mut own) = text::text_blocks(&v.work, page) {
            for b in &mut own {
                shift(b, offset);
            }
            blocks.extend(own);
        }
        offset = offset.saturating_add(v.lines.len());
    }
    Ok(blocks)
}

/// A form's paragraph renumbered into the page's lines.
fn shift(b: &mut TextBlock, offset: usize) {
    for i in b.lines.iter_mut().chain(b.rows.iter_mut().flatten()).chain(b.spans.iter_mut().map(|(_, i)| i)) {
        *i = i.saturating_add(offset);
    }
}

/// The form that line `line` of [`text_lines`] is in, and its index there; `None` for the page's
/// own lines.
fn locate_line(doc: &Document, page: usize, line: usize) -> Result<Option<(Virtual, usize)>, EditError> {
    let sites = sites(doc, page)?;
    if sites.is_empty() {
        return Ok(None);
    }
    let own = text::text_lines(doc, page)?.len();
    let Some(mut rest) = line.checked_sub(own) else { return Ok(None) };
    for site in sites {
        let Ok(v) = virtualize(doc, page, site) else { continue };
        if rest < v.lines.len() {
            return Ok(Some((v, rest)));
        }
        rest -= v.lines.len();
    }
    Err(EditError::Invalid(format!("page {} has no line {}", page + 1, line.saturating_add(1))))
}

/// The form that paragraph `block` of [`text_blocks`] is in, and its index there.
fn locate_block(doc: &Document, page: usize, block: usize) -> Result<Option<(Virtual, usize)>, EditError> {
    let sites = sites(doc, page)?;
    if sites.is_empty() {
        return Ok(None);
    }
    let own = text::text_blocks(doc, page)?.len();
    let Some(mut rest) = block.checked_sub(own) else { return Ok(None) };
    for site in sites {
        let Ok(v) = virtualize(doc, page, site) else { continue };
        let Ok(blocks) = text::text_blocks(&v.work, page) else { continue };
        if rest < blocks.len() {
            return Ok(Some((v, rest)));
        }
        rest -= blocks.len();
    }
    Err(EditError::Invalid(format!("page {} has no paragraph {}", page + 1, block.saturating_add(1))))
}

/// Run `edit` on a form's virtual page and write the result back into `doc`.
fn edit_in<T>(doc: &mut Document, page: usize, mut v: Virtual, edit: impl FnOnce(&mut Document) -> Result<T, EditError>) -> Result<T, EditError> {
    let out = edit(&mut v.work)?;
    commit(doc, page, &v)?;
    Ok(out)
}

/// Replace the text of line `line` (an index into [`text_lines`]), in the page's content or in
/// the form that draws it. See [`text::replace_line`].
pub fn replace_line(doc: &mut Document, page: usize, line: usize, text: &str) -> Result<LineEdit, EditError> {
    match locate_line(doc, page, line)? {
        None => {
            crate::scan::check_shown(doc, page, &[line])?;
            text::replace_line(doc, page, line, text)
        }
        Some((v, local)) => edit_in(doc, page, v, |w| text::replace_line(w, page, local, text)),
    }
}

/// Replace word `word` of line `line` (an index into [`text_lines`]). See [`text::replace_word`].
pub fn replace_word(doc: &mut Document, page: usize, line: usize, word: usize, text: &str) -> Result<LineEdit, EditError> {
    match locate_line(doc, page, line)? {
        None => {
            crate::scan::check_shown(doc, page, &[line])?;
            text::replace_word(doc, page, line, word, text)
        }
        Some((v, local)) => edit_in(doc, page, v, |w| text::replace_word(w, page, local, word, text)),
    }
}

/// Replace paragraph `block` (an index into [`text_blocks`]) with `text`. See [`text::replace_block`].
pub fn replace_block(doc: &mut Document, page: usize, block: usize, text: &str) -> Result<LineEdit, EditError> {
    rewrite_block(doc, page, block, Some(text), &BlockStyle::default())
}

/// Rewrite paragraph `block` (an index into [`text_blocks`]). See [`text::rewrite_block`].
pub fn rewrite_block(doc: &mut Document, page: usize, block: usize, text: Option<&str>, style: &BlockStyle) -> Result<LineEdit, EditError> {
    match locate_block(doc, page, block)? {
        None => {
            let lines = text::text_blocks(doc, page)?.get(block).map(|b| b.lines.clone()).unwrap_or_default();
            crate::scan::check_shown(doc, page, &lines)?;
            text::rewrite_block(doc, page, block, text, style)
        }
        Some((v, local)) => edit_in(doc, page, v, |w| text::rewrite_block(w, page, local, text, style)),
    }
}

/// Remove a paragraph's glyphs for the editor's background (call on a clone). See
/// [`text::clear_block`].
pub fn clear_block(doc: &mut Document, page: usize, block: usize) -> Result<(), EditError> {
    match locate_block(doc, page, block)? {
        None => text::clear_block(doc, page, block),
        Some((v, local)) => edit_in(doc, page, v, |w| text::clear_block(w, page, local)),
    }
}

/// Draft bounds for paragraph `block` (an index into [`text_blocks`]). See
/// [`text::text_edit_layout`].
pub fn text_edit_layout(doc: &Document, page: usize, block: usize, text: &str, style: &BlockStyle) -> Result<TextEditLayout, EditError> {
    match locate_block(doc, page, block)? {
        None => text::text_edit_layout(doc, page, block, text, style),
        Some((v, local)) => text::text_edit_layout(&v.work, page, local, text, style),
    }
}

fn changed_structure() -> EditError {
    EditError::Invalid("editing text in this form needs a change Edit text can't write into a form yet".into())
}

/// Write an edit made on a form's virtual page back into `doc` (see the module documentation).
fn commit(doc: &mut Document, page: usize, v: &Virtual) -> Result<(), EditError> {
    let leaf = v.site.leaf()?;
    let work = &v.work;
    let wp = text::page_dict(work, page)?;
    let new_res = wp.dict.get(b"Resources").and_then(|r| work.dict(r)).unwrap_or_default();
    let new_ref = match wp.dict.get(b"Contents") {
        Some(Object::Ref(r)) => *r,
        _ => return Err(changed_structure()),
    };
    if new_ref == leaf.obj && new_res == leaf.resources {
        return Ok(());
    }
    // The form's new content, without the CTM put in front of it.
    let Object::Stream(edited) = &*work.get(new_ref) else { return Err(changed_structure()) };
    let data = edited.decoded().map_err(|e| EditError::Invalid(e.to_string()))?;
    let head = prefix(&leaf.ctm);
    let data = data.strip_prefix(head.as_slice()).ok_or_else(changed_structure)?.to_vec();
    let p = text::page_dict(doc, page)?;
    // Objects the edit added or changed (fonts, glyph programs) come along; the page and the
    // form as the virtual page saw them don't.
    let skip = [p.obj.num, leaf.obj.num, new_ref.num];
    for num in work.modified_objects() {
        if skip.contains(&num) {
            continue;
        }
        let r = ObjRef::new(num, work.generation(num));
        let obj = work.get(r);
        if matches!(*obj, Object::Null) || doc.is_edited(num) && Arc::ptr_eq(&doc.get(ObjRef::new(num, doc.generation(num))), &obj) {
            continue;
        }
        doc.set(r, (*obj).clone());
    }
    // Where the changed lines are, for growing the clip boxes on the way.
    let after = text::text_lines(work, page)?;
    let quads = changed_quads(&v.lines, &after);
    // The edited form, as a new object.
    let Object::Stream(original) = &*doc.get(leaf.obj) else { return Err(EditError::Invalid("the form is not a stream".into())) };
    let mut dict = original.dict.clone();
    dict.remove(b"Length");
    dict.remove(b"DL");
    if new_res != leaf.resources {
        dict.set(b"Resources".to_vec(), Object::Dict(new_res));
    }
    let mut grown = grow_bbox(doc, &mut dict, &leaf.ctm, &quads);
    let leaf_ref = if new_ref == leaf.obj { doc.add(Object::Null) } else { new_ref };
    retarget_self(doc, &mut dict, leaf.obj, leaf_ref);
    doc.set(leaf_ref, Object::Stream(Stream::flate(dict, &data)));
    // Point the level above at the copy, copying the forms on the way up.
    let mut child = leaf_ref;
    for k in (1..v.site.chain.len()).rev() {
        let (Some(owner), Some(step)) = (v.site.chain.get(k - 1), v.site.chain.get(k)) else { break };
        (child, grown) = copy_owner(doc, owner, step, child, &quads)?;
    }
    let first = v.site.chain.first().ok_or_else(changed_structure)?;
    match v.site.annot {
        // `grown` is now the outermost form's: the annotation's appearance.
        Some(annot) => set_appearance(doc, annot, first, child, grown, &join_lines(&v.lines), &join_lines(&after)),
        None => bind_in_page(doc, page, first, child),
    }
}

fn join_lines(lines: &[TextLine]) -> String {
    lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
}

/// The corners (page space) of the words of `after`'s lines that aren't in `before`.
fn changed_quads(before: &[TextLine], after: &[TextLine]) -> Vec<[f64; 2]> {
    let key = |l: &TextLine| (l.text.clone(), l.rect.map(f64::to_bits));
    let mut old = std::collections::BTreeMap::new();
    for l in before {
        *old.entry(key(l)).or_insert(0_usize) += 1;
    }
    let mut out = Vec::new();
    for l in after {
        if let Some(n) = old.get_mut(&key(l))
            && *n > 0
        {
            *n -= 1;
            continue;
        }
        for w in &l.words {
            let [bl, br, tl] = w.quad;
            out.extend([bl, br, tl, [br[0] + tl[0] - bl[0], br[1] + tl[1] - bl[1]]]);
        }
        if l.words.is_empty() {
            let r = l.rect;
            out.extend([[r[0], r[1]], [r[2], r[1]], [r[0], r[3]], [r[2], r[3]]]);
        }
    }
    out.retain(|p| p[0].is_finite() && p[1].is_finite());
    out
}

/// Grow `form`'s `/BBox` so the points `quads` (page space; the form drawn with `ctm`) aren't
/// clipped. Returns the new box when it grew.
fn grow_bbox(doc: &Document, form: &mut Dict, ctm: &Matrix, quads: &[[f64; 2]]) -> Option<[f64; 4]> {
    if quads.is_empty() {
        return None;
    }
    let bbox = rect_of(doc, form.get(b"BBox"))?;
    let inv = ctm.invert()?;
    // A point of page space in form units (the inverse's scale).
    let unit = (inv.0[0] * inv.0[3] - inv.0[1] * inv.0[2]).abs().sqrt();
    if !unit.is_finite() || unit <= 0.0 {
        return None;
    }
    let mut r = bbox;
    for p in quads {
        let (x, y) = inv.apply(p[0], p[1]);
        r = [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)];
    }
    let tol = 0.5 * unit;
    if r[0] >= bbox[0] - tol && r[1] >= bbox[1] - tol && r[2] <= bbox[2] + tol && r[3] <= bbox[3] + tol {
        return None;
    }
    // A point of room on each side that grew, for glyphs reaching past the font's ascent.
    let pad = unit;
    let grown = [
        if r[0] < bbox[0] - tol { r[0] - pad } else { bbox[0] },
        if r[1] < bbox[1] - tol { r[1] - pad } else { bbox[1] },
        if r[2] > bbox[2] + tol { r[2] + pad } else { bbox[2] },
        if r[3] > bbox[3] + tol { r[3] + pad } else { bbox[3] },
    ];
    if !grown.iter().all(|v| v.is_finite()) {
        return None;
    }
    form.set(b"BBox".to_vec(), Object::Array(grown.iter().map(|v| Object::Real(*v)).collect()));
    Some(grown)
}

/// A copy of a form that draws itself (through its own resources) draws the copy.
fn retarget_self(doc: &Document, form: &mut Dict, original: ObjRef, copy: ObjRef) {
    let Some(mut resources) = form.get(b"Resources").and_then(|r| doc.dict(r)) else { return };
    let Some(mut xobjects) = resources.get(b"XObject").and_then(|x| doc.dict(x)) else { return };
    let names: Vec<Vec<u8>> = xobjects.iter().filter(|(_, v)| v.as_ref() == Some(original)).map(|(k, _)| k.clone()).collect();
    if names.is_empty() {
        return;
    }
    for name in names {
        xobjects.set(name, Object::Ref(copy));
    }
    resources.set(b"XObject".to_vec(), Object::Dict(xobjects));
    form.set(b"Resources".to_vec(), Object::Dict(resources));
}

/// An XObject name not in `xobjects`.
fn fresh_name(xobjects: &Dict) -> Vec<u8> {
    (0..u32::MAX).map(|n| format!("PCFm{n}").into_bytes()).find(|n| !xobjects.contains(n)).unwrap_or_else(|| b"PCFm".to_vec())
}

/// How many `Do`s in `ops` draw `name`.
fn draws(ops: &[Op], name: &[u8]) -> usize {
    ops.iter().filter(|o| o.is("Do") && o.name(0) == Some(name)).count()
}

/// The operators of `ops` with `Do` number `at` drawing `name` instead.
fn renamed(pieces: &Pieces, ops: &[Op], at: usize, name: &[u8]) -> Vec<Vec<u8>> {
    text::splice(pieces, ops, |i| if i == at { (vec![Op::new("Do", vec![Object::Name(name.to_vec())])], false) } else { (Vec::new(), true) })
}

/// Bind `name` (or, when `ops` draws it more than once, a fresh name for `Do` number `at`) to
/// `child` in `resources`. Returns the name bound when the `Do` must be renamed.
fn bind(doc: &Document, resources: &mut Dict, step: &Step, ops: &[Op], child: ObjRef) -> Result<Option<Vec<u8>>, EditError> {
    let mut xobjects = resources.get(b"XObject").and_then(|x| doc.dict(x)).unwrap_or_default();
    if xobjects.get(&step.name).and_then(Object::as_ref) != Some(step.obj)
        || ops.get(step.op).is_none_or(|o| !o.is("Do") || o.name(0) != Some(&step.name))
    {
        return Err(EditError::Invalid("the content drawing the form changed".into()));
    }
    let rename = (draws(ops, &step.name) > 1).then(|| fresh_name(&xobjects));
    xobjects.set(rename.clone().unwrap_or_else(|| step.name.clone()), Object::Ref(child));
    resources.set(b"XObject".to_vec(), Object::Dict(xobjects));
    Ok(rename)
}

/// A copy of form `owner` drawing `child` in place of `step`'s form, and its `/BBox` when it grew
/// for `quads`.
fn copy_owner(doc: &mut Document, owner: &Step, step: &Step, child: ObjRef, quads: &[[f64; 2]]) -> Result<(ObjRef, Option<[f64; 4]>), EditError> {
    let Object::Stream(s) = &*doc.get(owner.obj) else { return Err(EditError::Invalid("a form on the way is not a stream".into())) };
    let mut data = s.decoded().map_err(|e| EditError::Invalid(e.to_string()))?;
    let mut dict = s.dict.clone();
    dict.remove(b"Length");
    dict.remove(b"DL");
    let mut resources = owner.resources.clone();
    let pieces = Pieces::join(&[data.as_slice()]);
    let ops = pieces.parse().ops;
    if let Some(name) = bind(doc, &mut resources, step, &ops, child)? {
        data = renamed(&pieces, &ops, step.op, &name).into_iter().next().unwrap_or(data);
    }
    dict.set(b"Resources".to_vec(), Object::Dict(resources));
    let grown = grow_bbox(doc, &mut dict, &owner.ctm, quads);
    let copy = doc.add(Object::Null);
    retarget_self(doc, &mut dict, owner.obj, copy);
    doc.set(copy, Object::Stream(Stream::flate(dict, &data)));
    Ok((copy, grown))
}

/// Point the page at `child` in place of the form `step` draws.
fn bind_in_page(doc: &mut Document, page: usize, step: &Step, child: ObjRef) -> Result<(), EditError> {
    let p = text::page_dict(doc, page)?;
    let mut resources = page_resources(doc, &p);
    let (streams, pieces, ops) = page_ops(doc, &p);
    let rename = bind(doc, &mut resources, step, &ops, child)?;
    let contents = rename.map(|name| {
        let data = renamed(&pieces, &ops, step.op, &name);
        text::rewritten_contents(doc, &streams, data)
    });
    doc.update_dict(p.obj, |d| {
        d.set(b"Resources".to_vec(), Object::Dict(resources));
        if let Some(c) = contents {
            d.set(b"Contents".to_vec(), c);
        }
    })?;
    Ok(())
}

/// Point annotation `annot` at the appearance `child` in place of `step`'s; grow its `/Rect`
/// with the appearance's box, and make its `/Contents` (and `/RC`) read the edited text.
fn set_appearance(
    doc: &mut Document,
    annot: ObjRef,
    step: &Step,
    child: ObjRef,
    grown: Option<[f64; 4]>,
    before: &str,
    after: &str,
) -> Result<(), EditError> {
    let d = doc.dict(&Object::Ref(annot)).ok_or_else(|| EditError::Invalid("the annotation no longer exists".into()))?;
    let mut ap = d.get(b"AP").and_then(|a| doc.dict(a)).unwrap_or_default();
    match ap.get(b"N") {
        Some(Object::Ref(r)) if *r == step.obj => ap.set(b"N".to_vec(), Object::Ref(child)),
        Some(n) => {
            let mut states = doc.dict(n).ok_or_else(|| EditError::Invalid("the annotation's appearance changed".into()))?;
            let state = d.name(b"AS").map(<[u8]>::to_vec).ok_or_else(|| EditError::Invalid("the annotation's appearance changed".into()))?;
            if states.get(&state).and_then(Object::as_ref) != Some(step.obj) {
                return Err(EditError::Invalid("the annotation's appearance changed".into()));
            }
            states.set(state, Object::Ref(child));
            ap.set(b"N".to_vec(), Object::Dict(states));
        }
        None => return Err(EditError::Invalid("the annotation's appearance changed".into())),
    }
    let rect = grown.map(|b| step.ctm.bbox(b)).filter(|r| r.iter().all(|v| v.is_finite()));
    let contents = d.get(b"Contents").map(|c| doc.resolve(c)).and_then(|c| match &*c {
        Object::String(s) => Some(s.to_text()),
        _ => None,
    });
    let new_contents = contents.map(|c| replace_changed(&c, before, after).unwrap_or_else(|| after.to_string()));
    let rc = d.get(b"RC").map(|c| doc.resolve(c)).and_then(|c| match &*c {
        Object::String(s) => Some(s.to_text()),
        _ => None,
    });
    let new_rc = rc.and_then(|rc| replace_changed(&rc, &xml_escape(before), &xml_escape(after)));
    doc.update_dict(annot, |d| {
        d.set(b"AP".to_vec(), Object::Dict(ap));
        if let Some(r) = rect {
            d.set(b"Rect".to_vec(), Object::Array(r.iter().map(|v| Object::Real(*v)).collect()));
        }
        if let Some(c) = new_contents {
            d.set(b"Contents".to_vec(), Object::String(PdfString::text(&c)));
        }
        if let Some(rc) = new_rc {
            d.set(b"RC".to_vec(), Object::String(PdfString::text(&rc)));
        }
    })?;
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// `hay` with the words that differ between `before` and `after` changed, when `hay` holds
/// them exactly once.
fn replace_changed(hay: &str, before: &str, after: &str) -> Option<String> {
    let (b, a): (Vec<char>, Vec<char>) = (before.chars().collect(), after.chars().collect());
    let mut start = b.iter().zip(&a).take_while(|(x, y)| x == y).count();
    let max_end = b.len().min(a.len()).saturating_sub(start);
    let mut end = b.iter().rev().zip(a.iter().rev()).take(max_end).take_while(|(x, y)| x == y).count();
    // Whole words.
    while start > 0 && b.get(start - 1).is_some_and(|c| !c.is_whitespace()) {
        start -= 1;
    }
    while end > 0 && b.get(b.len() - end).is_some_and(|c| !c.is_whitespace()) {
        end -= 1;
    }
    let old: String = b.get(start..b.len().saturating_sub(end))?.iter().collect();
    let new: String = a.get(start..a.len().saturating_sub(end))?.iter().collect();
    if old.trim().is_empty() || hay.matches(old.as_str()).count() != 1 {
        return None;
    }
    Some(hay.replacen(old.as_str(), &new, 1))
}

#[cfg(test)]
#[path = "tests/forms.rs"]
mod tests;
