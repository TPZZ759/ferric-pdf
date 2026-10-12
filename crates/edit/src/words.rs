//! Where each word of a line sits, for an editor that picks one word (a word on a scan is edited
//! on its own with [`crate::replace_word`]).

use crate::text::{TextLine, word_groups};

/// One word of a line: its text and its box.
#[derive(Clone, Debug, PartialEq)]
pub struct WordBox {
    /// The word as drawn (its pieces joined).
    pub text: String,
    /// The box's corners in user space, along the line's own axes: start-bottom, end-bottom,
    /// end-top, start-top (from the font's descent to its ascent).
    pub quad: [[f64; 2]; 4],
}

/// The words of `line`, numbered as [`crate::replace_word`] numbers them on a scanned line (a
/// word may be drawn in several pieces). Empty when the line has no drawn words.
pub fn word_boxes(line: &TextLine) -> Vec<WordBox> {
    let (a, u) = (line.advance_axis, line.up_axis);
    let det = a[0] * u[1] - a[1] * u[0];
    // Coordinates along the line's (possibly oblique) axes; degenerate axes fall back to x/y.
    let coords = |p: [f64; 2]| -> (f64, f64) {
        if det.abs() > 0.05 { ((p[0] * u[1] - p[1] * u[0]) / det, (a[0] * p[1] - a[1] * p[0]) / det) } else { (p[0], p[1]) }
    };
    let point = |s: f64, t: f64| -> [f64; 2] { if det.abs() > 0.05 { [a[0] * s + u[0] * t, a[1] * s + u[1] * t] } else { [s, t] } };
    let mut out = Vec::new();
    for group in word_groups(line) {
        let Some(pieces) = line.words.get(group) else { continue };
        let mut text = String::new();
        let (mut s0, mut s1, mut t0, mut t1) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
        for w in pieces {
            text.push_str(w.text.trim());
            let [bl, br, tl] = w.quad;
            let tr = [br[0] + tl[0] - bl[0], br[1] + tl[1] - bl[1]];
            for p in [bl, br, tl, tr] {
                let (s, t) = coords(p);
                if s.is_finite() && t.is_finite() {
                    (s0, s1, t0, t1) = (s0.min(s), s1.max(s), t0.min(t), t1.max(t));
                }
            }
        }
        if !(s0.is_finite() && s1.is_finite() && t0.is_finite() && t1.is_finite()) {
            continue;
        }
        out.push(WordBox { text, quad: [point(s0, t0), point(s1, t0), point(s1, t1), point(s0, t1)] });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_page(content: &str) -> pdfcraft_cos::Document {
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [4 0 R] /Count 1 /MediaBox [0 0 400 400] >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
            "<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F1 3 0 R >> >> >>".into(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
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
        pdfcraft_cos::Document::open(std::sync::Arc::new(out)).unwrap()
    }

    #[test]
    fn words_of_an_upright_line_follow_each_other() {
        let doc = one_page("BT /F1 20 Tf 50 100 Td (Hello) Tj 70 0 Td (World) Tj ET");
        let lines = crate::text_lines(&doc, 0).unwrap();
        let words = word_boxes(&lines[0]);
        assert_eq!(words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hello", "World"]);
        let [a, b] = [&words[0].quad, &words[1].quad];
        assert!((a[0][0] - 50.0).abs() < 0.01 && a[0][1] < 100.0 && a[3][1] > 100.0, "{a:?}");
        assert!(b[0][0] >= a[1][0] - 0.01, "the second word starts after the first: {a:?} {b:?}");
    }

    #[test]
    fn words_of_a_turned_line_lie_along_it() {
        // Reading upwards (90°): the words advance in +y.
        let doc = one_page("BT /F1 20 Tf 0 1 -1 0 200 50 Tm (Up) Tj 40 0 Td (there) Tj ET");
        let lines = crate::text_lines(&doc, 0).unwrap();
        let words = word_boxes(&lines[0]);
        assert_eq!(words.len(), 2);
        let q = &words[1].quad;
        assert!(q[1][1] > q[0][1] + 10.0, "advances up the page: {q:?}");
        assert!((q[0][0] - q[1][0]).abs() < 0.01, "start and end share x: {q:?}");
        assert!(q[3][0] < q[0][0], "the top of the glyphs faces -x: {q:?}");
        assert!(words[0].quad[1][1] <= q[0][1] + 0.01);
    }
}
