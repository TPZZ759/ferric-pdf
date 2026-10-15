//! `cargo run -p pdfcraft-ocr --release --example ocr_ladder -- list.tsv out.jsonl [options]`: read
//! many images with one loaded recogniser and write what was read, for measuring accuracy.
//!
//! Each line of `list.tsv` is `image<TAB>language`; images are binary PGM (P5), PPM (P6) or PAM.
//! Each output line is a JSON object: the image, the language, the text (lines joined by `\n`),
//! the time taken in milliseconds, the mean word confidence and the number of low-confidence words.
//!
//! `OCR_FLAGS` (comma-separated) changes the options, to measure each step: `noflatten`,
//! `nobleed`, `nodespeckle`, `nodeskew`, `noupscale`, `noorient`, `noprep` (all of those),
//! `nosecond`, `nomixed`, `accurate`, `auto` (detect the language instead of using the list's).

use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(list), Some(out)) = (args.get(1), args.get(2)) else {
        eprintln!("usage: ocr_ladder list.tsv out.jsonl");
        return;
    };
    let list = match std::fs::read_to_string(list) {
        Ok(s) => s,
        Err(e) => return eprintln!("{list}: {e}"),
    };
    let ocr = match pdfcraft_ocr::Ocr::find() {
        Ok(o) => o,
        Err(e) => return eprintln!("{e}"),
    };
    let flags = std::env::var("OCR_FLAGS").unwrap_or_default();
    let flag = |f: &str| flags.split(',').any(|x| x.trim() == f);
    let mut base = pdfcraft_ocr::Options::default();
    if flag("noprep") {
        base.preprocess = pdfcraft_ocr::Preprocess::NONE;
    }
    let p = &mut base.preprocess;
    p.flatten &= !flag("noflatten");
    p.remove_bleed &= !flag("nobleed");
    p.despeckle &= !flag("nodespeckle");
    p.deskew &= !flag("nodeskew");
    p.upscale &= !flag("noupscale");
    p.orient &= !flag("noorient");
    base.second_opinion = !flag("nosecond");
    base.mixed_scripts = !flag("nomixed");
    base.accurate = flag("accurate");
    eprintln!("options: {base:?}");
    let mut out = match std::fs::File::create(out) {
        Ok(f) => f,
        Err(e) => return eprintln!("{out}: {e}"),
    };
    for row in list.lines().filter(|l| !l.trim().is_empty()) {
        let mut cols = row.split('\t');
        let (Some(path), lang) = (cols.next(), cols.next().unwrap_or("en")) else { continue };
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{path}: {e}");
                continue;
            }
        };
        let Some((w, h, px)) = parse_pnm(&bytes) else {
            eprintln!("{path}: not a PGM/PPM/PAM image");
            continue;
        };
        let t = std::time::Instant::now();
        let options = pdfcraft_ocr::Options { language: if flag("auto") { pdfcraft_ocr::AUTO.into() } else { lang.into() }, ..base.clone() };
        let (text, conf, low, script, skew) = match ocr.recognize_page(px, w, h, &options) {
            Ok(page) => {
                let text = page.lines.iter().map(|l| l.text()).collect::<Vec<_>>().join("\n");
                (text, page.confidence(), page.low_confidence_words(), format!("{:?}", page.script), page.skew)
            }
            Err(e) => (format!("ERROR: {e}"), 0.0, 0, String::new(), 0.0),
        };
        let ms = t.elapsed().as_millis();
        eprintln!("{path} {lang} {ms} ms");
        let _ = writeln!(
            out,
            "{{\"path\":{},\"lang\":{},\"ms\":{ms},\"conf\":{conf:.4},\"low\":{low},\"script\":{},\"skew\":{skew},\"text\":{}}}",
            json(path),
            json(lang),
            json(&script),
            json(&text)
        );
    }
}

fn json(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Width, height and pixels (grey, RGB or RGBA) of a binary PGM, PPM or PAM image.
fn parse_pnm(b: &[u8]) -> Option<(u32, u32, &[u8])> {
    if b.starts_with(b"P7") {
        let end = b.windows(7).position(|w| w == b"ENDHDR\n")? + 7;
        let head = std::str::from_utf8(b.get(..end)?).ok()?;
        let field = |k: &str| head.lines().find_map(|l| l.strip_prefix(k)).and_then(|v| v.trim().parse::<u32>().ok());
        return Some((field("WIDTH ")?, field("HEIGHT ")?, b.get(end..)?));
    }
    if !(b.starts_with(b"P5") || b.starts_with(b"P6")) {
        return None;
    }
    // Magic, width, height, maxval, separated by whitespace (comments are not written by PIL).
    let mut fields = Vec::new();
    let mut i = 2;
    while fields.len() < 3 {
        while b.get(i)?.is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while !b.get(i)?.is_ascii_whitespace() {
            i += 1;
        }
        fields.push(std::str::from_utf8(b.get(start..i)?).ok()?.parse::<u32>().ok()?);
    }
    let (w, h) = (*fields.first()?, *fields.get(1)?);
    Some((w, h, b.get(i + 1..)?))
}
