//! Reading order of the lines on a page: columns one after the other, a heading or a paragraph
//! across them before or after them, the cells of a table row by row.
//!
//! Lines are measured along and across the page's text direction (so a crooked scan reads in the
//! same order). Lines side by side on one row that are all short (table cells, a label and its
//! value) read as one unit, left to right (right to left on a right-to-left page). The units are
//! then put in order by two rules (T. M. Breuel, "High Performance Document Layout Analysis",
//! 2003): a unit comes before another below it that it overlaps horizontally; and before one
//! wholly to its right (left, right to left) unless some unit between them, top to bottom,
//! overlaps both (a heading or paragraph across two columns ends the columns above it).

use crate::Line;

/// A line's box measured along (`x`) and across (`y`, down the page) the text direction.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bounds {
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
}

impl Bounds {
    fn yc(&self) -> f32 {
        (self.y0 + self.y1) / 2.0
    }

    fn height(&self) -> f32 {
        self.y1 - self.y0
    }

    /// Whether the two overlap horizontally by more than a little of the narrower (lines of two
    /// blocks side by side may reach slightly into each other's width).
    fn overlaps_x(&self, o: &Bounds) -> bool {
        let overlap = self.x1.min(o.x1) - self.x0.max(o.x0);
        overlap > OVERLAP * (self.x1 - self.x0).min(o.x1 - o.x0)
    }

    fn join(&self, o: &Bounds) -> Bounds {
        Bounds { x0: self.x0.min(o.x0), x1: self.x1.max(o.x1), y0: self.y0.min(o.y0), y1: self.y1.max(o.y1) }
    }
}

/// Words a line may have and still count as a cell (a table cell, a label, a value).
const CELL_WORDS: usize = 4;
/// Empty paper across the page this many (median) line heights tall separates bands read one
/// after the other.
const BAND_GAP: f32 = 2.5;
/// How much of the narrower of two lines must overlap the other horizontally for one to be above
/// the other rather than beside it.
const OVERLAP: f32 = 0.25;
/// How far (a share of the row's height) the middle of a table cell may be from its row's.
const ROW_DRIFT: f32 = 0.2;
/// Pages with more lines than this are put in order row by row only (the ordering below takes
/// time growing with the cube of the number of lines).
const MAX_LINES: usize = 600;

/// Whether two rows of short lines are rows of one table: close together, and every line of the
/// shorter row lined up (left edges, right edges or middles within a line's height) with one of
/// the other's.
fn lined_up(a: &[Bounds], b: &[Bounds]) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let height = a.iter().chain(b).map(Bounds::height).fold(0f32, f32::max);
    let top = a.iter().chain(b).map(|x| x.y0).fold(f32::INFINITY, f32::min);
    let bottom = a.iter().chain(b).map(|x| x.y1).fold(f32::NEG_INFINITY, f32::max);
    // Further apart than three lines of space: not one table.
    if bottom - top > 5.0 * height {
        return false;
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let near = |p: f32, q: f32| (p - q).abs() <= height;
    small.iter().all(|x| large.iter().any(|y| near(x.x0, y.x0) || near(x.x1, y.x1) || near((x.x0 + x.x1) / 2.0, (y.x0 + y.x1) / 2.0)))
}

/// `lines` in reading order; `slope` is the page's skew (the slope of its text lines) and `rtl`
/// whether it reads right to left.
pub(crate) fn reading_order(lines: Vec<Line>, slope: f32, rtl: bool) -> Vec<Line> {
    let norm = (1.0 + slope * slope).sqrt();
    let bounds = |l: &Line| -> Bounds {
        let mut b = Bounds { x0: f32::INFINITY, x1: f32::NEG_INFINITY, y0: f32::INFINITY, y1: f32::NEG_INFINITY };
        for w in &l.words {
            let [l, t, r, bt] = w.rect;
            for (x, y) in [(l, t), (r, t), (l, bt), (r, bt)] {
                let (along, down) = ((x + y * slope) / norm, (y - x * slope) / norm);
                b = Bounds { x0: b.x0.min(along), x1: b.x1.max(along), y0: b.y0.min(down), y1: b.y1.max(down) };
            }
        }
        b
    };
    let mut placed: Vec<(Bounds, Line)> =
        lines.into_iter().filter(|l| !l.words.is_empty()).map(|l| (bounds(&l), l)).filter(|(b, _)| b.x0.is_finite() && b.y0.is_finite()).collect();
    placed.sort_by(|a, b| a.0.yc().total_cmp(&b.0.yc()));
    // Rows: lines whose middles are within half a line of the row's first.
    let mut rows: Vec<Vec<(Bounds, Line)>> = Vec::new();
    for item in placed {
        let joins =
            rows.last().and_then(|row| row.first()).is_some_and(|(f, _)| (item.0.yc() - f.yc()).abs() <= 0.5 * f.height().min(item.0.height()));
        match rows.last_mut() {
            Some(row) if joins => row.push(item),
            _ => rows.push(vec![item]),
        }
    }
    let sort_row = |row: &mut Vec<(Bounds, Line)>| {
        row.sort_by(|a, b| if rtl { b.0.x1.total_cmp(&a.0.x1) } else { a.0.x0.total_cmp(&b.0.x0) });
    };
    let count: usize = rows.iter().map(Vec::len).sum();
    if count > MAX_LINES {
        return rows
            .into_iter()
            .flat_map(|mut row| {
                sort_row(&mut row);
                row.into_iter().map(|(_, l)| l)
            })
            .collect();
    }
    // Units: the cells of a table row (lines side by side, lined up with the cells of the row above
    // or below) are one; every other line is its own. Cells are short lines, and long ones with
    // cells either side (a description column); a long line at either end of a row is running
    // text beside the table (a column of a two-column page), not part of it.
    for row in rows.iter_mut() {
        sort_row(row);
    }
    let cells_of = |row: &Vec<(Bounds, Line)>| -> Vec<usize> {
        // The cells of a table row sit on one line; lines of two blocks side by side drift apart.
        let mut middles: Vec<f32> = row.iter().map(|(b, _)| b.yc()).collect();
        middles.sort_by(f32::total_cmp);
        let middle = middles.get(middles.len() / 2).copied().unwrap_or(0.0);
        let height = row.iter().map(|(b, _)| b.height()).fold(0f32, f32::max);
        let level = |b: &Bounds| (b.yc() - middle).abs() <= ROW_DRIFT * height;
        let short: Vec<bool> = row.iter().map(|(b, l)| l.words.len() <= CELL_WORDS && level(b)).collect();
        let cells: Vec<usize> = (0..row.len())
            .filter(|&k| {
                short.get(k).copied().unwrap_or(false)
                    || (k > 0 && short.get(k - 1).copied().unwrap_or(false) && short.get(k + 1).copied().unwrap_or(false))
            })
            .collect();
        // Two lines far apart, at either side of the page, are two blocks side by side (an
        // address and the invoice's details), not a table row.
        if let [a, b] = cells.as_slice()
            && let (Some((ba, _)), Some((bb, _))) = (row.get(*a), row.get(*b))
            && bb.x0 - ba.x1 > 1.5 * ((ba.x1 - ba.x0) + (bb.x1 - bb.x0))
        {
            return Vec::new();
        }
        if cells.len() >= 2 { cells } else { Vec::new() }
    };
    let cells: Vec<Vec<usize>> = rows.iter().map(cells_of).collect();
    let pick = |i: usize| -> Vec<Bounds> {
        let (Some(row), Some(c)) = (rows.get(i), cells.get(i)) else { return Vec::new() };
        c.iter().filter_map(|&k| row.get(k).map(|r| r.0)).collect()
    };
    let table: Vec<bool> = (0..rows.len())
        .map(|i| {
            let mine = pick(i);
            if mine.is_empty() {
                return false;
            }
            let neighbour = |j: Option<usize>| j.is_some_and(|j| lined_up(&mine, &pick(j)));
            neighbour(i.checked_sub(1)) || neighbour(i.checked_add(1))
        })
        .collect();
    let mut units: Vec<(Bounds, Vec<Line>)> = Vec::new();
    for ((row, cells), is_table) in rows.into_iter().zip(cells).zip(table) {
        let mut unit: Option<(Bounds, Vec<Line>)> = None;
        for (k, (b, l)) in row.into_iter().enumerate() {
            if is_table && cells.contains(&k) {
                match unit.as_mut() {
                    Some((ub, ls)) => {
                        *ub = ub.join(&b);
                        ls.push(l);
                    }
                    None => unit = Some((b, vec![l])),
                }
            } else {
                units.push((b, vec![l]));
            }
        }
        units.extend(unit);
    }
    let n = units.len();
    let boxes: Vec<Bounds> = units.iter().map(|u| u.0).collect();
    // Bands: parts of the page with a wide strip of empty paper across the whole page between
    // them (the header of a letter or invoice, its body) read one after the other.
    let mut heights: Vec<f32> = boxes.iter().map(Bounds::height).collect();
    heights.sort_by(f32::total_cmp);
    let gap = BAND_GAP * heights.get(heights.len() / 2).copied().unwrap_or(0.0);
    let mut by_top: Vec<usize> = (0..n).collect();
    by_top.sort_by(|&a, &b| boxes.get(a).map_or(0.0, |x| x.y0).total_cmp(&boxes.get(b).map_or(0.0, |x| x.y0)));
    let mut band = vec![0usize; n];
    let (mut current, mut bottom) = (0usize, f32::NEG_INFINITY);
    for &i in &by_top {
        let Some(b) = boxes.get(i) else { continue };
        if bottom.is_finite() && b.y0 - bottom > gap {
            current += 1;
        }
        bottom = bottom.max(b.y1);
        if let Some(slot) = band.get_mut(i) {
            *slot = current;
        }
    }
    // before[a] lists the units that must come after a.
    let mut after: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut pending = vec![0usize; n];
    for (i, a) in boxes.iter().enumerate() {
        for (j, b) in boxes.iter().enumerate() {
            if i == j || band.get(i) != band.get(j) {
                continue;
            }
            let first = if a.overlaps_x(b) {
                a.yc() < b.yc()
            } else {
                let beside = if rtl { a.x0 >= b.x1 } else { a.x1 <= b.x0 };
                let (lo, hi) = (a.yc().min(b.yc()), a.yc().max(b.yc()));
                beside && !boxes.iter().enumerate().any(|(k, c)| k != i && k != j && c.yc() > lo && c.yc() < hi && c.overlaps_x(a) && c.overlaps_x(b))
            };
            if first {
                if let Some(v) = after.get_mut(i) {
                    v.push(j);
                }
                if let Some(p) = pending.get_mut(j) {
                    *p += 1;
                }
            }
        }
    }
    // Topological order; among the units free to go next, the topmost (then leftmost, or
    // rightmost) first. A cycle (which the rules don't rule out on odd layouts) is broken the
    // same way.
    let key = |i: usize| {
        boxes.get(i).map_or((usize::MAX, f32::INFINITY, 0.0), |b| (band.get(i).copied().unwrap_or(0), b.y0, if rtl { -b.x1 } else { b.x0 }))
    };
    let earlier = |a: usize, b: usize| {
        let (ka, kb) = (key(a), key(b));
        ka.0.cmp(&kb.0).then(ka.1.total_cmp(&kb.1)).then(ka.2.total_cmp(&kb.2))
    };
    let mut done = vec![false; n];
    let mut order: Vec<usize> = Vec::with_capacity(n);
    while order.len() < n {
        let free = (0..n).filter(|&i| !done.get(i).copied().unwrap_or(true) && pending.get(i) == Some(&0)).min_by(|&a, &b| earlier(a, b));
        let next = free.or_else(|| (0..n).filter(|&i| !done.get(i).copied().unwrap_or(true)).min_by(|&a, &b| earlier(a, b)));
        let Some(i) = next else { break };
        if let Some(d) = done.get_mut(i) {
            *d = true;
        }
        order.push(i);
        for &j in after.get(i).map_or(&[][..], Vec::as_slice) {
            if let Some(p) = pending.get_mut(j) {
                *p = p.saturating_sub(1);
            }
        }
    }
    let mut slots: Vec<Option<Vec<Line>>> = units.into_iter().map(|u| Some(u.1)).collect();
    order.into_iter().filter_map(|i| slots.get_mut(i).and_then(Option::take)).flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Word;

    fn line(text: &str, r: [f32; 4]) -> Line {
        let n = text.split(' ').count().max(1) as f32;
        let w = (r[2] - r[0]) / n;
        Line {
            words: text
                .split(' ')
                .enumerate()
                .map(|(i, t)| Word { text: t.into(), rect: [r[0] + i as f32 * w, r[1], r[0] + (i as f32 + 1.0) * w - 2.0, r[3]], confidence: 1.0 })
                .collect(),
        }
    }

    fn texts(lines: Vec<Line>) -> Vec<String> {
        lines.iter().map(Line::text).collect()
    }

    #[test]
    fn two_columns_read_one_after_the_other_between_a_title_and_a_footer() {
        let body = "one two three four five six";
        let mut lines = vec![line("Title of the paper here", [0.0, 0.0, 600.0, 30.0])];
        for i in 0..4 {
            let y = 50.0 + i as f32 * 30.0;
            lines.push(line(&format!("L{i} {body}"), [0.0, y, 280.0, y + 20.0]));
            lines.push(line(&format!("R{i} {body}"), [320.0, y, 600.0, y + 20.0]));
        }
        lines.push(line("Footer across the whole page", [0.0, 200.0, 600.0, 220.0]));
        let first: Vec<String> = texts(reading_order(lines.into_iter().rev().collect(), 0.0, false))
            .iter()
            .map(|t| t.split(' ').next().unwrap_or("").to_string())
            .collect();
        assert_eq!(first, ["Title", "L0", "L1", "L2", "L3", "R0", "R1", "R2", "R3", "Footer"]);
    }

    #[test]
    fn a_table_reads_row_by_row() {
        let mut lines = Vec::new();
        for (i, row) in [["Item", "Qty", "Price"], ["Logo design", "1", "$650.00"], ["Hosting", "12", "$24.99"]].iter().enumerate() {
            let y = i as f32 * 30.0;
            for (j, cell) in row.iter().enumerate() {
                let x = j as f32 * 200.0;
                lines.push(line(cell, [x, y, x + 120.0, y + 20.0]));
            }
        }
        assert_eq!(
            texts(reading_order(lines.clone(), 0.0, false)),
            ["Item", "Qty", "Price", "Logo design", "1", "$650.00", "Hosting", "12", "$24.99"]
        );
        // Right to left: the rightmost cell first.
        assert_eq!(texts(reading_order(lines, 0.0, true)).first().map(String::as_str), Some("Price"));
    }

    #[test]
    fn a_sidebar_beside_long_lines_reads_after_them() {
        let text = "a long line of text in the main column";
        let mut lines = Vec::new();
        for i in 0..3 {
            let y = i as f32 * 30.0;
            lines.push(line(&format!("M{i} {text}"), [0.0, y, 400.0, y + 20.0]));
            lines.push(line(&format!("S{i}"), [450.0, y, 550.0, y + 20.0]));
        }
        let first: Vec<String> = texts(reading_order(lines, 0.0, false)).iter().map(|t| t.split(' ').next().unwrap_or("").to_string()).collect();
        assert_eq!(first, ["M0", "M1", "M2", "S0", "S1", "S2"]);
    }

    #[test]
    fn short_lines_side_by_side_that_are_no_table_keep_their_columns() {
        // A main column whose job titles and dates share a row with the sidebar's entries.
        let text = "a long line of text in the main column";
        let lines = vec![
            line("Lead Engineer, Meridian", [0.0, 0.0, 250.0, 20.0]),
            line("2021 - present", [300.0, 0.0, 400.0, 20.0]),
            line("linkedin.com/in/jrivera", [450.0, 0.0, 600.0, 20.0]),
            line(&format!("M1 {text}"), [0.0, 30.0, 400.0, 50.0]),
            line("Skills", [450.0, 30.0, 600.0, 50.0]),
            line(&format!("M2 {text}"), [0.0, 60.0, 400.0, 80.0]),
        ];
        let first: Vec<String> = texts(reading_order(lines, 0.0, false)).iter().map(|t| t.split(' ').next().unwrap_or("").to_string()).collect();
        assert_eq!(first, ["Lead", "2021", "M1", "M2", "linkedin.com/in/jrivera", "Skills"]);
    }

    #[test]
    fn odd_input_never_panics() {
        assert!(reading_order(Vec::new(), 0.0, false).is_empty());
        let nan = Line { words: vec![Word { text: "x".into(), rect: [f32::NAN; 4], confidence: 1.0 }] };
        let empty = Line { words: Vec::new() };
        let ok = line("ok", [0.0, 0.0, 10.0, 10.0]);
        assert_eq!(texts(reading_order(vec![nan, empty, ok], 0.1, true)), ["ok"]);
    }
}
