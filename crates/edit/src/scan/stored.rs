//! The measured look of text a scan edit drew as outlines, kept in the PDF: once a line is
//! redrawn as vector letters its ink is gone from the scan, so there is nothing left to measure
//! when it is edited again. Each redrawn word's marked content ([`super::layer::INK_TAG`]) carries
//! a `/PCLook` dictionary with what was measured (size, x-height, ascent and descent, stroke,
//! ink colour, blur, family, weight and slant, all in user space or as the scan measured them)
//! and where its baseline runs; an edit of those words reads it back instead of the scan.

use pdfcraft_content::{Op, Pieces};
use pdfcraft_cos::{Document, Object};

/// The key of the look in a redrawn word's marked-content properties.
pub(crate) const LOOK_KEY: &[u8] = b"PCLook";

/// What a redrawn word looked like (user space unless said otherwise).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StoredLook {
    /// The word's box (where its letters are) and its baseline from start to end.
    pub bbox: [f64; 4],
    pub base: [f64; 4],
    /// Text size (points), x-height, top of the tallest letters and bottom of the descenders
    /// over the baseline, and the stroke thickness.
    pub size: f64,
    pub x_height: f64,
    pub top: f64,
    pub bottom: f64,
    pub stroke: f64,
    /// The ink's colour (RGB 0–1), the scan's blur (σ, image pixels) and grain.
    pub ink: [f64; 3],
    pub blur: Option<f64>,
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    pub serif: bool,
    /// The letters' lean (tangent, positive leaning forwards).
    pub slant: f64,
}

fn fmt(v: f64) -> String {
    super::fmt(v)
}

impl StoredLook {
    /// The marked-content properties of a redrawn word: its `/Box` and this look.
    pub fn props(&self) -> String {
        let arr = |v: &[f64]| v.iter().map(|x| fmt(*x)).collect::<Vec<_>>().join(" ");
        let family: String = self.family.chars().filter(|c| c.is_ascii_alphanumeric() || *c == ' ').collect();
        let mut s = format!(
            "<< /Box [{}] /{} << /Base [{}] /Size {} /XH {} /Top {} /Bottom {} /Stroke {} /Ink [{}] /Family ({family}) /Bold {} /Italic {} /Serif {} /Slant {}",
            arr(&self.bbox),
            String::from_utf8_lossy(LOOK_KEY),
            arr(&self.base),
            fmt(self.size),
            fmt(self.x_height),
            fmt(self.top),
            fmt(self.bottom),
            fmt(self.stroke),
            arr(&self.ink),
            self.bold,
            self.italic,
            self.serif,
            fmt(self.slant)
        );
        if let Some(b) = self.blur {
            s.push_str(&format!(" /Blur {}", fmt(b)));
        }
        s.push_str(" >> >>");
        s
    }

    /// The look in marked-content properties `props`, if they carry a whole one.
    fn parse(props: &pdfcraft_cos::Dict) -> Option<StoredLook> {
        let d = props.get(LOOK_KEY)?.as_dict()?;
        let nums = |o: Option<&Object>| -> Option<Vec<f64>> { Some(o?.as_array()?.iter().filter_map(Object::as_f64).collect()) };
        let quad = |o: Option<&Object>| -> Option<[f64; 4]> { <[f64; 4]>::try_from(nums(o)?).ok() };
        let num = |k: &[u8]| d.get(k).and_then(Object::as_f64).filter(|v| v.is_finite());
        let flag = |k: &[u8]| matches!(d.get(k), Some(Object::Bool(true)));
        let ink = <[f64; 3]>::try_from(nums(d.get(b"Ink"))?).ok()?.map(|v| v.clamp(0.0, 1.0));
        let family = d.get(b"Family").and_then(Object::as_string).map(|s| String::from_utf8_lossy(&s.bytes).into_owned()).unwrap_or_default();
        let look = StoredLook {
            bbox: quad(props.get(b"Box"))?,
            base: quad(d.get(b"Base"))?,
            size: num(b"Size")?,
            x_height: num(b"XH")?,
            top: num(b"Top")?,
            bottom: num(b"Bottom").unwrap_or(0.0),
            stroke: num(b"Stroke")?,
            ink,
            blur: num(b"Blur"),
            family,
            bold: flag(b"Bold"),
            italic: flag(b"Italic"),
            serif: flag(b"Serif"),
            slant: num(b"Slant").unwrap_or(0.0),
        };
        let sane = |v: f64| v.is_finite() && v > 0.0 && v < 1e5;
        (sane(look.size) && sane(look.x_height) && sane(look.top) && sane(look.stroke) && look.bbox.iter().chain(&look.base).all(|v| v.is_finite()))
            .then_some(look)
    }
}

/// Most looks read from one page.
const MAX_LOOKS: usize = 4096;

/// The looks of the words earlier vector edits drew on `ops` (a page's operators).
pub(crate) fn in_ops(ops: &[Op]) -> Vec<StoredLook> {
    ops.iter()
        .filter(|op| op.is("BDC") && op.name(0) == Some(super::layer::INK_TAG.as_bytes()))
        .filter_map(|op| StoredLook::parse(op.operands.get(1)?.as_dict()?))
        .take(MAX_LOOKS)
        .collect()
}

/// The looks of the words earlier vector edits drew on `page`.
pub(crate) fn on_page(doc: &Document, page: usize) -> Vec<StoredLook> {
    let Ok(p) = crate::text::page_dict(doc, page) else { return Vec::new() };
    let streams = crate::text::content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    in_ops(&pieces.parse().ops)
}

/// The look stored for a line whose words lie at `centres` (user space): the look of the first
/// redrawn word over one of them, when every word lies under a redrawn word (`all`) or any does.
pub(crate) fn for_words<'a>(looks: &'a [StoredLook], centres: &[[f64; 2]], all: bool) -> Option<&'a StoredLook> {
    let under = |c: &[f64; 2]| looks.iter().find(|l| (l.bbox[0]..=l.bbox[2]).contains(&c[0]) && (l.bbox[1]..=l.bbox[3]).contains(&c[1]));
    if all && !centres.iter().all(|c| under(c).is_some()) {
        return None;
    }
    centres.iter().find_map(under)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_is_written_and_read_back() {
        let look = StoredLook {
            bbox: [10.0, 20.0, 60.0, 34.0],
            base: [10.0, 23.0, 60.0, 23.5],
            size: 11.5,
            x_height: 5.2,
            top: 8.1,
            bottom: 2.4,
            stroke: 0.9,
            ink: [0.1, 0.12, 0.3],
            blur: Some(0.8),
            family: "Times New Roman".into(),
            bold: true,
            italic: false,
            serif: true,
            slant: 0.0,
        };
        let content = format!("/{} {} BDC 0 0 m f EMC", super::super::layer::INK_TAG, look.props());
        let ops = pdfcraft_content::parse(content.as_bytes()).ops;
        let back = in_ops(&ops);
        assert_eq!(back.len(), 1);
        let b = &back[0];
        assert_eq!((b.family.as_str(), b.bold, b.italic, b.serif), ("Times New Roman", true, false, true));
        for (x, y) in [(b.size, 11.5), (b.x_height, 5.2), (b.top, 8.1), (b.bottom, 2.4), (b.stroke, 0.9), (b.blur.unwrap(), 0.8)] {
            assert!((x - y).abs() < 1e-3, "{x} {y}");
        }
        assert_eq!(for_words(&back, &[[30.0, 25.0], [100.0, 25.0]], false).map(|l| l.size), Some(b.size));
        assert!(for_words(&back, &[[30.0, 25.0], [100.0, 25.0]], true).is_none());
        // A broken look is no look.
        let ops = pdfcraft_content::parse(b"/PCScanInk << /Box [0 0 1 1] /PCLook << /Size -1 >> >> BDC EMC").ops;
        assert!(in_ops(&ops).is_empty());
    }
}
