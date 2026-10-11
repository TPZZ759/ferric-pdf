//! Export a PDF ▸ Excel (.xlsx): a worksheet per page. Tables found in the page's text layout
//! become rows of cells, with numbers stored as numbers (thousands separators, currency signs,
//! parenthesised negatives and percentages understood); other text goes down column A in
//! reading order, a row per paragraph.

use crate::{Item, Page, Zip, esc, items};

/// A cell value: a number (with its display format) or text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    Number(f64, Format),
    Text(String),
}

/// How a number is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    /// As written (General).
    General,
    /// Grouped with two decimals: 1,284.50.
    Money,
    /// A percentage: 15%.
    Percent,
}

/// `text` as a cell value: a number when it reads as one ("1,284.50", "$12.00", "(300)",
/// "-4.5", "15%", "€ 9,99" is text: a decimal comma is ambiguous), else text.
pub(crate) fn value(text: &str) -> Value {
    let t = text.trim();
    let as_text = || Value::Text(t.to_string());
    if t.is_empty() || t.chars().count() > 40 {
        return as_text();
    }
    let (neg_paren, inner) = match t.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        Some(s) => (true, s.trim()),
        None => (false, t),
    };
    let (percent, inner) = match inner.strip_suffix('%') {
        Some(s) => (true, s.trim_end()),
        None => (false, inner),
    };
    let (neg_sign, inner) = match inner.strip_prefix('-').or_else(|| inner.strip_prefix('\u{2212}')) {
        Some(s) => (true, s.trim_start()),
        None => (false, inner),
    };
    let currency = inner.starts_with(['$', '£', '€', '¥']);
    let digits = inner.trim_start_matches(['$', '£', '€', '¥']).trim_start();
    let digits = digits.trim_end_matches(['$', '£', '€', '¥']).trim_end();
    // Digits with optional comma groups of three and an optional decimal point.
    let (int, frac) = match digits.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (digits, None),
    };
    let groups: Vec<&str> = int.split(',').collect();
    let grouped_ok = groups.first().is_some_and(|g| !g.is_empty() && g.len() <= if groups.len() > 1 { 3 } else { 15 })
        && groups.iter().skip(1).all(|g| g.len() == 3)
        && groups.iter().all(|g| g.chars().all(|c| c.is_ascii_digit()));
    let frac_ok = frac.is_none_or(|f| !f.is_empty() && f.len() <= 10 && f.chars().all(|c| c.is_ascii_digit()));
    if !grouped_ok || !frac_ok {
        return as_text();
    }
    let plain: String = groups.concat() + &frac.map(|f| format!(".{f}")).unwrap_or_default();
    let Ok(mut n) = plain.parse::<f64>() else { return as_text() };
    if neg_paren || neg_sign {
        n = -n;
    }
    if percent {
        return Value::Number(n / 100.0, Format::Percent);
    }
    let money = currency || groups.len() > 1 || frac.is_some_and(|f| f.len() == 2);
    Value::Number(n, if money { Format::Money } else { Format::General })
}

/// The column letters for 0-based column `c` (A, …, Z, AA, …).
fn column(c: usize) -> String {
    let mut n = c + 1;
    let mut s = Vec::new();
    while n > 0 {
        let r = (n - 1) % 26;
        s.push(b'A' + r as u8);
        n = (n - 1) / 26;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

/// Styles: 0 plain, 1 bold, 2 money, 3 percent, 4 bold money.
fn style(format: Format, bold: bool) -> usize {
    match (format, bold) {
        (Format::Money, true) => 4,
        (Format::Money, false) => 2,
        (Format::Percent, _) => 3,
        (Format::General, true) => 1,
        (Format::General, false) => 0,
    }
}

fn cell_xml(r: usize, c: usize, text: &str, bold: bool) -> String {
    let at = format!("{}{}", column(c), r);
    match value(text) {
        Value::Number(n, f) if n.is_finite() => format!("<c r=\"{at}\" s=\"{}\"><v>{n}</v></c>", style(f, bold)),
        Value::Number(..) => String::new(),
        Value::Text(t) if t.is_empty() => String::new(),
        Value::Text(t) => {
            format!("<c r=\"{at}\" s=\"{}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>", style(Format::General, bold), esc(&t))
        }
    }
}

/// Excel's limits: 1 048 576 rows, and 16 384 columns (tables have at most 63 here).
const MAX_ROWS: usize = 1_048_576;

/// A worksheet for one page: its rows XML and column widths (characters).
fn sheet(items: &[Item]) -> (String, Vec<f64>) {
    let mut rows = String::new();
    let mut widths: Vec<f64> = Vec::new();
    let mut r = 0usize;
    let mut row = |cells: String, r: &mut usize| {
        *r += 1;
        if *r <= MAX_ROWS && !cells.is_empty() {
            rows.push_str(&format!("<row r=\"{r}\">{cells}</row>"));
        }
    };
    for it in items {
        match it {
            Item::Para(b, lvl) => row(cell_xml(r + 1, 0, &b.text, b.bold || *lvl > 0), &mut r),
            Item::Table(t) => {
                // Column widths from the table's grid (points → characters of Calibri 11).
                let mut edges = t.cols.clone();
                edges.push(t.rect[2]);
                for (c, w) in edges.windows(2).map(|w| ((w[1] - w[0]) / 5.5).clamp(6.0, 80.0)).enumerate() {
                    match widths.get_mut(c) {
                        Some(x) => *x = x.max(w),
                        None => widths.push(w),
                    }
                }
                if r > 0 {
                    r += 1;
                }
                for cells in &t.rows {
                    let mut xml = String::new();
                    let mut c = 0;
                    for cell in cells {
                        xml.push_str(&cell_xml(r + 1, c, &cell.text, cell.bold));
                        c += cell.span.max(1);
                    }
                    row(xml, &mut r);
                }
                r += 1;
            }
            Item::Img(_) | Item::PageBreak => {}
        }
    }
    if widths.is_empty() {
        widths.push(60.0);
    }
    (rows, widths)
}

/// An Excel workbook (.xlsx): a worksheet per page ("Page 1", …).
pub fn xlsx(pages: &[Page], title: &str) -> Vec<u8> {
    let all = items(pages);
    // Split the items at page breaks: one list per page.
    let mut per_page: Vec<Vec<&Item>> = vec![Vec::new()];
    for it in &all {
        if matches!(it, Item::PageBreak) {
            per_page.push(Vec::new());
        } else if let Some(p) = per_page.last_mut() {
            p.push(it);
        }
    }
    let mut z = Zip::default();
    let mut types = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
<Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>\
<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>",
    );
    let mut sheets = String::new();
    let mut wb_rels = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rIdStyles\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>",
    );
    for (i, page_items) in per_page.iter().enumerate() {
        let n = i + 1;
        let owned: Vec<Item> = page_items.iter().map(|it| (*it).clone()).collect();
        let (rows, widths) = sheet(&owned);
        let cols: String =
            widths.iter().enumerate().map(|(c, w)| format!("<col min=\"{0}\" max=\"{0}\" width=\"{w:.1}\" customWidth=\"1\"/>", c + 1)).collect();
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
<cols>{cols}</cols><sheetData>{rows}</sheetData></worksheet>"
        );
        z.add(&format!("xl/worksheets/sheet{n}.xml"), xml.as_bytes(), true);
        types.push_str(&format!(
            "<Override PartName=\"/xl/worksheets/sheet{n}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"
        ));
        sheets.push_str(&format!("<sheet name=\"Page {n}\" sheetId=\"{n}\" r:id=\"rIdSheet{n}\"/>"));
        wb_rels.push_str(&format!(
            "<Relationship Id=\"rIdSheet{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{n}.xml\"/>"
        ));
    }
    types.push_str("</Types>");
    wb_rels.push_str("</Relationships>");
    let workbook = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>{sheets}</sheets></workbook>"
    );
    let styles = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
<numFmts count=\"1\"><numFmt numFmtId=\"164\" formatCode=\"#,##0.00\"/></numFmts>\
<fonts count=\"2\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font><font><b/><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts>\
<fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills>\
<borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>\
<cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>\
<cellXfs count=\"5\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/><xf numFmtId=\"0\" fontId=\"1\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyFont=\"1\"/>\
<xf numFmtId=\"164\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\"/><xf numFmtId=\"9\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\"/>\
<xf numFmtId=\"164\" fontId=\"1\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyNumberFormat=\"1\" applyFont=\"1\"/></cellXfs>\
<cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles></styleSheet>";
    let rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
<Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/></Relationships>";
    z.add("[Content_Types].xml", types.as_bytes(), true);
    z.add("_rels/.rels", rels.as_bytes(), true);
    z.add("docProps/core.xml", crate::core_xml(title).as_bytes(), true);
    z.add("xl/workbook.xml", workbook.as_bytes(), true);
    z.add("xl/_rels/workbook.xml.rels", wb_rels.as_bytes(), true);
    z.add("xl/styles.xml", styles.as_bytes(), true);
    z.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_read_as_numbers_with_their_format() {
        assert_eq!(value("1,284.50"), Value::Number(1284.5, Format::Money));
        assert_eq!(value("$12.00"), Value::Number(12.0, Format::Money));
        assert_eq!(value("(300)"), Value::Number(-300.0, Format::General));
        assert_eq!(value("-4.5"), Value::Number(-4.5, Format::General));
        assert_eq!(value("15%"), Value::Number(0.15, Format::Percent));
        assert_eq!(value("42"), Value::Number(42.0, Format::General));
        for t in ["Invoice 2026", "1,28", "12.3.4", "€ 9,99", "", "ab12", "1,2345.00", "Total:"] {
            assert!(matches!(value(t), Value::Text(_)), "{t}");
        }
    }

    #[test]
    fn columns_are_lettered_as_excel_does() {
        assert_eq!(column(0), "A");
        assert_eq!(column(25), "Z");
        assert_eq!(column(26), "AA");
        assert_eq!(column(701), "ZZ");
        assert_eq!(column(702), "AAA");
    }

    #[test]
    fn cells_hold_numbers_or_text() {
        assert_eq!(cell_xml(3, 1, "1,284.50", true), "<c r=\"B3\" s=\"4\"><v>1284.5</v></c>");
        assert!(cell_xml(1, 0, "Item & <cost>", false).contains("t=\"inlineStr\"><is><t xml:space=\"preserve\">Item &amp; &lt;cost&gt;</t>"));
        assert_eq!(cell_xml(1, 0, "  ", false), "");
    }
}
