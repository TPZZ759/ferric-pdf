use std::sync::Arc;

use pdfcraft_cos::{Document, SaveOptions, write_incremental};

use super::*;

/// A document with one page per entry of `pages` (content streams), Helvetica as `/F1` and
/// Times-Roman as `/F2`, and `extra` objects numbered from `4 + 2 * pages.len()`. `page_extra`
/// is added to every page dictionary (for example `/StructParents 0`).
fn doc_of(pages: &[&str], extra: &[String], page_extra: &str, resources_extra: &str) -> Document {
    let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
    let mut objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ];
    for (i, content) in pages.iter().enumerate() {
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> {resources_extra} >> {page_extra} >>",
            5 + 2 * i
        ));
        objs.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
    }
    objs.extend(extra.iter().cloned());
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
    Document::open(Arc::new(out)).unwrap()
}

fn reopen(doc: &Document) -> Document {
    Document::open(Arc::new(write_incremental(doc, &SaveOptions::default()).unwrap())).unwrap()
}

fn page_text(doc: &Document, page: usize) -> Vec<String> {
    crate::text_lines(doc, page).unwrap().into_iter().map(|l| l.text).collect()
}

fn content_of(doc: &Document, page: usize) -> String {
    let p = crate::text::page_dict(doc, page).unwrap();
    crate::text::content_streams(doc, &p.dict).into_iter().map(|(_, d)| String::from_utf8_lossy(&d).into_owned()).collect::<Vec<_>>().join("\n")
}

const PARA: &str = "BT /F1 12 Tf 72 700 Td (The quick brown) Tj 0 -14 Td (fox jumps over) Tj 0 -14 Td (the lazy dog.) Tj ET";

fn opts() -> FindOptions {
    FindOptions::default()
}

#[test]
fn finds_literal_text_with_case_and_whole_word_options() {
    let doc = doc_of(&["BT /F1 12 Tf 72 700 Td (Cat catalog cat. Scat) Tj ET"], &[], "", "");
    let n = |o: FindOptions| find(&doc, None, "cat", &o).unwrap().occurrences.len();
    assert_eq!(n(opts()), 4, "Cat, cat(alog), cat, S-cat");
    assert_eq!(n(FindOptions { case_sensitive: true, ..opts() }), 3);
    assert_eq!(n(FindOptions { whole_word: true, ..opts() }), 2, "Cat and cat.");
    assert_eq!(n(FindOptions { whole_word: true, case_sensitive: true, ..opts() }), 1);
    // A query with regex characters is literal unless asked.
    assert_eq!(find(&doc, None, "c.t", &opts()).unwrap().occurrences.len(), 0);
    assert_eq!(find(&doc, None, "c.t", &FindOptions { regex: true, ..opts() }).unwrap().occurrences.len(), 4);
}

#[test]
fn occurrences_have_page_index_context_and_boxes() {
    let doc = doc_of(&["BT /F1 12 Tf 72 700 Td (red apple) Tj ET", "BT /F1 12 Tf 72 700 Td (green apple, red apple) Tj ET"], &[], "", "");
    let found = find(&doc, None, "apple", &opts()).unwrap();
    assert!(!found.truncated);
    let at: Vec<(usize, usize)> = found.occurrences.iter().map(|o| (o.page, o.index)).collect();
    assert_eq!(at, vec![(0, 0), (1, 0), (1, 1)]);
    let last = &found.occurrences[2];
    assert_eq!(last.before, "green apple, red");
    assert_eq!(last.after, "");
    assert_eq!(last.text, "apple");
    // The box covers the word, not the whole line: "green apple, red " is 17 of 21 characters.
    let line = &crate::text_lines(&doc, 1).unwrap()[0];
    assert!(last.rect[0] > line.rect[0] + (line.rect[2] - line.rect[0]) * 0.6, "{:?} vs {:?}", last.rect, line.rect);
    assert!((last.rect[2] - line.rect[2]).abs() < 1.0);
    // Only some pages.
    assert_eq!(find(&doc, Some(&[1]), "apple", &opts()).unwrap().occurrences.len(), 2);
    assert_eq!(find(&doc, Some(&[2]), "apple", &opts()), Err(EditError::NoSuchPage(2)));
}

#[test]
fn bad_queries_are_refused() {
    let doc = doc_of(&["BT /F1 12 Tf 72 700 Td (text) Tj ET"], &[], "", "");
    assert!(matches!(find(&doc, None, "", &opts()), Err(EditError::Invalid(_))));
    let bad = find(&doc, None, "(unclosed", &FindOptions { regex: true, ..opts() });
    assert!(matches!(&bad, Err(EditError::Invalid(m)) if m.contains("regular expression")), "{bad:?}");
    assert!(matches!(find(&doc, None, &"a".repeat(MAX_QUERY_CHARS + 1), &opts()), Err(EditError::Invalid(_))));
    // A pattern too large to compile is refused, not run.
    let huge = "(a{1000}){1000}".to_string();
    assert!(find(&doc, None, &huge, &FindOptions { regex: true, ..opts() }).is_err());
}

#[test]
fn finds_a_phrase_across_a_line_break_of_one_paragraph() {
    let doc = doc_of(&[PARA], &[], "", "");
    assert_eq!(crate::text_blocks(&doc, 0).unwrap().len(), 1, "the three rows are one paragraph");
    let found = find(&doc, None, "brown fox", &opts()).unwrap();
    assert_eq!(found.occurrences.len(), 1);
    let o = &found.occurrences[0];
    assert!(o.spans_lines());
    assert_eq!(o.lines, vec![0, 1]);
    assert_eq!(o.rects.len(), 2, "one box per row");
    assert!(o.rects[0][1] > o.rects[1][1], "the first row is above the second");
    // Not across lines when asked not to.
    assert!(find(&doc, None, "brown fox", &FindOptions { across_lines: false, ..opts() }).unwrap().occurrences.is_empty());
    // A match inside one line is not marked as crossing.
    assert!(!find(&doc, None, "lazy", &opts()).unwrap().occurrences[0].spans_lines());
}

#[test]
fn replace_all_keeps_the_runs_font_size_and_position() {
    let mut doc = doc_of(&["BT /F1 12 Tf 72 700 Td (Buy the red car and the red bus) Tj ET BT /F1 18 Tf 72 600 Td (red) Tj ET"], &[], "", "");
    let report = replace(&mut doc, None, "red", "blue", &opts(), None).unwrap();
    assert_eq!((report.found, report.replaced), (3, 3));
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.pages, vec![0]);
    assert_eq!(page_text(&doc, 0), vec!["Buy the blue car and the blue bus", "blue"]);
    let out = content_of(&doc, 0);
    assert!(out.contains("/F1 12 Tf") && out.contains("/F1 18 Tf") && out.contains("72 700 Td") && out.contains("72 600 Td"), "{out}");
    assert!(!out.contains("/Helv") && !out.contains("PCFB"), "no substitute font: {out}");
    // It survives a save and reload.
    assert_eq!(page_text(&reopen(&doc), 0), vec!["Buy the blue car and the blue bus", "blue"]);
}

#[test]
fn replace_one_changes_only_that_occurrence() {
    let mut doc = doc_of(&["BT /F1 12 Tf 72 700 Td (one two one) Tj ET", "BT /F1 12 Tf 72 700 Td (one) Tj ET"], &[], "", "");
    let report = replace(&mut doc, None, "one", "1", &opts(), Some((0, 1))).unwrap();
    assert_eq!((report.found, report.replaced), (1, 1));
    assert_eq!(page_text(&doc, 0), vec!["one two 1"]);
    assert_eq!(page_text(&doc, 1), vec!["one"]);
    assert!(matches!(replace(&mut doc, None, "one", "1", &opts(), Some((0, 9))), Err(EditError::Invalid(_))));
}

#[test]
fn replace_on_chosen_pages_leaves_the_others() {
    let mut doc =
        doc_of(&["BT /F1 12 Tf 72 700 Td (id 7) Tj ET", "BT /F1 12 Tf 72 700 Td (id 7) Tj ET", "BT /F1 12 Tf 72 700 Td (id 7) Tj ET"], &[], "", "");
    let report = replace(&mut doc, Some(&[2, 0]), "7", "8", &opts(), None).unwrap();
    assert_eq!(report.replaced, 2);
    assert_eq!(report.pages, vec![0, 2]);
    assert_eq!((page_text(&doc, 0), page_text(&doc, 1), page_text(&doc, 2)), (vec!["id 8".into()], vec!["id 7".into()], vec!["id 8".into()]));
}

#[test]
fn regex_replacement_expands_groups_and_literal_replacement_does_not() {
    let mut doc = doc_of(&["BT /F1 12 Tf 72 700 Td (2026-10-15 and 2025-01-02) Tj ET"], &[], "", "");
    let r = FindOptions { regex: true, ..opts() };
    let report = replace(&mut doc, None, r"(\d{4})-(\d\d)-(\d\d)", "$3/$2/$1", &r, None).unwrap();
    assert_eq!(report.replaced, 2);
    assert_eq!(page_text(&doc, 0), vec!["15/10/2026 and 02/01/2025"]);
    let mut doc = doc_of(&["BT /F1 12 Tf 72 700 Td (cost) Tj ET"], &[], "", "");
    replace(&mut doc, None, "cost", "$1 ${x}", &opts(), None).unwrap();
    assert_eq!(page_text(&doc, 0), vec!["$1 ${x}"]);
}

#[test]
fn a_replacement_that_contains_the_query_is_not_replaced_again() {
    let mut doc = doc_of(&["BT /F1 12 Tf 72 700 Td (a b a) Tj ET"], &[], "", "");
    let report = replace(&mut doc, None, "a", "aa", &opts(), None).unwrap();
    assert_eq!(report.replaced, 2);
    assert_eq!(page_text(&doc, 0), vec!["aa b aa"]);
}

#[test]
fn deleting_text_and_empty_matches() {
    let mut doc = doc_of(&["BT /F1 12 Tf 72 700 Td (keep DRAFT this) Tj ET"], &[], "", "");
    let report = replace(&mut doc, None, " DRAFT", "", &opts(), None).unwrap();
    assert_eq!(report.replaced, 1);
    assert_eq!(page_text(&doc, 0), vec!["keep this"]);
    // A pattern that can match nothing finds only the non-empty matches.
    let found = find(&doc, None, "z*", &FindOptions { regex: true, ..opts() }).unwrap();
    assert!(found.occurrences.is_empty());
}

#[test]
fn replacing_across_a_line_break_relays_the_paragraph() {
    let mut doc = doc_of(&[PARA], &[], "", "");
    let report = replace(&mut doc, None, "brown fox", "red panda", &opts(), None).unwrap();
    assert_eq!((report.found, report.replaced), (1, 1), "{:?}", report.failed);
    let text = page_text(&doc, 0).join(" ");
    assert_eq!(text, "The quick red panda jumps over the lazy dog.");
    assert!(content_of(&doc, 0).contains("/F1 12 Tf"));
    // Matches inside the same paragraph are replaced together with it.
    let mut doc = doc_of(&[PARA], &[], "", "");
    let report = replace(&mut doc, None, "(brown fox|lazy)", "X", &FindOptions { regex: true, ..opts() }, None).unwrap();
    assert_eq!(report.replaced, 2, "{:?}", report.failed);
    assert_eq!(page_text(&doc, 0).join(" "), "The quick X jumps over the X dog.");
}

#[test]
fn text_drawn_by_a_form_is_found_and_replaced_in_a_copy_of_the_form() {
    let body = "BT /F1 12 Tf 72 500 Td (Company: Acme Ltd) Tj ET";
    let form = format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 600 800] /Resources << /Font << /F1 3 0 R >> >> /Length {} >>
stream
{body}
endstream",
        body.len()
    );
    // Two pages: the form is object 8.
    let mut doc = doc_of(&["BT /F1 12 Tf 72 700 Td (Acme page) Tj ET /Fm1 Do", "/Fm1 Do"], &[form], "", "/XObject << /Fm1 8 0 R >>");
    let found = find(&doc, None, "Acme", &opts()).unwrap();
    assert_eq!(found.occurrences.len(), 3, "the page's own text, then the form on each page");
    let report = replace(&mut doc, None, "Acme", "Zenith", &opts(), None).unwrap();
    assert_eq!((report.found, report.replaced), (3, 3), "{:?}", report.failed);
    assert!(page_text(&doc, 0).contains(&"Zenith page".to_string()));
    let lines = crate::text_lines(&doc, 1).unwrap();
    assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), vec!["Company: Zenith Ltd"]);
}

#[test]
fn a_changed_page_is_not_edited_blindly() {
    // The stale-line guard: a line that no longer reads as found is reported, not overwritten.
    let doc = doc_of(&["BT /F1 12 Tf 72 700 Td (alpha beta) Tj ET"], &[], "", "");
    let matcher = Matcher::new("beta", "gamma", &opts()).unwrap();
    let scan = scan_page(&doc, 0, &matcher, &opts()).unwrap();
    let mut other = doc_of(&["BT /F1 12 Tf 72 700 Td (something else) Tj ET"], &[], "", "");
    let mut report = ReplaceReport::default();
    replace_page(&mut other, 0, &scan, &[0], &mut report);
    assert_eq!((report.replaced, report.failed.len()), (0, 1));
    assert!(report.failed[0].reason.contains("no longer reads"), "{:?}", report.failed);
    assert_eq!(page_text(&other, 0), vec!["something else"]);
}

#[test]
fn an_occurrence_that_cannot_be_replaced_is_reported_and_the_rest_carry_on() {
    // U+10FFFE is in no font, so that line can't take it. The other line is still replaced, and
    // the failed one is left exactly as it was.
    let mut doc = doc_of(&["BT /F1 12 Tf 72 700 Td (first mark) Tj ET BT /F1 12 Tf 72 500 Td (second mark) Tj ET"], &[], "", "");
    let before = content_of(&doc, 0);
    let report = replace(&mut doc, None, "first", "\u{10FFFE}", &opts(), None).unwrap();
    assert_eq!((report.found, report.replaced, report.failed.len()), (1, 0, 1));
    let f = &report.failed[0];
    assert_eq!((f.page, f.index, f.text.as_str(), f.context.as_str()), (0, 0, "first", "first mark"));
    assert!(!f.reason.is_empty());
    assert_eq!(content_of(&doc, 0), before, "a refused edit changes nothing");
    // Both lines hold "mark": a replacement that fits goes into both.
    let report = replace(&mut doc, None, "mark", "sign", &opts(), None).unwrap();
    assert_eq!((report.replaced, report.failed.len()), (2, 0), "{:?}", report.failed);
    assert_eq!(page_text(&doc, 0), vec!["first sign", "second sign"]);
}

#[test]
fn every_failure_is_listed_not_just_the_first() {
    // Two matches in one line, one in another; none can be shown. All three are tried (the line's
    // matches one by one after the line as a whole failed) and listed.
    let mut doc = doc_of(&["BT /F1 12 Tf 72 700 Td (ab ab) Tj ET BT /F1 12 Tf 72 500 Td (ab) Tj ET"], &[], "", "");
    let report = replace(&mut doc, None, "ab", "\u{10FFFE}", &opts(), None).unwrap();
    assert_eq!((report.found, report.replaced, report.failed.len()), (3, 0, 3));
    let mut indexes: Vec<usize> = report.failed.iter().map(|f| f.index).collect();
    indexes.sort_unstable();
    assert_eq!(indexes, vec![0, 1, 2]);
    assert_eq!(page_text(&doc, 0), vec!["ab ab", "ab"]);
}

/// The marked content of a page's content: for each `BDC` with an `/MCID`, the id and the text
/// shown before its `EMC`.
fn marked_text(doc: &Document, page: usize) -> Vec<(i64, String)> {
    let p = crate::text::page_dict(doc, page).unwrap();
    let streams = crate::text::content_streams(doc, &p.dict);
    let ops = pdfcraft_content::Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>()).parse().ops;
    let (mut out, mut open): (Vec<(i64, String)>, Vec<Option<usize>>) = (Vec::new(), Vec::new());
    for op in &ops {
        match op.op.as_slice() {
            b"BDC" | b"BMC" => {
                let id =
                    op.operands.get(1).and_then(pdfcraft_cos::Object::as_dict).and_then(|d| d.get(b"MCID")).and_then(pdfcraft_cos::Object::as_int);
                open.push(id.map(|id| {
                    out.push((id, String::new()));
                    out.len() - 1
                }));
            }
            b"EMC" => {
                open.pop();
            }
            b"Tj" | b"TJ" => {
                let shown: String = op
                    .operands
                    .iter()
                    .flat_map(|o| match o {
                        pdfcraft_cos::Object::Array(a) => a.clone(),
                        other => vec![other.clone()],
                    })
                    .filter_map(|o| if let pdfcraft_cos::Object::String(s) = o { Some(String::from_utf8_lossy(&s.bytes).into_owned()) } else { None })
                    .collect();
                for slot in open.iter().flatten() {
                    if let Some((_, text)) = out.get_mut(*slot) {
                        text.push_str(&shown);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// A tagged page: paragraphs 0 and 2 are plain marked content, paragraph 1 is an `/ActualText` span.
fn tagged() -> Document {
    let content = "/P <</MCID 0>> BDC BT /F1 12 Tf 72 700 Td (Hello world and more) Tj ET EMC
        /Span <</MCID 1 /ActualText (Hello world)>> BDC BT /F1 12 Tf 72 650 Td (Hel) Tj (lo wor) Tj (ld) Tj ET EMC
        /P <</MCID 2>> BDC BT /F1 12 Tf 72 600 Td (world peace) Tj ET EMC";
    doc_of(&[content], &[], "/StructParents 0", "")
}

#[test]
fn replacing_in_tagged_text_keeps_the_marked_content_and_its_mcids() {
    let content = "/P <</MCID 0>> BDC BT /F1 12 Tf 72 700 Td (Hello world and more) Tj ET EMC
        /P <</MCID 1>> BDC BT /F1 12 Tf 72 650 Td (the world) Tj ( is big) Tj ET EMC
        /Artifact BMC BT /F1 8 Tf 72 40 Td (world footer) Tj ET EMC";
    let mut doc = doc_of(&[content], &[], "/StructParents 0", "");
    assert_eq!(marked_text(&doc, 0).len(), 2);
    let report = replace(&mut doc, None, "world", "planet", &opts(), None).unwrap();
    assert_eq!((report.replaced, report.failed.len()), (3, 0), "{:?}", report.failed);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    // Each paragraph is still inside the same marked-content id, around its new text.
    assert_eq!(marked_text(&doc, 0), vec![(0, "Hello planet and more".into()), (1, "the planet is big".into())]);
    let out = content_of(&doc, 0);
    assert_eq!(out.matches("BDC").count(), 2);
    assert_eq!(out.matches("EMC").count(), 3, "two paragraphs and the artifact");
    assert!(out.contains("/Artifact BMC"), "{out}");
    // The page still points at its structure parents, and a save keeps it all.
    let page = crate::text::page_dict(&doc, 0).unwrap();
    assert!(page.dict.get(b"StructParents").is_some());
    assert_eq!(marked_text(&reopen(&doc), 0), marked_text(&doc, 0));
}

#[test]
fn an_actualtext_span_replaced_whole_keeps_its_marked_content_and_mcid() {
    // A span whose words are all replaced stays around the new text with its /MCID, so the tag
    // structure still reaches it; its /ActualText reads the new words.
    let mut doc = tagged();
    let report = replace(&mut doc, None, "Hello world", "Hi there", &opts(), None).unwrap();
    assert_eq!(report.replaced, 2, "paragraph 0 and the span: {:?}", report.failed);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let marked = marked_text(&doc, 0);
    let ids: Vec<i64> = marked.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, vec![0, 1, 2], "every MCID still marks its text");
    assert_eq!(marked[1].1.replace(' ', ""), "Hithere", "{marked:?}");
    assert!(content_of(&doc, 0).contains("/ActualText (Hi there)"), "{}", content_of(&doc, 0));
    assert!(page_text(&doc, 0).contains(&"Hi there".to_string()), "{:?}", page_text(&doc, 0));
    assert_eq!(marked_text(&reopen(&doc), 0), marked);
}

#[test]
fn a_search_can_preview_what_each_occurrence_would_become() {
    let doc = doc_of(&["BT /F1 12 Tf 72 700 Td (pages 3-7 and 10-12) Tj ET"], &[], "", "");
    let r = FindOptions { regex: true, ..opts() };
    let found = find_replacing(&doc, None, r"(\d+)-(\d+)", "$2 to $1", &r).unwrap();
    assert_eq!(
        found.occurrences.iter().map(|o| (o.text.as_str(), o.replacement.as_str())).collect::<Vec<_>>(),
        vec![("3-7", "7 to 3"), ("10-12", "12 to 10")]
    );
    // Literal searches show the replacement as typed.
    let found = find_replacing(&doc, None, "and", "$1", &opts()).unwrap();
    assert_eq!(found.occurrences[0].replacement, "$1");
}

#[test]
fn a_row_that_ends_in_a_space_does_not_break_a_phrase_across_the_line() {
    // Word writes the space at the end of a wrapped line; the phrase still reads with one space.
    let para = "BT /F1 12 Tf 72 700 Td (The quick brown ) Tj 0 -14 Td (fox jumps over ) Tj 0 -14 Td (the lazy dog.) Tj ET";
    let mut doc = doc_of(&[para], &[], "", "");
    let found = find(&doc, None, "brown fox jumps", &opts()).unwrap();
    assert_eq!(found.occurrences.len(), 1);
    assert_eq!(found.occurrences[0].text, "brown fox jumps");
    assert_eq!(found.occurrences[0].lines, vec![0, 1]);
    let report = replace(&mut doc, None, "brown fox jumps", "red panda sleeps", &opts(), None).unwrap();
    assert_eq!((report.replaced, report.failed.len()), (1, 0), "{:?}", report.failed);
    assert_eq!(page_text(&doc, 0).join(" ").split_whitespace().collect::<Vec<_>>().join(" "), "The quick red panda sleeps over the lazy dog.");
}

#[test]
fn a_phrase_across_a_break_in_joined_paragraphs_does_not_reflow_the_others() {
    // Two paragraphs the grouping joins into one block (rows 14 pt apart, then a 17.8 pt gap, too
    // close to the pitch to tell them apart): laying the block out again would run them together,
    // so the match is edited line by line.
    let two = "BT /F1 12 Tf 72 700 Td (The quick brown) Tj 0 -14 Td (fox jumps over) Tj 0 -17.8 Td (A second paragraph) Tj 0 -14 Td (with its own lines.) Tj ET";
    let mut doc = doc_of(&[two], &[], "", "");
    assert_eq!(crate::text_blocks(&doc, 0).unwrap().len(), 1, "joined into one block");
    let before = crate::text_lines(&doc, 0).unwrap();
    let report = replace(&mut doc, None, "brown fox", "red panda", &opts(), None).unwrap();
    assert_eq!((report.replaced, report.failed.len()), (1, 0), "{:?}", report.failed);
    let after = crate::text_lines(&doc, 0).unwrap();
    assert_eq!(
        after.iter().map(|l| l.text.trim()).collect::<Vec<_>>(),
        vec!["The quick red panda", "jumps over", "A second paragraph", "with its own lines."]
    );
    // The other paragraph did not move, and the edited lines are on their own baselines.
    for i in [2, 3] {
        assert_eq!(after[i].rect, before[i].rect);
    }
    assert_eq!((after[0].baseline()[1], after[1].baseline()[1]), (before[0].baseline()[1], before[1].baseline()[1]));
}

#[test]
fn the_box_of_a_match_inside_a_word_follows_the_letters_widths() {
    // Helvetica 12 pt: the advance before "mmmm" is H e l l o ␠ i i i i ␠ = 3.722 em.
    let doc = doc_of(&["BT /F1 12 Tf 72 700 Td (Hello iiii mmmm) Tj ET"], &[], "", "");
    let o = &find(&doc, None, "mmmm", &opts()).unwrap().occurrences[0];
    let (start, end) = (72.0 + 3.722 * 12.0, 72.0 + (3.722 + 3.332) * 12.0);
    assert!((o.rect[0] - start).abs() < 2.5, "{:?} starts near {start}", o.rect);
    assert!((o.rect[2] - end).abs() < 2.5, "{:?} ends near {end}", o.rect);
}
