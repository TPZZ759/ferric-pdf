//! How sure recognition was of each word of a page's recognised text, read back from the page.
//!
//! Scan & OCR writes every recognised word inside marked content `/Span << /PCConf c >> BDC …
//! EMC` (`pdfcraft_ocr::text_layer`), where `c` is the word's confidence from 0 to 1. The property
//! is a second-class name other readers ignore, so the text layer stays plain invisible text for
//! them; a reopened document still knows which words are doubtful (Acrobat's "suspects"). The
//! property list may also be named in the page's `/Properties` resources (ISO 32000-2 §14.6.2).
//! Words an edit wrote again (a scan edit, `crate::scan`) are marked sure (`/PCConf 1`).

use pdfcraft_content::Pieces;
use pdfcraft_cos::{Dict, Document, Object};

use crate::EditError;
use crate::text::{ShownWord, content_streams, page_dict, text_lines};

/// The key of the property list holding a recognised word's confidence.
pub const CONFIDENCE_KEY: &[u8] = b"PCConf";

/// Marked-content nesting deeper than this is not followed (the words inside count as having no
/// stored confidence).
const MAX_DEPTH: usize = 256;

/// A word of a page's recognised text and the confidence recognition stored for it.
#[derive(Clone, Debug, PartialEq)]
pub struct RecognizedWord {
    /// Its position among the page's recognised words ([`recognized_words`]), which stays the same
    /// while the page's content does: what [`crate::accept_words`] and [`crate::correct_word`]
    /// take to name it.
    pub index: usize,
    /// Its box in user space, `[x0, y0, x1, y1]`.
    pub rect: [f64; 4],
    /// In logical (reading) order.
    pub text: String,
    /// From 0 to 1.
    pub confidence: f32,
}

/// The confidence a `BDC` operator's property list (inline, or named in `properties`) holds.
fn confidence(doc: &Document, operand: Option<&Object>, properties: &Dict) -> Option<f32> {
    let dict = match operand? {
        Object::Dict(d) => d.clone(),
        Object::Name(n) => properties.get(n).map(|p| doc.resolve(p)).and_then(|p| p.as_dict().cloned())?,
        _ => return None,
    };
    let c = doc.resolve(dict.get(CONFIDENCE_KEY)?).as_f64()?;
    c.is_finite().then(|| c.clamp(0.0, 1.0) as f32)
}

/// A recognised word with where it sits in the page's operators (for the edits of
/// `crate::recognized_accept`).
pub(crate) struct Located {
    pub word: RecognizedWord,
    /// Its line and its place in that line's drawn words ([`crate::text::TextLine::words`]).
    pub line: usize,
    pub drawn: usize,
    /// The drawn word, as [`text_lines`] reads it.
    pub shown: ShownWord,
    /// The marked content operator (`BDC`) holding its confidence.
    pub mark: usize,
}

/// The words of `page` (0-based) that carry a stored confidence, in content order, with the
/// operators they are drawn by.
pub(crate) fn located_words(doc: &Document, page: usize) -> Result<Vec<Located>, EditError> {
    let p = page_dict(doc, page)?;
    let res = p.dict.get(b"Resources").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    let properties = res.get(b"Properties").map(|r| doc.resolve(r)).and_then(|r| r.as_dict().cloned()).unwrap_or_default();
    // Parsed as `text_lines` parses them, so operator numbers match its words'.
    let pieces = Pieces::join(&content_streams(doc, &p.dict).into_iter().map(|(_, d)| d).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    // The confidence in force at each operator, and the operator holding it: the innermost
    // marked content that holds one.
    let mut stack: Vec<Option<(f32, usize)>> = Vec::new();
    let mut deeper = 0usize;
    let mut at: Vec<Option<(f32, usize)>> = Vec::with_capacity(ops.len());
    for (i, op) in ops.iter().enumerate() {
        match op.op.as_slice() {
            b"BMC" | b"BDC" if stack.len() >= MAX_DEPTH => deeper += 1,
            b"BMC" => stack.push(None),
            b"BDC" => stack.push(confidence(doc, op.operands.get(1), &properties).map(|c| (c, i))),
            b"EMC" if deeper > 0 => deeper -= 1,
            b"EMC" => {
                stack.pop();
            }
            _ => {}
        }
        at.push(if deeper > 0 { None } else { stack.iter().rev().find_map(|c| *c) });
    }
    let mut out = Vec::new();
    for (li, line) in text_lines(doc, page)?.into_iter().enumerate() {
        for (wi, w) in line.words.iter().enumerate() {
            let Some(Some((confidence, mark))) = at.get(w.op).copied() else { continue };
            if w.text.trim().is_empty() {
                continue;
            }
            // The quad's corners: where the word starts, where it ends, and its top at the start.
            let [a, b, c] = w.quad;
            let d = [b[0] + c[0] - a[0], b[1] + c[1] - a[1]];
            let xs = [a[0], b[0], c[0], d[0]];
            let ys = [a[1], b[1], c[1], d[1]];
            let rect = [
                xs.iter().copied().fold(f64::INFINITY, f64::min),
                ys.iter().copied().fold(f64::INFINITY, f64::min),
                xs.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                ys.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            ];
            if !rect.iter().all(|v| v.is_finite()) {
                continue;
            }
            let text = if w.text.chars().any(crate::bidi::is_rtl) { crate::bidi::to_logical(&w.text) } else { w.text.clone() };
            let index = out.len();
            out.push(Located { word: RecognizedWord { index, rect, text, confidence }, line: li, drawn: wi, shown: w.clone(), mark });
        }
    }
    Ok(out)
}

/// The words of `page` (0-based) that carry a stored confidence, in content order: the words of
/// PdfCraft's recognised text layer.
pub fn recognized_words(doc: &Document, page: usize) -> Result<Vec<RecognizedWord>, EditError> {
    Ok(located_words(doc, page)?.into_iter().map(|l| l.word).collect())
}

/// The recognised words of `page` read with less confidence than `below` (Acrobat's "suspects";
/// Scan & OCR's threshold is 0.8), worst first.
pub fn ocr_suspects(doc: &Document, page: usize, below: f32) -> Result<Vec<RecognizedWord>, EditError> {
    let mut words: Vec<RecognizedWord> = recognized_words(doc, page)?.into_iter().filter(|w| w.confidence < below).collect();
    words.sort_by(|a, b| a.confidence.total_cmp(&b.confidence));
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-page document whose recognised text layer is `layer`, with property list `/P1`
    /// holding confidence 0.3 in its resources.
    fn page_with(layer: &str) -> Document {
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /Resources << /Properties << /P1 4 0 R >> >> >>".to_string(),
            "<< /PCConf 0.3 >>".to_string(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        let mut doc = Document::open(std::sync::Arc::new(out)).unwrap();
        crate::stamp_invisible_text(&mut doc, 0, "OCR", layer.as_bytes().to_vec(), &[]).unwrap();
        doc
    }

    #[test]
    fn reads_back_the_confidence_of_each_recognised_word() {
        let layer = "/OCR BMC\nBT\n3 Tr\n/Span <</PCConf 0.62>> BDC\n/PCHelv 1 Tf\n20 0 0 10 100 700 Tm (Hello) Tj\nEMC\n/Span <</PCConf 1>> BDC\n20 0 0 10 200 700 Tm (World) Tj\nEMC\n/Span /P1 BDC\n20 0 0 10 100 680 Tm (Named) Tj\nEMC\n20 0 0 10 200 680 Tm (Bare) Tj\nET\nEMC\n";
        let doc = page_with(layer);
        let words = recognized_words(&doc, 0).unwrap();
        let got: Vec<(&str, f32)> = words.iter().map(|w| (w.text.as_str(), w.confidence)).collect();
        // A word outside any property list has no stored confidence.
        assert_eq!(got, [("Hello", 0.62), ("World", 1.0), ("Named", 0.3)]);
        let hello = &words[0];
        assert!(hello.rect[0] >= 99.0 && hello.rect[0] < 101.0 && hello.rect[1] < 700.0 && hello.rect[3] > 705.0, "{:?}", hello.rect);
        let suspects = ocr_suspects(&doc, 0, 0.8).unwrap();
        assert_eq!(suspects.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Named", "Hello"]);
        assert!(matches!(recognized_words(&doc, 3), Err(EditError::NoSuchPage(3))));
    }

    #[test]
    fn hostile_marked_content_never_panics() {
        // Unbalanced, deeply nested and odd property lists.
        let mut layer = String::from("BT\n3 Tr\n/PCHelv 1 Tf\n");
        for _ in 0..1000 {
            layer.push_str("/Span <</PCConf 0.5>> BDC\n");
        }
        layer.push_str(
            "10 0 0 10 50 50 Tm (deep) Tj\nEMC EMC EMC\n/Span <</PCConf (x)>> BDC\n10 0 0 10 50 80 Tm (odd) Tj\nEMC\n/Span /Missing BDC (y) Tj EMC\n",
        );
        layer.push_str("/Span <</PCConf 1e400>> BDC 10 0 0 10 50 110 Tm (huge) Tj EMC\nET\nEMC EMC\n");
        let doc = page_with(&layer);
        let words = recognized_words(&doc, 0).unwrap();
        assert!(words.iter().all(|w| (0.0..=1.0).contains(&w.confidence)), "{words:?}");
        assert!(!words.iter().any(|w| w.text == "odd"));
    }
}
