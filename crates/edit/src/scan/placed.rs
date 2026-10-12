//! The images a scanned page shows: drawn by the page itself or by form XObjects it draws (some
//! scanners and PDF tools wrap the page picture in a form), and writing an edited one back. An
//! image inside forms is written back by copying the forms on the way (copy-on-write: a form other
//! pages, or other places, also draw keeps showing the old picture there) and pointing the page at
//! the copies.

use pdfcraft_content::{Matrix, parse};
use pdfcraft_cos::{Dict, Document, ObjRef, Object};

use crate::EditError;

/// A form on the way to an image: its object and the name the level above draws it by.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Link {
    pub form: ObjRef,
    pub name: Vec<u8>,
}

/// An image a page shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShownImage {
    /// Its box in user space, and its placement (image unit square → user space).
    pub rect: [f64; 4],
    pub matrix: [f64; 6],
    /// Its resource name (in the innermost form's resources, or the page's) and object.
    pub name: Vec<u8>,
    pub object: ObjRef,
    pub width: i64,
    pub height: i64,
    /// The forms it is drawn through, outermost first (empty when the page draws it).
    pub forms: Vec<Link>,
}

/// The images page `page` shows, in drawing order, through forms too (bounded like the text
/// walk: [`crate::text::MAX_FORM_DEPTH`] levels, [`crate::text::MAX_FORM_VISITS`] forms). Images
/// inside a form that borrows its caller's resources are left out (their resource lives a level
/// up, where a copy can't be told apart from the caller's other uses).
pub(crate) fn shown_images(doc: &Document, page: usize) -> Result<Vec<ShownImage>, EditError> {
    struct Walk<'a> {
        doc: &'a Document,
        out: Vec<ShownImage>,
        path: Vec<ObjRef>,
        visits: usize,
    }
    fn walk(w: &mut Walk, data: &[u8], resources: &Dict, ctm: Matrix, forms: &[Link], borrowed: bool) {
        let xo = resources.get(b"XObject").map(|x| w.doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
        let mut ctm = ctm;
        let mut stack = Vec::new();
        for op in parse(data).ops {
            match op.op.as_slice() {
                b"q" => stack.push(ctm),
                b"Q" => ctm = stack.pop().unwrap_or(ctm),
                b"cm" => {
                    if let Some(m) = op.nums::<6>() {
                        ctm = Matrix(m).then(&ctm);
                    }
                }
                b"Do" => {
                    let Some(name) = op.name(0) else { continue };
                    let Some(r) = xo.get(name).and_then(Object::as_ref) else { continue };
                    let obj = w.doc.get(r);
                    let Object::Stream(s) = &*obj else { continue };
                    match s.dict.name(b"Subtype") {
                        Some(b"Image") if !borrowed => {
                            let int = |k: &[u8]| s.dict.get(k).map(|v| w.doc.resolve(v)).and_then(|v| v.as_int()).unwrap_or(0);
                            let rect = ctm.bbox([0.0, 0.0, 1.0, 1.0]);
                            if rect.iter().chain(ctm.0.iter()).all(|v| v.is_finite()) {
                                w.out.push(ShownImage {
                                    rect,
                                    matrix: ctm.0,
                                    name: name.to_vec(),
                                    object: r,
                                    width: int(b"Width"),
                                    height: int(b"Height"),
                                    forms: forms.to_vec(),
                                });
                            }
                        }
                        Some(b"Form") => {
                            let own = s.dict.get(b"Resources").is_some();
                            let Some(form) = crate::text::form_call(w.doc, resources, name, ctm, &w.path, &mut w.visits) else { continue };
                            let mut inner = forms.to_vec();
                            inner.push(Link { form: r, name: name.to_vec() });
                            w.path.push(r);
                            walk(w, &form.data, &form.resources, form.ctm, &inner, borrowed || !own);
                            w.path.pop();
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
    let p = crate::text::page_dict(doc, page)?;
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let mut w = Walk { doc, out: Vec::new(), path: Vec::new(), visits: 0 };
    // The streams are one stream in pieces (§7.8.2).
    let data: Vec<u8> = crate::text::content_streams(doc, &p.dict).into_iter().flat_map(|(_, d)| d.into_iter().chain(*b"\n")).collect();
    walk(&mut w, &data, &res, Matrix::IDENTITY, &[], false);
    Ok(w.out)
}

/// Point the page's resources `res` at `image` in place of `shown`: directly, or through copies
/// of the forms `shown` is drawn through, each copy naming the next (and the last the image).
pub(crate) fn put_image(doc: &mut Document, res: &mut Dict, shown: &ShownImage, image: ObjRef) -> Result<(), EditError> {
    let mut current = (shown.name.clone(), image);
    for link in shown.forms.iter().rev() {
        let obj = doc.get(link.form);
        let Object::Stream(s) = &*obj else { return Err(EditError::Invalid("a form on the way to the scan is not a stream".into())) };
        let mut copy = s.clone();
        let mut fres = s.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
        let mut xo = fres.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
        xo.set(current.0.clone(), Object::Ref(current.1));
        fres.set(b"XObject".to_vec(), Object::Dict(xo));
        copy.dict.set(b"Resources".to_vec(), Object::Dict(fres));
        current = (link.name.clone(), doc.add(Object::Stream(copy)));
    }
    let mut xo = res.get(b"XObject").map(|x| doc.resolve(x)).and_then(|x| x.as_dict().cloned()).unwrap_or_default();
    xo.set(current.0, Object::Ref(current.1));
    res.set(b"XObject".to_vec(), Object::Dict(xo));
    Ok(())
}
