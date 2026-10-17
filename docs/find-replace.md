# Find and replace in Edit mode

**Edit ▸ Find and replace…** (Ctrl+H while Edit text is the tool; the menu and the *Edit a PDF*
tool list work everywhere) opens a panel over the page with the **Find** and **Replace with**
fields, the options (Case-sensitive, Whole words only, Regular expression, Across line breaks,
This page only), **Find next**, **Replace** (the current match) and **Replace all**. Every match
is outlined on its page, the current one stronger, and the page scrolls to it. The count
(*Match 3 of 12*) follows the typing in documents up to 40 pages; in longer ones, press Enter or
Find next. Replace all is one undo step. Ctrl+F (the find bar) closes the panel and the other way
round.

On Windows and Linux Ctrl+H is also Read mode's shortcut. In Edit mode it opens Find and replace;
everywhere else it still toggles Read mode.

## What a replacement does

Nothing here writes page content itself. Each occurrence is handed to the editing engine, so the
text keeps the original font, size, colour, kerning and spacing:

| Match | Goes through |
| --- | --- |
| inside one line | `replace_line`: the words that stay keep their glyphs, kerning and run styles, only the operators that change are rewritten, and new letters take the style of the run they are typed into (a letter the font lacks comes from the engine's fallback) |
| inside one word of recognised text over a scan | `replace_word`: only that word is repainted |
| across a line break (or two differently styled runs) of one paragraph | `rewrite_block`: the paragraph is laid out again where its text changed; the text that survives keeps its styles |

Text drawn by Form XObjects and FreeText appearances is searched and edited too (the form is copied
first, as in Edit text). Hyphenated line ends are not joined, so a word broken with a hyphen is
found only in the pieces it is drawn in.

An occurrence that cannot be replaced (a font that cannot show the new text and has no fallback,
a read-only form, text the line patcher refuses) is **not** an error for the others: it stays as it
was, and the result lists it with the reason (`failed`). The command fails, changing nothing, only
when nothing at all could be replaced. Replacements are made from the end of each page to the start,
and each edit first checks that the line it changes still reads as it did when it was found.

## Options

* *Case-sensitive*: otherwise Unicode case-insensitive.
* *Whole words only*: the match must not touch a letter, digit or underscore.
* *Regular expression*: Rust `regex` syntax (linear time, size-limited, at most 1,000 characters).
  `^` and `$` mean the start and end of the paragraph (or the line, without *Across line breaks*).
  The replacement may use `$1` or `${name}`. Without this option both fields are literal.
* *Across line breaks*: a paragraph is searched as one run of text, its rows joined by a space.

A replacement is one line: line breaks in it become spaces.

## Tagged PDFs

Replacing text inside tagged marked content (`/P <</MCID n>> BDC … EMC`) keeps the `BDC`/`EMC`
and the `/MCID` around the new text, and the page's `/StructParents`. An `/ActualText` span
(`/Span <</MCID n /ActualText (…)>> BDC … EMC`) whose words are all replaced stays around the new
text with its `/MCID`; its `/ActualText` reads the new words when the span held exactly the
replaced ones (a ligature or replacement span), and is removed otherwise. A span that carried only
`/ActualText` (no tag reference) goes with the words it replaced. Should marked content still be
lost with the text it tagged (a paragraph rewritten whole), find and replace reports it in
`warnings` (and in the panel's status) rather than hiding it.

## Headless

`text_find_replace {doc, query, replacement?, pages?, case_sensitive?, whole_word?, regex?,
across_lines?, dry_run?, limit?, occurrence?}`. A dry run lists the matches (page, index, text, the
text it would become, context, boxes in top-left-origin points, lines, paragraph) and changes
nothing; `occurrence {page, index}` (1-based, as listed) replaces just one. The result of a real
call has `found`, `replaced`, `failed`, `pages_changed`, `substituted_fonts` and `warnings`.

Engine: `Document::find_text` and `Edit::FindReplace` (`pdfcraft_edit::find_replace` underneath);
`Document::find_replace_report` holds the last report.
