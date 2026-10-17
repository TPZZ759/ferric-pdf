//! What reading a page costs, kept while the page is unchanged.
//!
//! Editing asks again and again for the same things of the same page: its lines, its paragraphs,
//! the forms that draw text on it. Working one out interprets the page's content stream and every
//! form it draws, which is most of what a text edit costs on a full page; the answer depends only
//! on the objects read to work it out. Each answer is kept (on the thread that worked it out,
//! a few pages' worth) together with those objects ([`pdfcraft_cos::track`]) and given again
//! while the document still holds exactly them, so an edit of the page (or of a font or form it
//! uses) is read afresh and an edit of objects a page never read leaves its answer alone. (Finding
//! a page reads the page tree, so a rewritten page dictionary refreshes the other pages' answers
//! too.) Only successful answers are kept.

use std::cell::RefCell;
use std::thread::LocalKey;

use pdfcraft_cos::{DepCache, Document};

use crate::EditError;
use crate::forms::Site;
use crate::text::{TextBlock, TextLine};

/// Pages whose answers each cache keeps.
const PAGES: usize = 24;

#[cfg(test)]
thread_local! {
    /// How many answers were worked out rather than found kept, on this thread.
    static MISSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A cache of one kind of answer, by page.
pub(crate) type Kept<T> = RefCell<DepCache<usize, T>>;

thread_local! {
    pub(crate) static LINES: Kept<Vec<TextLine>> = const { RefCell::new(DepCache::new(PAGES)) };
    pub(crate) static BLOCKS: Kept<Vec<TextBlock>> = const { RefCell::new(DepCache::new(PAGES)) };
    pub(crate) static PAGE_LINES: Kept<Vec<TextLine>> = const { RefCell::new(DepCache::new(PAGES)) };
    pub(crate) static PAGE_BLOCKS: Kept<Vec<TextBlock>> = const { RefCell::new(DepCache::new(PAGES)) };
    pub(crate) static SITES: Kept<Vec<Site>> = const { RefCell::new(DepCache::new(PAGES)) };
}

/// The answer kept in `cache` for `page` of `doc`, else `work` (an answer that is kept if it is
/// one). A cache in use (`work` asks for the same kind of answer again) is skipped, not waited for.
pub(crate) fn kept<T: Clone>(
    cache: &'static LocalKey<Kept<T>>,
    doc: &Document,
    page: usize,
    work: impl FnOnce() -> Result<T, EditError>,
) -> Result<T, EditError> {
    if let Some(answer) = cache.with(|c| c.try_borrow_mut().ok().and_then(|mut c| c.lookup(doc, &page))) {
        return Ok(answer);
    }
    #[cfg(test)]
    MISSES.with(|m| m.set(m.get() + 1));
    let (answer, deps) = pdfcraft_cos::track(doc, work);
    if let Ok(answer) = &answer {
        cache.with(|c| {
            if let Ok(mut c) = c.try_borrow_mut() {
                c.insert(page, deps, answer.clone());
            }
        });
    }
    answer
}

/// Lets go of everything kept on this thread: the answers here and the fonts' metrics. The
/// objects of a closed document are not kept alive by them, but the font programs the metrics
/// were read from are, and with them the file those are views of.
pub fn release() {
    pdfcraft_fonts::pdf::Metrics::release_shared();
    forget_all();
}

/// Forgets every answer kept on this thread.
pub(crate) fn forget_all() {
    fn forget<T: Clone>(cache: &'static LocalKey<Kept<T>>) {
        cache.with(|c| {
            if let Ok(mut c) = c.try_borrow_mut() {
                *c = DepCache::new(PAGES);
            }
        });
    }
    forget(&LINES);
    forget(&BLOCKS);
    forget(&PAGE_LINES);
    forget(&PAGE_BLOCKS);
    forget(&SITES);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pdfcraft_cos::{Dict, Object};
    use pdfcraft_fonts::pdf::Metrics;

    use super::*;
    use crate::text;

    /// Two pages, each with a line of text in the font object 7 (Helvetica with widths 500 for `a`
    /// to `e`), page 1's content object 5 and page 2's object 6.
    fn two_pages() -> Document {
        let one = "BT /F1 10 Tf 72 700 Td (abc) Tj ET";
        let two = "BT /F1 10 Tf 72 600 Td (cde) Tj ET";
        let objs: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 600 800] /Resources << /Font << /F1 7 0 R >> >> >>".into(),
            "<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".into(),
            "<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".into(),
            format!("<< /Length {} >>\nstream\n{one}\nendstream", one.len()),
            format!("<< /Length {} >>\nstream\n{two}\nendstream", two.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /FirstChar 97 /LastChar 101 /Widths [500 500 500 500 500] /Encoding /WinAnsiEncoding >>"
                .into(),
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
        Document::open(Arc::new(out)).expect("the test document opens")
    }

    fn misses() -> usize {
        MISSES.with(std::cell::Cell::get)
    }

    fn texts(lines: &[TextLine]) -> Vec<String> {
        lines.iter().map(|l| l.text.clone()).collect()
    }

    fn width(lines: &[TextLine]) -> f64 {
        lines.first().map_or(0.0, |l| l.rect[2] - l.rect[0])
    }

    /// The lines of a page are read once until something they were read from changes: editing the
    /// page, or the font it uses, reads them again (and the answer is the new one, not the kept
    /// one); editing another page, or an object nothing read, does not.
    #[test]
    fn lines_are_read_again_only_when_what_they_were_read_from_changes() {
        release();
        let mut doc = two_pages();
        let first = crate::forms::text_lines(&doc, 0).expect("page 1 reads");
        let second = crate::forms::text_lines(&doc, 1).expect("page 2 reads");
        assert_eq!((texts(&first), texts(&second)), (vec!["abc".to_string()], vec!["cde".to_string()]));
        let after_reading = misses();
        assert!(after_reading > 0);
        // Asking again costs no reading, and gives the same lines.
        assert_eq!(crate::forms::text_lines(&doc, 0).expect("again"), first);
        assert_eq!(text::text_blocks(&doc, 1).expect("blocks").len(), 1);
        let blocks = misses();
        assert_eq!(crate::forms::text_blocks(&doc, 1).expect("blocks again").len(), 1);
        assert_eq!(crate::forms::text_lines(&doc, 1).expect("again"), second);
        assert!(misses() <= blocks + 1, "only the page blocks of page 2 were worked out");
        let settled = misses();
        crate::forms::text_blocks(&doc, 1).expect("blocks once more");
        crate::forms::text_lines(&doc, 0).expect("page 1 once more");
        assert_eq!(misses(), settled);
        // An object nothing read: still kept.
        doc.add(Object::Int(1));
        assert_eq!(crate::forms::text_lines(&doc, 0).expect("page 1"), first);
        assert_eq!(misses(), settled);
        // Editing page 1: its lines are the new ones, and page 2's are what they were. (Finding a
        // page reads the page tree, page 1's dictionary included, which the edit rewrote: page 2's
        // are worked out again.)
        text::replace_line(&mut doc, 0, 0, "abcd").expect("the line is edited");
        let edited = crate::forms::text_lines(&doc, 0).expect("page 1 after the edit");
        assert_eq!(texts(&edited), ["abcd"]);
        assert!(misses() > settled);
        assert_eq!(crate::forms::text_lines(&doc, 1).expect("page 2 after the edit"), second);
        let settled = misses();
        assert_eq!(crate::forms::text_lines(&doc, 1).expect("page 2 again"), second);
        assert_eq!(crate::forms::text_lines(&doc, 0).expect("page 1 again"), edited);
        assert_eq!(misses(), settled);
        // Editing the font both pages use: both are read again, with the new widths.
        let narrow = width(&edited);
        let mut font = doc.get(pdfcraft_cos::ObjRef::new(7, 0)).as_dict().expect("a font").clone();
        font.set(b"Widths".to_vec(), Object::Array((0..5).map(|_| Object::Int(1000)).collect()));
        doc.set(pdfcraft_cos::ObjRef::new(7, 0), Object::Dict(font));
        let wide = crate::forms::text_lines(&doc, 0).expect("page 1 with the new font");
        assert!(width(&wide) > narrow * 1.5, "{} against {narrow}", width(&wide));
        let wide_second = crate::forms::text_lines(&doc, 1).expect("page 2 with the new font");
        assert!(width(&wide_second) > width(&second) * 1.5, "page 2 reads the changed font again");
        // The document as it was before the edit (a clone taken then) still has its own answers.
        let earlier = two_pages();
        assert_eq!(texts(&crate::forms::text_lines(&earlier, 0).expect("a fresh document")), ["abc"]);
        // Letting go of what is kept reads again.
        let settled = misses();
        release();
        crate::forms::text_lines(&doc, 0).expect("after letting go");
        assert!(misses() > settled);
    }

    /// An edit that is undone (the document as it was, restored) finds the earlier answers again.
    #[test]
    fn a_restored_document_has_its_earlier_answers() {
        release();
        let mut doc = two_pages();
        let before = doc.clone();
        let first = text::text_lines(&doc, 0).expect("page 1 reads");
        text::replace_line(&mut doc, 0, 0, "zz").expect("the line is edited");
        assert_eq!(texts(&text::text_lines(&doc, 0).expect("edited")), ["zz"]);
        // Undo is the earlier document handed back.
        doc = before;
        let settled = misses();
        assert_eq!(text::text_lines(&doc, 0).expect("restored"), first);
        assert_eq!(texts(&first), ["abc"]);
        assert!(misses() <= settled + 1);
    }

    /// Rewriting a long paragraph reads each font of the page once, not once per character: a subset
    /// without a space glyph looks through the page's other fonts for the width of a space.
    #[test]
    fn a_long_paragraph_rewrite_reads_each_font_once() {
        let mut doc = two_pages();
        // The page's font is a subset with widths for a to e only (no space), and F2 is a second
        // subset of the same face: the width of a space is looked for in it.
        let subset = |doc: &Document, tag: &str| {
            let mut f = doc.get(pdfcraft_cos::ObjRef::new(7, 0)).as_dict().expect("a font").clone();
            f.set(b"BaseFont".to_vec(), Object::name(&format!("{tag}+Helvetica")));
            Object::Dict(f)
        };
        let first_font = subset(&doc, "ABCDEF");
        doc.set(pdfcraft_cos::ObjRef::new(7, 0), first_font);
        let mut res = Dict::new();
        let mut fonts = Dict::new();
        fonts.set(b"F1".to_vec(), Object::Ref(pdfcraft_cos::ObjRef::new(7, 0)));
        let second_font = subset(&doc, "GHIJKL");
        let second = doc.add(second_font);
        fonts.set(b"F2".to_vec(), Object::Ref(second));
        res.set(b"Font".to_vec(), Object::Dict(fonts));
        let page = doc.get(pdfcraft_cos::ObjRef::new(3, 0)).as_dict().expect("a page").clone();
        let mut page = page;
        page.set(b"Resources".to_vec(), Object::Dict(res));
        doc.set(pdfcraft_cos::ObjRef::new(3, 0), Object::Dict(page));
        // Rows of six words (typed row breaks lay the paragraph out again, a character at a time).
        let words = |n: usize| {
            (0..n)
                .map(|i| {
                    format!(
                        "{}{}",
                        ["ab", "ba", "cd", "de"][i % 4],
                        if i % 6 == 5 {
                            "
"
                        } else {
                            " "
                        }
                    )
                })
                .collect::<String>()
                .trim_end()
                .to_string()
        };
        let reads_for = |n: usize| {
            release();
            let mut copy = doc.clone();
            let before = Metrics::reads_on_this_thread();
            text::replace_block(&mut copy, 0, 0, &words(n)).expect("the paragraph is rewritten");
            Metrics::reads_on_this_thread() - before
        };
        let short = reads_for(2);
        let long = reads_for(60);
        assert!(short <= 12, "{short}");
        assert!(long <= short + 4, "a long paragraph read {long} fonts against {short}");
    }
}
