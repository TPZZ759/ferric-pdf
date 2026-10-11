//! Export a PDF ▸ exact layout: what a page draws besides its upright text. Writers that keep a
//! page's layout (PowerPoint, Word's exact-layout mode) place the upright text as editable
//! boxes over a picture of everything else; [`hide_upright_text`] makes the copy that picture is
//! rendered from. Rotated text (a diagonal "DRAFT" watermark, a vertical margin note) stays in
//! the picture, where it can't push the editable text around.

use std::collections::HashSet;

use pdfcraft_content::{Matrix, Op, Pieces, parse, serialize_ops};
use pdfcraft_cos::{Dict, Document, ObjRef, Object, Stream};

use crate::EditError;

/// How deep form XObjects are followed.
const MAX_DEPTH: usize = 12;
/// Most form XObjects rewritten for one document.
const MAX_FORMS: usize = 4096;

/// Whether `m` (text space or a CTM) draws upright: no rotation, skew or mirroring to speak of.
pub fn upright(m: &[f64; 6]) -> bool {
    let [a, b, c, d, ..] = *m;
    a > 0.0 && d > 0.0 && b.abs() <= a * 0.05 && c.abs() <= d * 0.05
}

/// A text rendering mode that draws nothing: fill and stroke modes become invisible (3), clipping
/// modes clip only (7).
fn hidden_mode(mode: i64) -> i64 {
    if (4..=7).contains(&mode) { 7 } else { 3 }
}

fn number(o: &Object) -> Option<f64> {
    o.as_f64().filter(|v| v.is_finite())
}

fn matrix(ops: &[Object]) -> Option<Matrix> {
    let v: Vec<f64> = ops.iter().filter_map(number).collect();
    <[f64; 6]>::try_from(v).ok().map(Matrix)
}

/// The operators of a content stream with its upright text objects drawn invisibly: each such
/// `BT … ET` gets an invisible rendering mode (its own `Tr`s are made invisible too) and the mode
/// the stream had is set again after it, so text drawn later is unaffected. `ctm` is the matrix
/// the stream starts with. Also returns the form XObjects it draws, with the CTM at each `Do`.
fn hide_in(ops: Vec<Op>, ctm: Matrix) -> (Vec<Op>, Vec<(Vec<u8>, Matrix)>) {
    let mut out = Vec::with_capacity(ops.len() + 8);
    let mut forms = Vec::new();
    let mut ctm = ctm;
    let mut stack: Vec<(Matrix, i64)> = Vec::new();
    let mut mode = 0i64;
    // The open text object: its operators so far, whether it is upright, whether it set a text
    // matrix, and the rendering mode when it began. Writers often flip the CTM (y down) and flip
    // each text matrix back, so uprightness is that of the text matrix and CTM together.
    let mut text: Option<(Vec<Op>, bool, bool, i64)> = None;
    for op in ops {
        if let Some((buf, up, set_tm, _)) = text.as_mut() {
            if op.is("Tm")
                && let Some(m) = matrix(&op.operands)
            {
                *up &= upright(&m.then(&ctm).0);
                *set_tm = true;
            }
            if op.is("Tr")
                && let Some(n) = op.operands.first().and_then(number)
            {
                mode = n as i64;
            }
            if !op.is("ET") {
                buf.push(op);
                continue;
            }
            let Some((buf, up, set_tm, start_mode)) = text.take() else { continue };
            // Without a `Tm` the text matrix is the identity: the CTM alone decides.
            if up && (set_tm || upright(&ctm.0)) {
                out.push(Op::new("BT", Vec::new()));
                out.push(Op::new("Tr", vec![Object::Int(hidden_mode(start_mode))]));
                for o in buf.into_iter().skip(1) {
                    if o.is("Tr") {
                        let n = o.operands.first().and_then(number).map_or(0, |n| n as i64);
                        out.push(Op::new("Tr", vec![Object::Int(hidden_mode(n))]));
                    } else {
                        out.push(o);
                    }
                }
                out.push(op);
                out.push(Op::new("Tr", vec![Object::Int(mode)]));
            } else {
                out.extend(buf);
                out.push(op);
            }
            continue;
        }
        match op.op.as_slice() {
            b"q" => stack.push((ctm, mode)),
            b"Q" => {
                if let Some((m, t)) = stack.pop() {
                    ctm = m;
                    mode = t;
                }
            }
            b"cm" => {
                if let Some(m) = matrix(&op.operands) {
                    ctm = m.then(&ctm);
                }
            }
            b"Tr" => {
                if let Some(n) = op.operands.first().and_then(number) {
                    mode = n as i64;
                }
            }
            b"Do" => {
                if let Some(Object::Name(n)) = op.operands.first() {
                    forms.push((n.clone(), ctm));
                }
            }
            b"BT" => {
                text = Some((vec![op], true, false, mode));
                continue;
            }
            _ => {}
        }
        out.push(op);
    }
    // An unterminated text object is kept as it was.
    if let Some((buf, _, _, _)) = text {
        out.extend(buf);
    }
    (out, forms)
}

/// The form XObject `name` in `resources`: its reference, decoded content, resources and matrix.
fn form(doc: &Document, resources: &Dict, name: &[u8]) -> Option<(ObjRef, Vec<u8>, Dict, Matrix, Dict)> {
    let xobjects = resources.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned())?;
    let o = xobjects.get(name)?;
    let r = o.as_ref()?;
    let Object::Stream(s) = &*doc.resolve(o) else { return None };
    if s.dict.name(b"Subtype") != Some(b"Form") {
        return None;
    }
    let m = s.dict.get(b"Matrix").map(|m| doc.resolve(m)).and_then(|m| matrix(m.as_array()?)).unwrap_or(Matrix::IDENTITY);
    let own = s.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_else(|| resources.clone());
    Some((r, s.decoded().ok()?, own, m, s.dict.clone()))
}

/// Draw the upright text of pages `only` (0-based) invisibly (see the module docs), in this copy
/// of a document: page content and the form XObjects it draws. Images, vector graphics and
/// rotated text stay.
pub fn hide_upright_text(doc: &mut Document, only: &[usize]) -> Result<(), EditError> {
    let pages = pdfcraft_model::pages(doc);
    let mut done: HashSet<ObjRef> = HashSet::new();
    for (index, page) in pages.into_iter().enumerate() {
        if !only.contains(&index) {
            continue;
        }
        let list: Vec<Object> = match page.dict.get(b"Contents") {
            None => continue,
            Some(c) => match &*doc.resolve(c) {
                Object::Array(a) => a.clone(),
                _ => vec![c.clone()],
            },
        };
        let data: Vec<Vec<u8>> = list
            .iter()
            .map(|o| match &*doc.resolve(o) {
                Object::Stream(s) => s.decoded().unwrap_or_default(),
                _ => Vec::new(),
            })
            .collect();
        let ops = Pieces::join(&data.iter().map(Vec::as_slice).collect::<Vec<_>>()).parse().ops;
        let (ops, forms) = hide_in(ops, Matrix::IDENTITY);
        let content = doc.add(Object::Stream(Stream::flate(Dict::new(), &serialize_ops(&ops))));
        doc.update_dict(page.obj, |d| d.set(b"Contents".to_vec(), Object::Ref(content)))?;
        let resources = page.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
        let mut queue: Vec<(Dict, Vec<u8>, Matrix, usize)> = forms.into_iter().map(|(n, m)| (resources.clone(), n, m, 1)).collect();
        while let Some((res, name, ctm, depth)) = queue.pop() {
            if depth > MAX_DEPTH || done.len() >= MAX_FORMS {
                continue;
            }
            let Some((r, data, own, m, dict)) = form(doc, &res, &name) else { continue };
            if !done.insert(r) {
                continue;
            }
            let (ops, inner) = hide_in(parse(&data).ops, m.then(&ctm));
            let mut dict = dict;
            for key in [&b"Filter"[..], b"DecodeParms", b"Length"] {
                dict.remove(key);
            }
            doc.set(r, Object::Stream(Stream::flate(dict, &serialize_ops(&ops))));
            queue.extend(inner.into_iter().map(|(n, c)| (own.clone(), n, c, depth + 1)));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ops(s: &str) -> Vec<Op> {
        parse(s.as_bytes()).ops
    }

    fn text(ops: &[Op]) -> String {
        String::from_utf8_lossy(&serialize_ops(ops)).into_owned()
    }

    #[test]
    fn upright_text_is_drawn_invisibly_and_the_mode_is_restored() {
        let (out, _) = hide_in(ops("BT /F1 12 Tf 72 700 Td (Hi) Tj ET 0 0 m 10 10 l S"), Matrix::IDENTITY);
        let s = text(&out);
        assert!(s.contains("BT\n3 Tr") || s.contains("BT 3 Tr"), "{s}");
        assert!(s.contains("ET") && s.trim_end().contains("0 Tr"), "{s}");
        assert!(s.contains("(Hi) Tj") && s.contains("10 10 l"), "{s}");
    }

    #[test]
    fn rotated_text_and_clipping_keep_their_ink_or_their_clip() {
        // A watermark turned 45°: left as it is.
        let watermark = "BT /F1 60 Tf 0.707 0.707 -0.707 0.707 200 300 Tm (DRAFT) Tj ET";
        let (out, _) = hide_in(ops(watermark), Matrix::IDENTITY);
        assert!(!text(&out).contains("3 Tr"), "{}", text(&out));
        // Under a rotating CTM too.
        let (out, _) = hide_in(ops("q 0 1 -1 0 300 0 cm BT (Side) Tj ET Q"), Matrix::IDENTITY);
        assert!(!text(&out).contains("3 Tr"));
        // Text used as a clip keeps clipping, without ink.
        let (out, _) = hide_in(ops("BT 7 Tr (Clip) Tj ET"), Matrix::IDENTITY);
        assert!(text(&out).contains("7 Tr"), "{}", text(&out));
        // Inside the text object the clip mode clips only; after it the stream's mode is back.
        let (out, _) = hide_in(ops("BT 4 Tr (Clip) Tj ET"), Matrix::IDENTITY);
        let s = text(&out);
        let inside = &s[..s.find("ET").unwrap_or(s.len())];
        assert!(inside.contains("7 Tr") && !inside.contains("4 Tr") && s.trim_end().ends_with("4 Tr"), "{s}");
    }

    #[test]
    fn a_flipped_ctm_with_flipped_text_matrices_is_upright() {
        // Chrome: y flipped by the CTM, and back by every text matrix.
        let (out, _) = hide_in(ops("1 0 0 -1 0 792 cm BT 1 0 0 -1 72 100 Tm (Hi) Tj ET"), Matrix::IDENTITY);
        assert!(text(&out).contains("3 Tr"), "{}", text(&out));
        // A flipped CTM with no text matrix draws mirrored text: not upright.
        let (out, _) = hide_in(ops("1 0 0 -1 0 792 cm BT (Hi) Tj ET"), Matrix::IDENTITY);
        assert!(!text(&out).contains("3 Tr"), "{}", text(&out));
    }

    #[test]
    fn forms_drawn_are_listed_with_their_matrix() {
        let (_, forms) = hide_in(ops("q 2 0 0 2 10 10 cm /Fm1 Do Q /Fm2 Do"), Matrix::IDENTITY);
        assert_eq!(forms.len(), 2);
        assert_eq!(forms[0].0, b"Fm1".to_vec());
        assert_eq!(forms[0].1.0, [2.0, 0.0, 0.0, 2.0, 10.0, 10.0]);
        assert_eq!(forms[1].1.0, Matrix::IDENTITY.0);
    }

    #[test]
    fn unterminated_text_objects_are_kept() {
        let (out, _) = hide_in(ops("BT (Hi) Tj"), Matrix::IDENTITY);
        assert!(text(&out).contains("(Hi) Tj") && !text(&out).contains("3 Tr"));
    }
}
