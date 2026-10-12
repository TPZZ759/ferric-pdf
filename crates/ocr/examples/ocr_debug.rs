//! `cargo run -p pdfcraft-ocr --release --example ocr_debug -- page.pam [language]`: read a PAM
//! image (as `pdfcraft-cli render --out x.pam` writes), or a binary PGM or PPM, and print every
//! line found, with its box.

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(path) = args.get(1) else {
        eprintln!("usage: ocr_debug page.pam [language]");
        return;
    };
    let lang = args.get(2).map_or("en", String::as_str);
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => return eprintln!("{path}: {e}"),
    };
    let Some((w, h, px)) = parse_pnm(&bytes) else { return eprintln!("{path}: not a PAM, PGM or PPM image") };
    eprintln!("{w}×{h}, {} bytes", px.len());
    let ocr = match pdfcraft_ocr::Ocr::find() {
        Ok(o) => o,
        Err(e) => return eprintln!("{e}"),
    };
    let t = std::time::Instant::now();
    match ocr.recognize_page(px, w, h, &pdfcraft_ocr::Options::language(lang)) {
        Ok(page) => {
            for l in &page.lines {
                let r = l.words.first().map(|w| w.rect).unwrap_or_default();
                println!("[{:5.0} {:5.0}] {}", r[0], r[1], l.text());
            }
            eprintln!("{} lines in {:?}; {:?}, skew {}°, confidence {:.3}", page.lines.len(), t.elapsed(), page.script, page.skew, page.confidence());
        }
        Err(e) => eprintln!("{e}"),
    }
}

/// Width, height and pixels (grey, RGB or RGBA) of a binary PGM, PPM or PAM image.
fn parse_pnm(b: &[u8]) -> Option<(u32, u32, &[u8])> {
    if b.starts_with(b"P7") {
        let end = b.windows(7).position(|w| {
            w == b"ENDHDR
"
        })? + 7;
        let head = std::str::from_utf8(b.get(..end)?).ok()?;
        let field = |k: &str| head.lines().find_map(|l| l.strip_prefix(k)).and_then(|v| v.trim().parse::<u32>().ok());
        return Some((field("WIDTH ")?, field("HEIGHT ")?, b.get(end..)?));
    }
    if !(b.starts_with(b"P5") || b.starts_with(b"P6")) {
        return None;
    }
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
    Some((*fields.first()?, *fields.get(1)?, b.get(i + 1..)?))
}
