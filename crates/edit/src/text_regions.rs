//! Geometry-based regions and mixed-style rewriting of existing text.

use super::*;

fn same_plane(a: &TextLine, b: &TextLine) -> bool {
    let at = Matrix(a.origin.tm).then(&Matrix(a.origin.ctm));
    let bt = Matrix(b.origin.tm).then(&Matrix(b.origin.ctm));
    a.scope == b.scope
        && [0, 2].iter().all(|axis| {
            let ax = at.0.get(*axis).copied().unwrap_or(0.0);
            let ay = at.0.get(axis + 1).copied().unwrap_or(0.0);
            let bx = bt.0.get(*axis).copied().unwrap_or(0.0);
            let by = bt.0.get(axis + 1).copied().unwrap_or(0.0);
            let al = ax.hypot(ay);
            let bl = bx.hypot(by);
            al > 0.0 && bl > 0.0 && (ax / al - bx / bl).abs() < 0.001 && (ay / al - by / bl).abs() < 0.001
        })
}

fn union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn row_rect(row: &[usize], lines: &[TextLine]) -> Option<[f64; 4]> {
    row.iter().filter_map(|i| lines.get(*i)).map(|l| l.rect).reduce(union)
}

pub(super) fn group_blocks(lines: &[TextLine]) -> Vec<TextBlock> {
    group_layout(lines, true)
}

/// Exporters currently represent a block with one style. Keep their style boundaries until
/// they support rich runs, while edit selection may encompass the complete visual region.
pub(super) fn group_reading_blocks(lines: &[TextLine]) -> Vec<TextBlock> {
    group_layout(lines, false)
}

fn same_style(a: &TextLine, b: &TextLine) -> bool {
    same_font(a, b.font.as_bytes(), b.face.as_deref())
        && a.base_font == b.base_font
        && a.bold == b.bold
        && a.italic == b.italic
        && a.color == b.color
        && (a.rotation() - b.rotation()).abs() < 0.01
        && (a.size - b.size).abs() < 0.01
}

/// Whether visual row `k` continues the paragraph of row `k - 1` (always `false` for the first).
/// Rows of one paragraph share a plane, a structure block and an alignment, and are a line pitch
/// apart. With `mixed`, a paragraph may mix styles inside its rows, but a change of the rows'
/// main size, weight or slant (a heading above body text), spacing wider than the paragraph's
/// own line pitch, a first-line indent and a list marker each start a new paragraph.
fn row_joins(rows: &[Vec<usize>], lines: &[TextLine], mixed: bool) -> Vec<bool> {
    // A row stands for its first run, unless that is a drop cap (a letter one and a half times
    // or more the size of the text after it on the row): then for that text.
    let first_of = |k: usize| {
        let row: Vec<&TextLine> = rows.get(k)?.iter().filter_map(|i| lines.get(*i)).collect();
        let first = *row.first()?;
        let body = row.iter().skip(1).max_by_key(|l| l.text.chars().count()).copied();
        Some(match body {
            Some(b) if first.text.trim().chars().count() == 1 && first.size >= b.size * 1.5 => b,
            _ => first,
        })
    };
    let mut joins = vec![false; rows.len()];
    let mut gaps = vec![f64::NAN; rows.len()];
    // Whether a row starts with a drop cap set on its baseline (CSS initial letters): the row
    // sits lower under the one above than the paragraph's pitch.
    let raised_cap = |k: usize| {
        let row: Vec<&TextLine> = rows.get(k).map(|r| r.iter().filter_map(|i| lines.get(*i)).collect()).unwrap_or_default();
        matches!(row.as_slice(), [cap, rest @ ..] if cap.text.trim().chars().count() == 1 && rest.iter().any(|b| cap.size >= b.size * 1.5))
    };
    // Floated drop caps (a letter of its own, two or more lines high): rows beside one start
    // right of it, the rows under it at its left.
    let caps: Vec<&TextLine> = rows
        .iter()
        .filter_map(|r| match r.as_slice() {
            [one] => lines.get(*one).filter(|l| l.upright() && l.text.trim().chars().count() == 1),
            _ => None,
        })
        .collect();
    // The left edge of the list item the current paragraph is (when it starts with a marker): its
    // rows after the first hang under the item's text.
    let mut item_left = rows.first().filter(|r| starts_item(r, lines)).and_then(|r| row_rect(r, lines)).map(|r| r[0]);
    for k in 1..rows.len() {
        let (Some(prev_row), Some(row)) = (rows.get(k - 1), rows.get(k)) else { continue };
        let (Some(prev), Some(first)) = (first_of(k - 1), first_of(k)) else { continue };
        let (Some(pr), Some(rect)) = (row_rect(prev_row, lines), row_rect(row, lines)) else { continue };
        let gap = geometry::line_gap(&prev.origin.frame, &first.origin.frame);
        let tol = prev.size.max(first.size).max(1.0);
        // Upright rows compare their boxes; turned ones their edges along their own baseline.
        let aligned = if prev.upright() && first.upright() {
            (pr[0] - rect[0]).abs() < tol || ((pr[0] + pr[2] - rect[0] - rect[2]) / 2.0).abs() < tol || (pr[2] - rect[2]).abs() < tol
        } else {
            geometry::aligned(&prev.origin.frame, &first.origin.frame, tol)
        };
        let hangs = item_left.is_some_and(|left| prev.upright() && first.upright() && rect[0] > left && rect[0] - left < tol * 3.0);
        let beside_cap = prev.upright()
            && first.upright()
            && caps.iter().any(|c| {
                c.size >= prev.size * 2.0
                    && c.rect[1] < pr[3]
                    && c.rect[3] > pr[1]
                    && (c.rect[2] - pr[0]).abs() < tol * 2.0
                    && (c.rect[0] - rect[0]).abs() < tol
            });
        let aligned = aligned || hangs || beside_cap;
        // Recognised lines of a scan: each line has its own size (its box), and a scan's
        // line spacing wobbles a little.
        // A vertical line is a paragraph of its own: the editor lays out one column at a time.
        let join = if prev.vertical || first.vertical {
            false
        } else if prev.scanned || first.scanned {
            prev.scanned
                && first.scanned
                && prev.stream == first.stream
                && (prev.size - first.size).abs() < prev.size.max(first.size) * 0.25
                && (pr[0] - rect[0]).abs() < first.size.max(1.0) * 1.5
                && gap > first.size * 0.7
                && gap < first.size * 2.2
        } else {
            // Right-to-left lines an edit wrote may start in a fallback font.
            (mixed || same_style(prev, first) || prev.rtl && first.rtl && prev.color == first.color && (prev.size - first.size).abs() < 0.01)
                && same_plane(prev, first)
                && aligned
                && first.size.min(prev.size) >= first.size.max(prev.size) * 0.4
                && gap > first.size.min(prev.size) * 0.8
                && gap < first.size.max(prev.size) * 2.5
                // Rows the structure tree puts in one block are one paragraph whatever their
                // styles (a bold word on a row of its own); untagged rows split where the main
                // style changes (a heading above body text).
                && (!mixed || in_one_tagged_block(prev, first) || same_main_style(prev_row, row, lines))
                && !starts_item(row, lines)
                && !indented(pr, rect, prev, first)
        };
        if let Some(j) = joins.get_mut(k) {
            *j = join;
        }
        if join && let Some(g) = gaps.get_mut(k) {
            *g = gap;
        }
        if !join {
            item_left = starts_item(row, lines).then_some(rect[0]);
        }
    }
    // Spacing: a gap clearly wider than the line pitch on either side of it separates two
    // paragraphs (the space a page puts between them), even when their style is the same.
    let wider = |g: f64, other: f64, size: f64| g.is_finite() && other.is_finite() && g > other * 1.2 + size * 0.1;
    let mut split = vec![false; rows.len()];
    for k in 1..rows.len() {
        let (Some(&g), Some(line)) = (gaps.get(k), first_of(k)) else { continue };
        // Under a row set with a raised drop cap the gap is the cap's, not the paragraph's.
        if line.scanned || !g.is_finite() || raised_cap(k - 1) {
            continue;
        }
        let before = gaps.get(k - 1).copied().unwrap_or(f64::NAN);
        let after = gaps.get(k + 1).copied().unwrap_or(f64::NAN);
        if (wider(g, before, line.size) || wider(g, after, line.size))
            && let Some(s) = split.get_mut(k)
        {
            *s = true;
        }
    }
    for (j, s) in joins.iter_mut().zip(split) {
        *j &= !s;
    }
    joins
}

/// Whether two runs belong to one block element of the structure tree (their marked content's
/// MCIDs lead to it): not just one marked-content sequence, which some producers wrap around a
/// whole page.
fn in_one_tagged_block(a: &TextLine, b: &TextLine) -> bool {
    a.scope.is_some_and(|s| s > usize::MAX / 2) && a.scope == b.scope
}

/// A row's main style: the size, weight and slant most of its characters are set in.
fn main_style(row: &[usize], lines: &[TextLine]) -> Option<(f64, bool, bool)> {
    let mut counts: Vec<((f64, bool, bool), usize)> = Vec::new();
    let row: Vec<&TextLine> = row.iter().filter_map(|i| lines.get(*i)).collect();
    // A run-in heading ("Categories and Subject Descriptors" in bold, then the paragraph's text on
    // its row) is not the row's style: the runs after it are.
    let run_in = row.iter().take_while(|l| l.bold).count();
    let skip = if run_in > 0 && row.iter().skip(run_in).any(|l| !l.bold && l.text.chars().any(|c| !c.is_whitespace())) { run_in } else { 0 };
    for line in row.into_iter().skip(skip) {
        let n = line.text.chars().filter(|c| !c.is_whitespace()).count();
        let key = (line.size, line.bold, line.italic);
        match counts.iter_mut().find(|(k, _)| (k.0 - key.0).abs() < 0.01 && k.1 == key.1 && k.2 == key.2) {
            Some((_, c)) => *c += n,
            None => counts.push((key, n)),
        }
    }
    let mut best: Option<((f64, bool, bool), usize)> = None;
    for (key, n) in counts {
        if best.is_none_or(|(_, b)| n > b) {
            best = Some((key, n));
        }
    }
    best.map(|(k, _)| k)
}

/// Whether two rows are set in the same main style (see [`main_style`]).
fn same_main_style(a: &[usize], b: &[usize], lines: &[TextLine]) -> bool {
    match (main_style(a, lines), main_style(b, lines)) {
        (Some(x), Some(y)) => (x.0 - y.0).abs() <= x.0.max(y.0) * 0.05 && x.1 == y.1 && x.2 == y.2,
        _ => true,
    }
}

/// Whether a row starts a list item: a bullet, or a number or letter followed by `.` or `)`.
fn starts_item(row: &[usize], lines: &[TextLine]) -> bool {
    let bullet =
        |c: char| matches!(c, '•' | '◦' | '▪' | '▫' | '■' | '□' | '●' | '○' | '►' | '▸' | '‣' | '⁃' | '∙' | '✓' | '✔' | '\u{F0B7}' | '\u{F0A7}');
    let Some(text) = row.first().and_then(|i| lines.get(*i)).map(|l| l.text.trim_start()) else { return false };
    let Some(c) = text.chars().next() else { return false };
    if bullet(c) {
        return true;
    }
    // A bullet drawn last on its row, on its own (a right-to-left list's marker is drawn at the
    // row's right end).
    if let Some(last) = row.last().and_then(|i| lines.get(*i)) {
        let tail = last.text.trim_end();
        let token = tail.rsplit(char::is_whitespace).next().unwrap_or_default();
        let mut marker = token.chars();
        let lone = marker.next().is_some_and(bullet) && marker.next().is_none();
        if lone && (row.len() > 1 || tail.len() > token.len()) {
            return true;
        }
    }
    // "[12] Huber, P. J. (1964)." starts a reference whose next rows hang under its text.
    if let Some(inner) = text.strip_prefix('[')
        && let Some((number, rest)) = inner.split_once(']')
        && (1..=3).contains(&number.len())
        && number.chars().all(|c| c.is_ascii_digit())
        && rest.starts_with([' ', '\t'])
    {
        return true;
    }
    let marker: String = text.chars().take_while(char::is_ascii_alphanumeric).collect();
    let rest = text.get(marker.len()..).unwrap_or_default();
    let numbered = !marker.is_empty()
        && (marker.len() <= 3 && marker.chars().all(|c| c.is_ascii_digit()) || marker.len() == 1 && marker.chars().all(|c| c.is_ascii_lowercase()));
    numbered && (rest.starts_with(". ") || rest.starts_with(") ") || rest.starts_with(".\t") || rest == "." || rest == ")")
}

/// Whether upright row `rect` starts a paragraph with a first-line indent under `prev_rect`: it
/// starts well right of the full-width row above (the previous paragraph's last row).
fn indented(prev_rect: [f64; 4], rect: [f64; 4], prev: &TextLine, first: &TextLine) -> bool {
    if !prev.upright() || !first.upright() || prev.rtl || first.rtl {
        return false;
    }
    let indent = rect[0] - prev_rect[0];
    let size = prev.size.max(first.size);
    // Justified rows share their right edge; a centred row isn't indented.
    indent > size * 0.8 && indent < size * 6.0 && (rect[2] - prev_rect[2]).abs() < size * 0.5
}

fn group_layout(lines: &[TextLine], mixed: bool) -> Vec<TextBlock> {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        // The row's body text: its largest run so far (a subscript right after a superscript is
        // off the other's baseline, not off the row's).
        let anchor = rows.last().and_then(|r| r.iter().filter_map(|i| lines.get(*i)).max_by(|a, b| a.size.total_cmp(&b.size)));
        let joins = rows.last().and_then(|r| r.last()).and_then(|i| lines.get(*i)).is_some_and(|prev| {
            // Measured in the previous run's own frame (rotated and mirrored text included):
            // `across` is how far off its baseline the run starts, `gap` how far after its end.
            let (along, across) = prev.origin.frame.coords(line.origin.frame.origin);
            let gap = along - prev.origin.frame.u[1];
            // A superscript or subscript (a smaller run raised or lowered by its own matrix, as
            // Chrome and Word draw them) stays on its row.
            let (small, large) = (prev.size.min(line.size), prev.size.max(line.size));
            // Recognised lines of a scan sit in boxes an OCR engine guessed (and an edit writes a
            // scan line's words again on their ink): side by side, they stay one row while their
            // baselines are within 0.45 of the smaller line's height.
            let scanned = prev.scanned && line.scanned;
            let off_baseline = if mixed && small < large * 0.85 {
                large * 0.45
            } else if scanned {
                small * 0.45
            } else {
                small * 0.2
            };
            let on_row = across.abs() < off_baseline
                || mixed
                    && anchor.is_some_and(|a| {
                        a.size * 0.85 > line.size && same_plane(a, line) && a.origin.frame.coords(line.origin.frame.origin).1.abs() < a.size * 0.45
                    });
            // Justified text spreads the words of a short row across its column: inside one block
            // of the structure tree, a wide gap doesn't end the row.
            let reach = if in_one_tagged_block(prev, line) { 30.0 } else { 1.5 };
            // A vertical line is a paragraph of its own.
            !prev.vertical
                && !line.vertical
                && (mixed || same_style(prev, line))
                && same_plane(prev, line)
                && on_row
                && gap >= -prev.size.min(line.size) * 0.2
                && gap < prev.size.max(line.size) * reach
                // Separate same-style text objects that merely touch or overlap, with no space
                // between them, are separate labels (for example a paragraph dragged against
                // another, #594). Style runs and words separated by a space or gap still join.
                && (prev.origin.bt_op == line.origin.bt_op
                    || gap > prev.size.min(line.size) * 0.01
                    || !same_style(prev, line)
                    // A superscript right after a subscript touches it off its baseline.
                    || across.abs() >= small * 0.2
                    || prev.text.ends_with(char::is_whitespace)
                    || line.text.starts_with(char::is_whitespace))
        });
        if joins && let Some(row) = rows.last_mut() {
            row.push(i);
        } else {
            rows.push(vec![i]);
        }
    }
    let joins = row_joins(&rows, lines, mixed);
    let mut blocks: Vec<TextBlock> = Vec::new();
    for (row_index, row) in rows.into_iter().enumerate() {
        let Some(first) = row.first().and_then(|i| lines.get(*i)) else { continue };
        let Some(rect) = row_rect(&row, lines) else { continue };
        let joins = !blocks.is_empty() && joins.get(row_index).copied().unwrap_or(false);
        if !joins {
            blocks.push(TextBlock {
                text: String::new(),
                editor_text: String::new(),
                spans: Vec::new(),
                rect,
                base_font: first.base_font.clone(),
                size: first.size,
                bold: first.bold,
                italic: first.italic,
                color: first.color,
                rotation: first.rotation(),
                lines: Vec::new(),
                rows: Vec::new(),
                rtl: first.rtl,
                vertical: first.vertical,
                angle: first.angle,
                scanned: first.scanned,
            });
        }
        let Some(block) = blocks.last_mut() else { continue };
        let mut row_text = String::new();
        if !block.rows.is_empty() {
            block.editor_text.push('\n');
        }
        for &index in &row {
            let Some(line) = lines.get(index) else { continue };
            // Some producers position separate words without encoding a space.
            if let Some(prev) = block.lines.last().filter(|i| row.contains(i)).and_then(|i| lines.get(*i))
                && !row_text.ends_with(char::is_whitespace)
                && !line.text.starts_with(char::is_whitespace)
                && line.rect[0] - prev.rect[2] > line.size * 0.12
            {
                row_text.push(' ');
                block.editor_text.push(' ');
            }
            let start = block.editor_text.len();
            block.editor_text.push_str(&line.text);
            block.spans.push((start..block.editor_text.len(), index));
            row_text.push_str(&line.text);
            block.lines.push(index);
        }
        if !block.text.is_empty() {
            if block.text.ends_with('-') {
                block.text.pop();
            } else {
                block.text.push(' ');
            }
        }
        block.text.push_str(row_text.trim_matches(paragraph_separator));
        block.rect = union(block.rect, rect);
        block.rows.push(row);
    }
    blocks
}

/// A row of text shaped for drawing: by the document's own (complete) face, whose program is
/// embedded whole as it is (with its family), or by the look-alike that stands in for it, whose
/// shaped glyphs go into an embedded subset.
pub(super) enum Shaped {
    Source(Vec<u8>, pdfcraft_fonts::source_shaping::ShapedRun, String),
    LookAlike(pdfcraft_fonts::faces::Face, pdfcraft_fonts::source_shaping::ShapedRun),
}

impl Shaped {
    pub(super) fn run(&self) -> &pdfcraft_fonts::source_shaping::ShapedRun {
        match self {
            Shaped::Source(_, run, _) | Shaped::LookAlike(_, run) => run,
        }
    }
}

/// Scripts whose letters change shape with their neighbours or are reordered (Arabic, Syriac,
/// N'Ko, Indic, Myanmar, Khmer...): only a face's own layout tables draw them right. Thai, Lao,
/// Hebrew and combining accents keep their glyphs, as a page draws them.
fn joins(text: &str) -> bool {
    text.chars().any(|c| matches!(u32::from(c), 0x0600..=0x08FF | 0x0900..=0x0DFF | 0x0F00..=0x0FFF | 0x1000..=0x109F | 0x1780..=0x17FF | 0x1800..=0x18AF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF))
}

/// The style the source run of a styled character had: its `/BaseFont`, bold and italic.
pub(super) type SourceStyle<'a> = (&'a str, bool, bool);

/// Shape in the source or an explicitly registered matching full face; text the source font has
/// codes for but whose letters don't join (Thai) is drawn with those codes, as the page draws it
/// (`None`); otherwise the look-alike for the source run's `style` shapes it. Never use interface fonts.
pub(super) fn shape_source(doc: &Document, fonts: &Dict, name: &str, text: &str, style: SourceStyle) -> Result<Option<Shaped>, EditError> {
    if !pdfcraft_fonts::source_shaping::required(text) {
        return Ok(None);
    }
    let source =
        fonts.get(name.as_bytes()).and_then(|f| doc.dict(f)).ok_or_else(|| EditError::Invalid("the shaped text has no font resource".into()))?;
    let source_metrics = Metrics::from_dict(doc, &source);
    let family = source_metrics.base_font.clone();
    let mut candidates = vec![source];
    candidates.extend(
        fonts
            .iter()
            .filter_map(|(_, f)| doc.dict(f))
            .filter(|f| pdfcraft_fonts::embedding::face_key(&Metrics::from_dict(doc, f).base_font) == pdfcraft_fonts::embedding::face_key(&family)),
    );
    for font in candidates {
        if let Some(bytes) = pdfcraft_fonts::pdf::embedded_sfnt(doc, &font)
            && pdfcraft_fonts::embedding::covers(&bytes, text)
            && let Ok(shaped) = pdfcraft_fonts::source_shaping::shape(&bytes, text)
        {
            return Ok(Some(Shaped::Source(bytes, shaped, family)));
        }
    }
    if !joins(text) && fonts.get(name.as_bytes()).and_then(|f| doc.dict(f)).is_some_and(|f| source_encodes(&Metrics::from_dict(doc, &f), text)) {
        return Ok(None);
    }
    let (base_font, bold, italic) = style;
    // The source run's own font gives the look-alike its weight and slant (its descriptor and
    // program, not only its name).
    let own = (source_metrics.base_font == base_font).then_some(&source_metrics);
    if let Some(face) = crate::fallback::face_for(base_font, own, bold, italic, text)
        && face.source == pdfcraft_fonts::faces::Source::LookAlike
        && let Ok(shaped) = face.shape(text)
    {
        return Ok(Some(Shaped::LookAlike(face, shaped)));
    }
    Err(EditError::Invalid("complex text needs the complete source TrueType/OpenType face; load that font before editing".into()))
}

/// Embeds the glyphs `shaped` uses of look-alike `face` as a CID-keyed TrueType subset, code
/// `k + 1` showing glyph `k` of the run (its text is the run's `/ActualText`), and returns its
/// resource name in `fonts`.
fn embed_shaped(
    doc: &mut Document,
    fonts: &mut Dict,
    face: &pdfcraft_fonts::faces::Face,
    shaped: &pdfcraft_fonts::source_shaping::ShapedRun,
) -> Result<String, EditError> {
    use pdfcraft_fonts::subset::{Layout, Style, SubsetGlyph, embed_cid, subset_as};
    let glyphs: Vec<SubsetGlyph> = shaped
        .glyphs
        .iter()
        .map(|g| face.plan_glyph(g.id).map(SubsetGlyph::planned))
        .collect::<Option<_>>()
        .ok_or_else(|| EditError::Invalid(format!("{} lacks a shaped glyph", face.family)))?;
    let subset = subset_as(&Style::of(face), Layout::Cid, &glyphs).map_err(|e| EditError::Invalid(e.to_string()))?;
    // Every code needs a text; a mark shaped into its letter's cluster reads as nothing visible.
    let texts: Vec<String> = shaped.glyphs.iter().map(|g| if g.text.is_empty() { "\u{200B}".to_string() } else { g.text.clone() }).collect();
    let (font, _) = embed_cid(doc, &texts, &subset).map_err(|e| EditError::Invalid(e.to_string()))?;
    let mut name = String::from("PCEdShaped");
    let mut suffix = 0usize;
    while fonts.contains(name.as_bytes()) {
        suffix = suffix.saturating_add(1);
        name = format!("PCEdShaped{suffix}");
    }
    fonts.set(name.as_bytes().to_vec(), Object::Ref(font));
    Ok(name)
}

/// Rewrite visual rows while keeping the source style on each surviving character. Resource
/// names may differ between Unicode subsets of the same face; encoding searches those subsets.
pub(super) fn rewrite_styled_block(
    doc: &mut Document,
    page: usize,
    block: &TextBlock,
    lines: &[TextLine],
    text: Option<&str>,
    style: &BlockStyle,
) -> Result<LineEdit, EditError> {
    // Rows the edit doesn't change keep their operators. When that can't work out (a changed row
    // grows into the next and pushes a kept row down, and that row's text can't be drawn again
    // in its own font), the paragraph is laid out again whole.
    let mut attempt = doc.clone();
    match styled_rewrite(&mut attempt, page, block, lines, text, style, true) {
        Ok(edit) => {
            *doc = attempt;
            Ok(edit)
        }
        Err(_) => styled_rewrite(doc, page, block, lines, text, style, false),
    }
}

fn styled_rewrite(
    doc: &mut Document,
    page: usize,
    block: &TextBlock,
    lines: &[TextLine],
    text: Option<&str>,
    style: &BlockStyle,
    keep: bool,
) -> Result<LineEdit, EditError> {
    let first = block.lines.first().and_then(|i| lines.get(*i)).ok_or_else(|| EditError::Invalid("the paragraph has no source runs".into()))?;
    let draft = match text {
        Some(t) if t != block.text => t,
        _ => &block.editor_text,
    };
    if draft.len() > 4_000_000 {
        return Err(EditError::Invalid("the replacement text is too large".into()));
    }
    if draft == block.editor_text && *style == BlockStyle::default() {
        return Ok(LineEdit { substituted: None });
    }
    let mut ranges: Vec<_> = style.ranges.iter().collect();
    ranges.sort_by_key(|r| r.range.start);
    if ranges.len() > 1024
        || ranges.iter().any(|r| {
            r.range.start >= r.range.end
                || draft.get(r.range.clone()).is_none()
                || [r.size, r.char_spacing, r.scale].iter().flatten().any(|n| !n.is_finite())
                || r.size.is_some_and(|n| n <= 0.0 || n > 14400.0)
                || r.color.is_some_and(|c| c.iter().any(|n| !n.is_finite() || !(0.0..=1.0).contains(n)))
        })
        || ranges.windows(2).any(|r| r[0].range.end > r[1].range.start)
    {
        return Err(EditError::Invalid("text style ranges must be disjoint UTF-8 boundaries with finite formatting (at most 1024 ranges)".into()));
    }
    let mut styled_lines = lines.to_vec();
    // The source run each styled line stands for (copies made for a range's style point back).
    let mut origin_of: Vec<usize> = (0..lines.len()).collect();
    let mut styled_spans = Vec::new();
    let mut underlines = HashMap::new();
    let mut overrides = HashMap::new();
    for (span, source) in block.edited_spans(draft) {
        let mut edges = vec![span.start, span.end];
        for r in &ranges {
            for edge in [r.range.start, r.range.end] {
                if span.contains(&edge) {
                    edges.push(edge);
                }
            }
        }
        edges.sort_unstable();
        edges.dedup();
        for bounds in edges.windows(2) {
            let (Some(start), Some(end)) = (bounds.first().copied(), bounds.get(1).copied()) else { continue };
            let mut index = source;
            let selected = ranges.iter().find(|r| r.range.contains(&start)).copied();
            if selected.is_some() || style.family.is_some() || style.bold.is_some() {
                let default_range = RangeStyle {
                    range: start..end,
                    family: None,
                    resource: None,
                    size: None,
                    color: None,
                    underline: None,
                    char_spacing: None,
                    scale: None,
                };
                let r = selected.unwrap_or(&default_range);
                let mut line = lines.get(source).unwrap_or(first).clone();
                if let Some((family, bold, italic)) =
                    r.family.or(style.family).or_else(|| style.bold.map(|b| (source_family(&line.base_font), b, line.italic)))
                {
                    let base = family.base_font(bold, italic);
                    line.font = format!("PCRange{}", base.replace('-', ""));
                    line.base_font = base.to_owned();
                    line.bold = bold;
                    line.italic = italic;
                }
                if let Some(resource) = &r.resource {
                    line.font = resource.clone();
                }
                if let Some(size) = r.size {
                    line.size = size;
                }
                if let Some(color) = r.color {
                    line.color = color;
                    line.origin.state.fill = vec![Op::new("rg", color.map(Object::Real).to_vec())];
                }
                if let Some(spacing) = r.char_spacing {
                    line.origin.state.char_spacing = spacing / line.origin.k.max(1e-6);
                }
                if let Some(scale) = r.scale {
                    line.origin.state.scale = (scale / 100.0).clamp(0.1, 10.0);
                }
                index = styled_lines.len();
                styled_lines.push(line);
                origin_of.push(source);
                if let Some(r) = selected {
                    overrides.insert(index, r);
                }
                if let Some(underline) = r.underline {
                    underlines.insert(index, underline);
                }
            }
            styled_spans.push((start..end, index));
        }
    }
    let lines = styled_lines.as_slice();
    let p = page_dict(doc, page)?;
    let mut res = p.dict.get(b"Resources").and_then(|r| doc.resolve(r).as_dict().cloned()).unwrap_or_default();
    let mut fonts = font_resources(doc, &res);
    for line in lines.iter().filter(|line| line.font.starts_with("PCRange")) {
        let mut f = Dict::new();
        f.set(b"Type".to_vec(), Object::name("Font"));
        f.set(b"Subtype".to_vec(), Object::name("Type1"));
        f.set(b"BaseFont".to_vec(), Object::name(&line.base_font));
        f.set(b"Encoding".to_vec(), Object::name("WinAnsiEncoding"));
        fonts.set(line.font.as_bytes().to_vec(), Object::Dict(f));
    }
    let mut metrics = std::collections::BTreeMap::new();
    for (name, object) in fonts.iter().take(256) {
        if let Some(font) = doc.resolve(object).as_dict() {
            metrics.insert(String::from_utf8_lossy(name).into_owned(), Metrics::from_dict(doc, font));
        }
    }
    for index in &block.lines {
        if let Some(line) = lines.get(*index)
            && !metrics.contains_key(&line.font)
            && let Some(font) = fonts.get(line.font.as_bytes()).and_then(|f| doc.resolve(f).as_dict().cloned())
        {
            metrics.insert(line.font.clone(), Metrics::from_dict(doc, &font));
        }
    }
    // Spaces a font draws only inside `/ActualText ( )` spans are written that way too.
    {
        let streams = content_streams(doc, &page_dict(doc, page)?.dict);
        let page_ops = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>()).parse().ops;
        for (name, m) in metrics.iter_mut() {
            learn_span_space(m, &page_ops, name.as_bytes());
        }
    }
    if [style.size, style.line_spacing, style.char_spacing, style.scale, style.width].iter().flatten().any(|v| !v.is_finite())
        || style.color.is_some_and(|c| c.iter().any(|v| !v.is_finite()))
    {
        return Err(EditError::Invalid("the paragraph's formatting must use finite numbers".into()));
    }
    let [dx, dy] = style.offset.unwrap_or([0.0, 0.0]);
    if !dx.is_finite() || !dy.is_finite() || style.width.is_some_and(|w| !w.is_finite()) {
        return Err(EditError::Invalid("the paragraph's position and width must be finite".into()));
    }
    // A paragraph keeps its width; a one-row paragraph (upright, left to right) may grow to the
    // page's margin instead of wrapping into a second row, as a one-line one does.
    // Turned (rotated, mirrored) paragraphs are laid out in their first run's frame: along its
    // baseline and up from it, not in page x and y.
    let turned = !first.upright();
    let frame = first.origin.frame;
    // A row's box: in user space for upright text, in the frame (along, up) for turned text.
    let row_box = |row: &[usize]| -> Option<[f64; 4]> {
        if !turned {
            return row_rect(row, lines);
        }
        row.iter()
            .filter_map(|i| lines.get(*i))
            .map(|l| {
                let f = l.origin.frame;
                let (a0, u0) = frame.coords(f.point(f.u[0], 0.0));
                let (a1, _) = frame.coords(f.point(f.u[1], 0.0));
                [a0.min(a1), u0 - l.size * 0.25, a0.max(a1), u0 + l.size * 0.75]
            })
            .reduce(union)
    };
    let block_box = if turned { block.rows.iter().filter_map(|r| row_box(r)).reduce(union).unwrap_or(block.rect) } else { block.rect };
    // A run's start: user space, or the frame's (along, up).
    let start_of = |l: &TextLine| if turned { frame.coords(l.origin.frame.origin) } else { (l.origin.x, l.origin.baseline) };
    let place = |a: f64, u: f64| if turned { frame.point(a, u) } else { (a, u) };
    let own_width = block_box[2] - block_box[0];
    let own_width = if block.rows.len() == 1 && first.upright() && !block.rtl && style.offset.is_none() {
        own_width.max(geometry::room_to_grow(&first.origin.frame, false, [0.0, 0.0], page_dict(doc, page)?.crop(doc)))
    } else {
        own_width
    };
    let width = style.width.unwrap_or(own_width).clamp(1.0, 14_400.0);
    // Each tuple is a character, its source style and an encodable resource name.
    let mut chars = Vec::new();
    let mut substituted = None;
    let mut fallback_names: std::collections::BTreeMap<(String, char), String> = std::collections::BTreeMap::new();
    let mut full_faces: HashMap<String, String> = HashMap::new();
    // What a source font can't show and no other subset or full copy of its face can: drawn with the
    // document's own typeface installed here, or its look-alike (as a line edit does), one fallback
    // font per source font for all of its missing characters.
    let encodable = |metrics: &std::collections::BTreeMap<String, Metrics>, source: &TextLine, s: &str| {
        metrics.get(&source.font).is_some_and(|m| source_encodes(m, s))
            || metrics.iter().any(|(_, m)| {
                pdfcraft_fonts::embedding::face_key(&m.base_font) == pdfcraft_fonts::embedding::face_key(&source.base_font) && source_encodes(m, s)
            })
            || pdfcraft_fonts::embedding::matching_faces(&source.base_font).iter().any(|f| pdfcraft_fonts::embedding::covers(f.bytes, s))
    };
    // The rows of the draft the edit leaves as they were (same text as the paragraph's row, with
    // no formatting asked for): they are kept, not laid out or drawn again.
    let plain = BlockStyle { ranges: Vec::new(), ..style.clone() } == BlockStyle::default() && ranges.is_empty();
    let draft_rows: Vec<&str> = draft.split('\n').collect();
    let editor_rows: Vec<&str> = block.editor_text.split('\n').collect();
    let same_count = draft_rows.len() == editor_rows.len();
    let mut row_kept: Vec<bool> = Vec::with_capacity(draft_rows.len());
    for (i, row) in draft_rows.iter().enumerate() {
        let before_unchanged = row_kept.iter().all(|k| *k);
        row_kept.push(keep && plain && editor_rows.get(i) == Some(row) && !row.trim().is_empty() && (same_count || before_unchanged));
    }
    let breaks: Vec<usize> = draft.match_indices('\n').map(|(i, _)| i).collect();
    let kept_at = |offset: usize| row_kept.get(breaks.partition_point(|b| *b < offset)).copied().unwrap_or(false);
    // Characters the source run shows as part of their word (letters a subset has only inside a
    // ligature glyph, "fi" in "figures").
    let mut word_ok: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for (range, index) in &styled_spans {
        let Some(m) = lines.get(*index).and_then(|l| metrics.get(&l.font)) else { continue };
        let Some(span) = draft.get(range.clone()) else { continue };
        let mut start = None;
        for (at, c) in span.char_indices().chain(std::iter::once((span.len(), ' '))) {
            match (c.is_whitespace(), start) {
                (false, None) => start = Some(at),
                (true, Some(from)) => {
                    if let Some(word) = span.get(from..at)
                        && word.chars().count() > 1
                        && source_encodes(m, word)
                    {
                        word_ok.extend(word.char_indices().map(|(i, _)| range.start + from + i));
                    }
                    start = None;
                }
                _ => {}
            }
        }
    }
    let mut missing: Vec<(usize, String)> = Vec::new();
    if style.resource.is_none() {
        for (range, index) in &styled_spans {
            if overrides.get(index).is_some_and(|r| r.resource.is_some()) {
                continue;
            }
            let source = lines.get(*index).unwrap_or(first);
            let text = draft.get(range.clone()).unwrap_or_default();
            for (at, ch) in text.char_indices().filter(|(_, c)| !c.is_whitespace() && *c != super::SOFT_HYPHEN) {
                let offset = range.start + at;
                if kept_at(offset) || word_ok.contains(&offset) {
                    continue;
                }
                if !encodable(&metrics, source, ch.encode_utf8(&mut [0; 4])) {
                    let at = missing.iter().position(|(i, _)| {
                        lines.get(*i).is_some_and(|l| l.font == source.font && l.bold == source.bold && l.italic == source.italic)
                    });
                    match at.and_then(|a| missing.get_mut(a)) {
                        Some((_, text)) if !text.contains(ch) => text.push(ch),
                        Some(_) => {}
                        None => missing.push((*index, ch.to_string())),
                    }
                }
            }
        }
    }
    let mut outlined: Vec<(String, super::Type3Fallback)> = Vec::new();
    // Standard fonts standing in for what a source font can't show, by resource name: their
    // family, so they are sized to match the source's capitals (as the single-style path does).
    let mut standard_stand_ins: HashMap<String, crate::added::Family> = HashMap::new();
    for (index, text) in missing {
        let Some(source) = lines.get(index) else { continue };
        let own = metrics.get(&source.font);
        if let Some(face) = crate::fallback::face_for(&source.base_font, own, source.bold, source.italic, &text) {
            let fallback = outline_type3(doc, &mut fonts, &face, &text, own)?;
            for name in &fallback.names {
                if let Some(font) = fonts.get(name.as_bytes()).and_then(|f| doc.resolve(f).as_dict().cloned()) {
                    metrics.insert(name.clone(), Metrics::from_dict(doc, &font));
                }
            }
            substituted = Some(fallback.label.clone());
            outlined.push((source.font.clone(), fallback));
        }
    }
    // Whether each character of `chars` is in a kept row.
    let mut kept_chars: Vec<bool> = Vec::new();
    for (range, index) in styled_spans {
        let source = lines.get(index).unwrap_or(first);
        let base = range.start;
        // Soft hyphens are not drawn inside a row (the styled layout doesn't hyphenate).
        for (at, ch) in draft.get(range).unwrap_or_default().char_indices().filter(|(_, c)| *c != super::SOFT_HYPHEN) {
            let offset = base + at;
            kept_chars.truncate(chars.len());
            kept_chars.resize(chars.len(), false);
            kept_chars.push(kept_at(offset));
            if ch == '\n' || kept_at(offset) || word_ok.contains(&offset) {
                chars.push((ch, index, source.font.clone()));
                continue;
            }
            let s = ch.to_string();
            // An invisible format character (a zero-width space after a list bullet, as Word
            // writes) that the source font has no code for needs no glyph: it is left out rather
            // than sent to a standard font that can't encode it either.
            if invisible_format(ch) && !metrics.get(&source.font).is_some_and(|m| source_encodes(m, &s)) {
                continue;
            }
            let name = if let Some(resource) = overrides.get(&index).and_then(|r| r.resource.as_ref()).or(style.resource.as_ref()) {
                if !metrics.get(resource).is_some_and(|m| source_encodes(m, &s)) {
                    return Err(EditError::Invalid(format!("the selected font resource {resource} cannot show U+{:04X}", u32::from(ch))));
                }
                resource.clone()
            } else if metrics.get(&source.font).is_some_and(|m| source_encodes(m, &s)) {
                source.font.clone()
            } else if let Some((name, _)) = metrics.iter().find(|(_, m)| {
                pdfcraft_fonts::embedding::face_key(&m.base_font) == pdfcraft_fonts::embedding::face_key(&source.base_font) && source_encodes(m, &s)
            }) {
                name.clone()
            } else if let Some(face) =
                pdfcraft_fonts::embedding::matching_faces(&source.base_font).into_iter().find(|f| pdfcraft_fonts::embedding::covers(f.bytes, &s))
            {
                let key = face.name();
                if let Some(name) = full_faces.get(&key) {
                    name.clone()
                } else {
                    let name = pdfcraft_fonts::embedding::embed(doc, &mut fonts, face.bytes, face.family).map_err(EditError::Invalid)?;
                    let font = fonts
                        .get(name.as_bytes())
                        .and_then(|f| doc.dict(f))
                        .ok_or_else(|| EditError::Invalid("the full source font could not be loaded".into()))?;
                    metrics.insert(name.clone(), Metrics::from_dict(doc, &font));
                    full_faces.insert(key, name.clone());
                    name
                }
            } else if let Some(name) = outlined
                .iter()
                .find(|(font, f)| *font == source.font && f.codes.contains_key(&ch))
                .and_then(|(_, f)| f.codes.get(&ch).and_then(|(i, _)| f.names.get(*i)))
            {
                name.clone()
            } else {
                let family = source_family(&source.base_font);
                if needs_type3(&s) {
                    let key = (source.base_font.rsplit('+').next().unwrap_or(&source.base_font).to_owned(), ch);
                    if let Some(name) = fallback_names.get(&key) {
                        chars.push((ch, index, name.clone()));
                        continue;
                    }
                    if fallback_names.len() >= MAX_TYPE3_GLYPHS {
                        return Err(EditError::Invalid("the replacement has too many fallback glyphs".into()));
                    }
                    let fallback = type3_font(doc, &mut fonts, &s, family, source.bold, MAX_TYPE3_GLYPHS)?;
                    let name = fallback.names.first().cloned().ok_or_else(no_japanese_font)?;
                    let dict = fonts
                        .get(name.as_bytes())
                        .and_then(|f| doc.resolve(f).as_dict().cloned())
                        .ok_or_else(|| EditError::Invalid("the fallback font could not be loaded".into()))?;
                    metrics.insert(name.clone(), Metrics::from_dict(doc, &dict));
                    substituted = Some(fallback.family.to_string());
                    fallback_names.insert(key, name.clone());
                    name
                } else {
                    // A standard font shows WinAnsi only; refuse plainly what it would turn into '?'.
                    if pdfcraft_fonts::win_ansi_byte(ch).is_none() {
                        return Err(EditError::Invalid(format!("no available font can show U+{:04X} ({ch})", u32::from(ch))));
                    }
                    let base = family.base_font(source.bold, source.italic);
                    let name = format!("PCEd{}", base.replace('-', ""));
                    let mut f = Dict::new();
                    f.set(b"Type".to_vec(), Object::name("Font"));
                    f.set(b"Subtype".to_vec(), Object::name("Type1"));
                    f.set(b"BaseFont".to_vec(), Object::name(base));
                    f.set(b"Encoding".to_vec(), Object::name("WinAnsiEncoding"));
                    metrics.entry(name.clone()).or_insert_with(|| Metrics::from_dict(doc, &f));
                    fonts.set(name.clone().into_bytes(), Object::Dict(f));
                    substituted = Some(base.to_string());
                    standard_stand_ins.insert(name.clone(), family);
                    name
                }
            };
            chars.push((ch, index, name));
        }
    }
    let size_of = |source: &TextLine, index: usize| {
        overrides.get(&index).and_then(|r| r.size).or(style.size).unwrap_or(source.size).max(0.1) / source.origin.k.max(1e-6)
    };
    // The capital height of each source font that has a standard stand-in.
    let own_caps: HashMap<String, Option<f64>> = chars
        .iter()
        .filter(|c| standard_stand_ins.contains_key(&c.2))
        .map(|c| lines.get(c.1).unwrap_or(first))
        .map(|l| (l.font.clone(), fonts.get(l.font.as_bytes()).and_then(|f| doc.resolve(f).as_dict().cloned()).and_then(|d| cap_height(doc, &d))))
        .collect();
    // The size a character is shown at in font `name`: a standard stand-in's matches the source's
    // capitals.
    let sized = |source: &TextLine, index: usize, name: &str| -> f64 {
        let size = size_of(source, index);
        match standard_stand_ins.get(name) {
            Some(family) => matched_size(size, own_caps.get(&source.font).copied().flatten(), standard_cap_height(*family)),
            None => size,
        }
    };
    // The width of a space in each font resource ([`source_space`] looks through the page's other
    // fonts when a font has no space code, which is too much to repeat for every character).
    let space_memo: std::cell::RefCell<HashMap<String, f64>> = std::cell::RefCell::default();
    fn space_of(memo: &std::cell::RefCell<HashMap<String, f64>>, doc: &Document, fonts: &Dict, name: &str, m: &Metrics) -> f64 {
        if let Some(width) = memo.borrow().get(name) {
            return *width;
        }
        let width = source_space(doc, fonts, m);
        memo.borrow_mut().insert(name.to_owned(), width);
        width
    }
    // A source run may carry TJ kerning/justification that is absent from its text state.
    // Keep its measured advance when rebuilding the run instead of making it wrap on entry.
    let mut calibration = HashMap::new();
    for (index, source) in lines.iter().enumerate() {
        if let Some(m) = metrics.get(&source.font) {
            let nominal = source_width(
                m,
                &source.text,
                source.origin.state.font.as_ref().map_or(1.0, |(_, s)| *s),
                space_of(&space_memo, doc, &fonts, &source.font, m),
                source.origin.state.char_spacing,
                source.origin.state.word_spacing,
            ) * source.origin.state.scale
                * source.origin.k;
            let changed_face = style.resource.is_some() || overrides.get(&index).is_some_and(|r| r.family.is_some() || r.resource.is_some());
            // A run the font can't encode back (a glyph whose text no code maps to) has no nominal
            // advance to compare with: it keeps its own scale.
            let measurable = nominal > 0.0 && !changed_face && source_encodes(m, &source.text);
            let factor = if measurable { ((source.rect[2] - source.rect[0]) / nominal).clamp(0.5, 2.0) } else { 1.0 };
            // A run whose measured advance is its nominal one (to rounding) is drawn at its own scale:
            // a near-identity `Tz` draws differently in some viewers (Acrobat rasterises it unhinted).
            let factor = if (factor - 1.0).abs() < 5e-4 { 1.0 } else { factor };
            calibration.insert(index, factor);
        }
    }
    let advance = |item: &(char, usize, String)| -> f64 {
        let source = lines.get(item.1).unwrap_or(first);
        let Some(m) = metrics.get(&item.2) else { return 0.0 };
        source_width(
            m,
            &item.0.to_string(),
            sized(source, item.1, &item.2),
            space_of(&space_memo, doc, &fonts, &item.2, m),
            overrides
                .get(&item.1)
                .and_then(|r| r.char_spacing)
                .or(style.char_spacing)
                .map_or(source.origin.state.char_spacing, |c| c / source.origin.k.max(1e-6)),
            source.origin.state.word_spacing,
        ) * overrides.get(&item.1).and_then(|r| r.scale).or(style.scale).map_or(source.origin.state.scale, |s| (s / 100.0).clamp(0.1, 10.0))
            * source.origin.k
            * calibration.get(&item.1).copied().unwrap_or(1.0)
    };
    let measure = |items: &[(char, usize, String)]| -> Result<f64, EditError> {
        let mut width = 0.0;
        let mut at = 0;
        while let Some(item) = items.get(at) {
            let mut end = at + 1;
            while items.get(end).is_some_and(|v| v.1 == item.1 && v.2 == item.2) {
                end += 1;
            }
            let segment = items.get(at..end).unwrap_or_default();
            let string: String = segment.iter().map(|v| v.0).collect();
            let source = lines.get(item.1).unwrap_or(first);
            if let Some(shaped) = shape_source(doc, &fonts, &item.2, &string, (&source.base_font, source.bold, source.italic))? {
                let shaped = shaped.run();
                let scale =
                    overrides.get(&item.1).and_then(|r| r.scale).or(style.scale).map_or(source.origin.state.scale, |s| (s / 100.0).clamp(0.1, 10.0));
                let spacing = overrides
                    .get(&item.1)
                    .and_then(|r| r.char_spacing)
                    .or(style.char_spacing)
                    .map_or(source.origin.state.char_spacing, |s| s / source.origin.k.max(1e-6));
                width += (shaped.advance * size_of(source, item.1)
                    + spacing * string.chars().count() as f64
                    + source.origin.state.word_spacing * string.matches(' ').count() as f64)
                    * scale
                    * source.origin.k;
            } else {
                width += segment.iter().map(&advance).sum::<f64>();
            }
            at = end;
        }
        Ok(width)
    };
    // Wrap at word boundaries, retaining explicit source row breaks and whitespace, rows no wider
    // than `limit`. Also says whether each row is a kept one (all its characters from a kept row,
    // laid out as before). A row that no longer fits runs on into the rows after it: from there
    // on the paragraph's row breaks are soft and its words are wrapped again (the reflow a longer
    // word needs), instead of leaving a word alone on a row of its own.
    type Rows = Vec<Vec<(char, usize, String)>>;
    let wrap = |limit: f64| -> Result<(Rows, Vec<bool>), EditError> {
        let mut rows: Rows = Vec::new();
        let mut visual_kept: Vec<bool> = Vec::new();
        let mut row = Vec::new();
        let mut row_width = 0.0;
        let mut row_all_kept = true;
        let mut reflowing = false;
        let mut at = 0;
        while at < chars.len() {
            let Some(item) = chars.get(at) else { break };
            if item.0 == '\n' {
                if reflowing {
                    if row.last().is_some_and(|c: &(char, usize, String)| !c.0.is_whitespace()) {
                        let space = (' ', item.1, item.2.clone());
                        row_width += measure(std::slice::from_ref(&space))?;
                        row.push(space);
                    }
                    at += 1;
                    continue;
                }
                visual_kept.push(row_all_kept && !row.is_empty());
                rows.push(std::mem::take(&mut row));
                row_width = 0.0;
                row_all_kept = true;
                at += 1;
                continue;
            }
            let mut end = at + 1;
            if !item.0.is_whitespace() {
                while chars.get(end).is_some_and(|c| !c.0.is_whitespace()) {
                    end += 1;
                }
            }
            let word = chars.get(at..end).unwrap_or_default();
            let kept_word = !reflowing && kept_chars.get(at).copied().unwrap_or(false);
            let w = if kept_word { 0.0 } else { measure(word)? };
            if !row.is_empty() && !item.0.is_whitespace() && !kept_word && row_width + w > limit + 0.5 {
                while row.last().is_some_and(|c: &(char, usize, String)| c.0.is_whitespace()) {
                    row.pop();
                }
                visual_kept.push(false);
                rows.push(std::mem::take(&mut row));
                row_width = 0.0;
                row_all_kept = true;
                reflowing = true;
            }
            row.extend_from_slice(word);
            row_width += w;
            row_all_kept &= kept_word;
            at = end;
        }
        if !row.is_empty() {
            visual_kept.push(row_all_kept);
            rows.push(row);
        }
        Ok((rows, visual_kept))
    };
    let (mut rows, mut visual_kept) = wrap(width)?;
    // A paragraph that grows by rows would draw them over the text below it (the next
    // paragraph's first row then looks bold). Then its rows may be condensed a little instead
    // (to 80 % of their width, with horizontal scaling), and grow only by what that can't take.
    let mut squeeze_rows = false;
    if rows.len() > block.rows.len() && first.upright() && !block.rtl && !block.vertical {
        let leading = block
            .rows
            .windows(2)
            .filter_map(|r| {
                Some((r[0].first().and_then(|i| lines.get(*i))?.origin.baseline - r[1].first().and_then(|i| lines.get(*i))?.origin.baseline).abs())
            })
            .rfind(|v| *v > 0.0)
            .unwrap_or(first.size * 1.2);
        let last = block.rows.last().and_then(|r| r.first()).and_then(|i| lines.get(*i)).unwrap_or(first);
        let extra = (rows.len() - block.rows.len()) as f64;
        let band = [block.rect[0], last.origin.baseline - leading * extra - last.size * 0.3, block.rect[2], last.rect[1]];
        let below = lines.iter().enumerate().take(origin_of.len()).any(|(i, l)| {
            origin_of.get(i) == Some(&i)
                && !block.lines.contains(&i)
                && !l.invisible
                && l.rect[0] < band[2]
                && l.rect[2] > band[0]
                && l.rect[1] < band[3]
                && l.rect[3] > band[1]
        });
        if below {
            (rows, visual_kept) = wrap(width / 0.8)?;
            squeeze_rows = true;
        }
    }
    let is_kept = |row_index: usize| visual_kept.get(row_index).copied().unwrap_or(false);
    for row in rows.iter().enumerate().filter(|(i, _)| !is_kept(*i)).map(|(_, r)| r) {
        let text: String = row.iter().map(|v| v.0).collect();
        // Each run is shaped on its own: a font or style change between two letters that join
        // would break them apart (a change at a space or between unjoined letters doesn't).
        let splits_joined = row.windows(2).any(|w| {
            let (a, b) = (&w[0], &w[1]);
            (a.1 != b.1 || a.2 != b.2) && !a.0.is_whitespace() && !b.0.is_whitespace() && (joins(&a.0.to_string()) || joins(&b.0.to_string()))
        });
        if pdfcraft_fonts::source_shaping::required(&text) && joins(&text) && splits_joined {
            return Err(EditError::Invalid(
                "contextual/bidi text across font or style boundaries needs a uniform full-face row; mixed contextual runs are not yet supported"
                    .into(),
            ));
        }
    }
    let measured: Vec<_> = rows.iter().enumerate().map(|(i, r)| if is_kept(i) { Ok(0.0) } else { measure(r) }).collect::<Result<_, _>>()?;
    let mut shaped_runs = HashMap::new();
    let mut segment_advances = HashMap::new();
    for (row_index, row) in rows.iter().enumerate().filter(|(i, _)| !is_kept(*i)) {
        let mut at = 0;
        while let Some(item) = row.get(at) {
            let mut end = at + 1;
            while row.get(end).is_some_and(|v| v.1 == item.1 && v.2 == item.2) {
                end += 1;
            }
            segment_advances.insert((row_index, at), row.get(at..end).unwrap_or_default().iter().map(&advance).sum::<f64>());
            let string: String = row.get(at..end).unwrap_or_default().iter().map(|v| v.0).collect();
            let source = lines.get(item.1).unwrap_or(first);
            if let Some(shaped) = shape_source(doc, &fonts, &item.2, &string, (&source.base_font, source.bold, source.italic))? {
                shaped_runs.insert((row_index, at), shaped);
            }
            at = end;
        }
    }
    let mut glyph_resources = HashMap::new();
    for (key, shaped) in &shaped_runs {
        let resource = match shaped {
            Shaped::Source(bytes, run, family) => {
                let mappings: Vec<_> = run.glyphs.iter().map(|g| (g.text.clone(), g.id)).collect();
                pdfcraft_fonts::embedding::embed_mapping(doc, &mut fonts, bytes, family, &mappings).map_err(EditError::Invalid)?
            }
            Shaped::LookAlike(face, run) => {
                substituted = Some(format!("{} (look-alike)", face.family));
                embed_shaped(doc, &mut fonts, face, run)?
            }
        };
        glyph_resources.insert(*key, resource);
    }
    // Fonts embedded above may be siblings that change a font's space width.
    space_memo.borrow_mut().clear();
    let n = pdfcraft_content::num;
    let centre = (block_box[0] + block_box[2]) / 2.0;
    let lefts: Vec<_> = block.rows.iter().filter_map(|r| row_box(r).map(|r| r[0])).collect();
    let left_span = lefts.iter().copied().fold(f64::NEG_INFINITY, f64::max) - lefts.iter().copied().fold(f64::INFINITY, f64::min);
    let centered = block.rows.len() > 1
        && left_span > first.size * 0.5
        && block.rows.iter().all(|row| row_box(row).is_some_and(|r| ((r[0] + r[2]) / 2.0 - centre).abs() < first.size));
    let source_leading = block
        .rows
        .windows(2)
        .filter_map(|rows| {
            let a = rows[0].first().and_then(|i| lines.get(*i))?;
            let b = rows[1].first().and_then(|i| lines.get(*i))?;
            Some((start_of(a).1 - start_of(b).1).abs())
        })
        .rfind(|v| *v > 0.0)
        .unwrap_or(first.size * 1.5);
    // Rows the edit leaves as they were (same characters from the same runs in their own fonts,
    // where they were) keep their operators: they are not drawn again.
    let kept: Vec<bool> = rows
        .iter()
        .enumerate()
        .map(|(row_index, row)| {
            let (Some(source_row), Some(old)) = (block.rows.get(row_index), editor_rows.get(row_index)) else { return false };
            let text: String = row.iter().map(|c| c.0).collect();
            is_kept(row_index)
                && !row.is_empty()
                && text.trim_end() == old.trim_end().replace(super::SOFT_HYPHEN, "")
                && row.iter().all(|c| {
                    c.1 < origin_of.len()
                        && origin_of.get(c.1) == Some(&c.1)
                        && source_row.contains(&c.1)
                        && lines.get(c.1).is_some_and(|l| l.font == c.2)
                        && !overrides.contains_key(&c.1)
                })
        })
        .collect();
    let kept_lines: std::collections::HashSet<usize> =
        block.rows.iter().zip(&kept).filter(|(_, k)| **k).flat_map(|(r, _)| r.iter().copied()).collect();
    // What each source run draws again, by the run it came from: it is written where that run was
    // (inside its marked-content sequence, so tagged structure keeps its text), in that run's space.
    let mut chunks: std::collections::BTreeMap<usize, Vec<Chunk>> = std::collections::BTreeMap::new();
    let mut paths: std::collections::BTreeMap<usize, Vec<Op>> = std::collections::BTreeMap::new();
    let mut baseline = start_of(first).1;
    for (row_index, row) in rows.iter().enumerate() {
        let anchor = block.rows.get(row_index).and_then(|r| r.first()).and_then(|i| lines.get(*i));
        if style.line_spacing.is_none()
            && style.size.is_none()
            && let Some(anchor) = anchor
        {
            baseline = start_of(anchor).1;
        }
        let anchor = anchor.unwrap_or(first);
        let step = if style.line_spacing.is_none() && style.size.is_none() {
            source_leading
        } else {
            style.line_spacing.unwrap_or(1.5).clamp(0.5, 5.0) * style.size.unwrap_or(anchor.size)
        };
        if kept.get(row_index).copied().unwrap_or(false) {
            baseline -= step;
            continue;
        }
        let natural = measured.get(row_index).copied().unwrap_or(0.0);
        // A condensed row (see `squeeze_rows`) fits the paragraph's width.
        let squeeze = if squeeze_rows && natural > width + 0.5 { (width / natural).clamp(0.8, 1.0) } else { 1.0 };
        let w = natural * squeeze;
        let align = style.align.unwrap_or(if centered { crate::added::Align::Center } else { crate::added::Align::Left });
        let original_rect = block.rows.get(row_index).and_then(|row| row_box(row)).unwrap_or(block_box);
        let left = if style.width.is_none() && style.align.is_none() { original_rect[0] } else { block_box[0] };
        let available = if style.width.is_none() && style.align.is_none() { original_rect[2] - original_rect[0] } else { width };
        let mut x = left
            + match align {
                crate::added::Align::Center => (available - w) / 2.0,
                crate::added::Align::Right => available - w,
                _ => 0.0,
            };
        let mut pos = 0;
        while pos < row.len() {
            let Some(item) = row.get(pos) else { break };
            let source = lines.get(item.1).unwrap_or(first);
            let mut end = pos + 1;
            while row.get(end).is_some_and(|other| other.1 == item.1 && other.2 == item.2) {
                end += 1;
            }
            let segment = row.get(pos..end).unwrap_or_default();
            let string: String = segment.iter().map(|c| c.0).collect();
            let m = metrics.get(&item.2).ok_or_else(|| EditError::Invalid("the paragraph font is missing".into()))?;
            // The run it is written at, and that run's space.
            let target_index = retarget(origin_of.get(item.1).copied().unwrap_or(item.1), &block.lines, &kept_lines, lines);
            let target = lines.get(target_index).unwrap_or(first);
            let back = Matrix([target.origin.ctm[0], target.origin.ctm[1], target.origin.ctm[2], target.origin.ctm[3], 0.0, 0.0])
                .invert()
                .ok_or_else(|| EditError::Invalid("the paragraph is drawn in a space it cannot be edited in".into()))?;
            let inverse = Matrix(target.origin.ctm).invert().ok_or_else(|| EditError::Invalid("the paragraph has a singular transform".into()))?;
            let mut state = source.origin.state.clone();
            state.font = Some((item.2.clone(), sized(source, item.1, &item.2)));
            if let Some(c) = overrides.get(&item.1).and_then(|r| r.char_spacing).or(style.char_spacing) {
                state.char_spacing = c / source.origin.k.max(1e-6);
            }
            if let Some(s) = overrides.get(&item.1).and_then(|r| r.scale).or(style.scale) {
                state.scale = (s / 100.0).clamp(0.1, 10.0);
            }
            if !shaped_runs.contains_key(&(row_index, pos)) {
                state.scale *= calibration.get(&item.1).copied().unwrap_or(1.0);
            }
            state.scale *= squeeze;
            if let Some([r, g, b]) = overrides.get(&item.1).and_then(|r| r.color).or(style.color) {
                state.fill = vec![Op::new("rg", vec![n(r), n(g), n(b)])];
            }
            let mut tm = Matrix(source.origin.tm).then(&Matrix(source.origin.ctm)).then(&inverse).0;
            // The move asked for (`offset`), folded into the text matrix.
            let (px, py) = place(x, baseline);
            let (ax, ay) = back.apply(px - source.origin.x + dx, py - source.origin.baseline + dy);
            tm[4] += ax;
            tm[5] += ay;
            let list = chunks.entry(target_index).or_default();
            let mut segment_width = segment_advances.get(&(row_index, pos)).copied().unwrap_or(0.0) * squeeze;
            if let Some(shaped) = shaped_runs.get(&(row_index, pos)).map(Shaped::run) {
                let resource = glyph_resources.get(&(row_index, pos)).ok_or_else(|| EditError::Invalid("shaped font is missing".into()))?;
                let mut properties = Dict::new();
                properties.set(b"ActualText".to_vec(), Object::String(PdfString::text(&string)));
                list.push(Chunk::Marked(Op::new("BDC", vec![Object::name("Span"), Object::Dict(properties)])));
                state.font = Some((resource.clone(), size_of(source, item.1)));
                // Absolute glyph matrices preserve marks and contextual positions; font-program
                // codes are separate from Unicode and ToUnicode/ActualText keep logical text.
                let size = size_of(source, item.1);
                let mut extra = 0.0;
                for (i, glyph) in shaped.glyphs.iter().enumerate() {
                    let mut matrix = tm;
                    let x = (glyph.position[0] * size + extra) * state.scale;
                    let y = glyph.position[1] * size;
                    matrix[4] += matrix[0] * x + matrix[2] * y;
                    matrix[5] += matrix[1] * x + matrix[3] * y;
                    let code = u16::try_from(i + 1).map_err(|_| EditError::Invalid("shaped glyph limit".into()))?;
                    list.push(Chunk::Text(
                        state.ops(),
                        matrix,
                        vec![Op::new("Tj", vec![Object::String(PdfString::literal(code.to_be_bytes().to_vec()))])],
                    ));
                    extra += state.char_spacing * glyph.text.chars().count() as f64 + state.word_spacing * glyph.text.matches(' ').count() as f64;
                }
                list.push(Chunk::Marked(Op::new("EMC", vec![])));
                segment_width = (shaped.advance * size + extra) * state.scale * source.origin.k;
            } else {
                let show = source_show(
                    m,
                    &string,
                    sized(source, item.1, &item.2),
                    space_of(&space_memo, doc, &fonts, &item.2, m),
                    state.char_spacing,
                    state.word_spacing,
                )?;
                list.push(Chunk::Text(state.ops(), tm, show));
            }
            if underlines.get(&item.1).copied().or(style.underline) == Some(true) {
                let [r, g, b] = overrides.get(&item.1).and_then(|r| r.color).or(style.color).unwrap_or(source.color);
                let underline_size = size_of(source, item.1) * source.origin.k;
                let (ux0, uy0) = place(x, baseline - underline_size * 0.12);
                let (ux1, uy1) = place(x + segment_width, baseline - underline_size * 0.12);
                let (x0, y0) = back.apply(ux0 - target.origin.ctm[4] + dx, uy0 - target.origin.ctm[5] + dy);
                let (x1, y1) = back.apply(ux1 - target.origin.ctm[4] + dx, uy1 - target.origin.ctm[5] + dy);
                paths.entry(target_index).or_default().extend([
                    Op::new("RG", vec![n(r), n(g), n(b)]),
                    Op::new("w", vec![n(underline_size * 0.06 / target.origin.ctm[2].hypot(target.origin.ctm[3]).max(1e-6))]),
                    Op::new("m", vec![n(x0), n(y0)]),
                    Op::new("l", vec![n(x1), n(y1)]),
                    Op::new("S", vec![]),
                ]);
            }
            x += segment_width;
            pos = end;
        }
        baseline -= step;
    }
    let streams = content_streams(doc, &p.dict);
    let pieces = Pieces::join(&streams.iter().map(|(_, d)| d.as_slice()).collect::<Vec<_>>());
    let ops = pieces.parse().ops;
    // The rows drawn again lose their old operators (and copies drawn over them: fake bold, shadows).
    let members: Vec<_> = block.lines.iter().filter(|i| !kept_lines.contains(i)).filter_map(|i| lines.get(*i)).collect();
    let mut drop = coincident_ops(lines, &members);
    drop.extend(members.iter().flat_map(|l| l.ops.iter().copied()));
    let mut inserts: HashMap<usize, Vec<Op>> = HashMap::new();
    // Operators to write right after the `ET` at an index.
    let mut after_et: HashMap<usize, Vec<Op>> = HashMap::new();
    let targets: std::collections::BTreeSet<usize> = chunks.keys().chain(paths.keys()).copied().collect();
    for index in targets {
        let Some(target) = lines.get(index) else { continue };
        let text = chunks.remove(&index).unwrap_or_default();
        let lines_drawn = paths.remove(&index).unwrap_or_default();
        let o = &target.origin;
        // Clipping text (render modes 4 to 7) adds to the clip only at the end of its text object,
        // and two text objects' clips intersect: it is written inside the run's own text object,
        // never wrapped in `q`/`Q` (which would undo the clip it sets).
        let clipping = text.iter().any(|c| {
            matches!(c, Chunk::Text(state, ..) if state.iter().any(|op| op.is("Tr") && op.operands.first().and_then(Object::as_int).is_some_and(|m| (4..=7).contains(&m))))
        });
        let inside = |text: Vec<Chunk>| -> Vec<Op> {
            let mut group = Vec::new();
            for chunk in text {
                match chunk {
                    Chunk::Text(state, tm, show) => {
                        group.extend(state);
                        group.push(Op::new("Tm", tm.iter().map(|v| n(*v)).collect()));
                        group.extend(show);
                    }
                    Chunk::Marked(op) => group.push(op),
                }
            }
            group.extend(o.state.ops());
            group.push(Op::new("Tm", o.tlm.iter().map(|v| n(*v)).collect()));
            group
        };
        if clipping
            && kept_lines.contains(&index)
            && let Some(last) = target.ops.iter().max().copied()
            && let Some(et) = ops.iter().skip(last).position(|op| op.is("ET")).map(|k| last + k)
        {
            inserts.entry(et).or_default().extend(inside(text));
            if !lines_drawn.is_empty() {
                let mut outside = vec![Op::new("q", vec![])];
                outside.extend(lines_drawn);
                outside.push(Op::new("Q", vec![]));
                inserts.entry(o.bt_op).or_default().extend(outside);
            }
            continue;
        }
        // Text that continues a kept run (typed after it, wrapped onto a new row) follows it in
        // the content, so it reads in order: after the run's text object, in its marked content.
        if kept_lines.contains(&index)
            && let Some(last) = target.ops.iter().max().copied()
            && let Some(et) = ops.iter().skip(last).position(|op| op.is("ET")).map(|k| last + k)
            && !ops.get(last..et).unwrap_or_default().iter().any(|op| matches!(op.op.as_slice(), b"BDC" | b"BMC" | b"EMC"))
        {
            let mut group = vec![Op::new("q", vec![])];
            for chunk in text {
                match chunk {
                    Chunk::Text(state, tm, show) => {
                        group.push(Op::new("BT", vec![]));
                        group.extend(state);
                        group.push(Op::new("Tm", tm.iter().map(|v| n(*v)).collect()));
                        group.extend(show);
                        group.push(Op::new("ET", vec![]));
                    }
                    Chunk::Marked(op) => group.push(op),
                }
            }
            group.extend(lines_drawn);
            group.push(Op::new("Q", vec![]));
            after_et.entry(et).or_default().extend(group);
            continue;
        }
        let start = target.ops.iter().min().copied().unwrap_or(o.bt_op).max(o.bt_op);
        let before = ops.get(o.bt_op..start).unwrap_or_default();
        let marked = before.iter().any(|op| matches!(op.op.as_slice(), b"BDC" | b"BMC" | b"EMC"));
        let shown =
            before.iter().enumerate().any(|(i, op)| matches!(op.op.as_slice(), b"Tj" | b"TJ" | b"'" | b"\"") && !drop.contains(&(o.bt_op + i)));
        let mut group = Vec::new();
        if marked || clipping {
            // The run's marked content opens inside its text object (a marked-content sequence
            // may not span text objects), or the text clips: write the text there, then put the
            // text state and the line matrix back as they were.
            inserts.entry(start).or_default().extend(inside(text));
            if !lines_drawn.is_empty() {
                let mut outside = vec![Op::new("q", vec![])];
                outside.extend(lines_drawn);
                outside.push(Op::new("Q", vec![]));
                inserts.entry(o.bt_op).or_default().extend(outside);
            }
            continue;
        }
        let split = shown;
        group.push(Op::new("q", vec![]));
        for chunk in text {
            match chunk {
                Chunk::Text(state, tm, show) => {
                    group.push(Op::new("BT", vec![]));
                    group.extend(state);
                    group.push(Op::new("Tm", tm.iter().map(|v| n(*v)).collect()));
                    group.extend(show);
                    group.push(Op::new("ET", vec![]));
                }
                Chunk::Marked(op) => group.push(op),
            }
        }
        group.extend(lines_drawn);
        group.push(Op::new("Q", vec![]));
        group.extend(if split { o.state.ops() } else { o.bt_state.ops() });
        if split {
            group.insert(0, Op::new("ET", vec![]));
            group.push(Op::new("BT", vec![]));
            group.push(Op::new("Tm", o.tlm.iter().map(|v| n(*v)).collect()));
        }
        inserts.entry(if split { start } else { o.bt_op }).or_default().extend(group);
    }
    let data = splice(&pieces, &ops, |i| {
        let mut before = inserts.remove(&i).unwrap_or_default();
        match after_et.remove(&i) {
            Some(after) => {
                before.push(Op::new("ET", vec![]));
                before.extend(after);
                (before, false)
            }
            None => (before, !drop.contains(&i)),
        }
    });
    let contents = rewritten_contents(doc, &streams, data);
    res.set(b"Font".to_vec(), Object::Dict(fonts));
    doc.update_dict(p.obj, |d| {
        d.set(b"Contents".to_vec(), contents);
        d.set(b"Resources".to_vec(), Object::Dict(res));
    })?;
    Ok(LineEdit { substituted })
}

/// What a rewrite draws for one source run: text (its state, text matrix and showing operators),
/// or a marked-content operator around shaped glyphs.
enum Chunk {
    Text(Vec<Op>, [f64; 6], Vec<Op>),
    Marked(Op),
}

/// The run new text from source run `index` is written at: the run itself, unless its row is
/// kept as it was (its operators stay), then the nearest run of the paragraph drawn again in the
/// same marked-content scope (after it first), else the run itself.
fn retarget(index: usize, members: &[usize], kept: &std::collections::HashSet<usize>, lines: &[TextLine]) -> usize {
    if !kept.contains(&index) {
        return index;
    }
    let scope = lines.get(index).map(|l| l.scope);
    let candidates = |i: &&usize| !kept.contains(*i) && lines.get(**i).map(|l| l.scope) == scope;
    let at = members.iter().position(|m| *m == index).unwrap_or(0);
    members.iter().skip(at).find(candidates).or_else(|| members.iter().take(at).rev().find(candidates)).copied().unwrap_or(index)
}

/// Zero-width format characters: they shape or break text but draw nothing.
fn invisible_format(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}')
}
