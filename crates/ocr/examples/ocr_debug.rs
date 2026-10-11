//! `cargo run -p pdfcraft-ocr --release --example ocr_debug -- page.pam [language]`: read a PAM
//! image (as `pdfcraft-cli render --out x.pam` writes) and print every line found, with its box.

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
    let Some((w, h, depth, px)) = parse_pam(&bytes) else { return eprintln!("{path}: not a PAM image") };
    eprintln!("{w}×{h}×{depth}");
    let ocr = match pdfcraft_ocr::Ocr::find() {
        Ok(o) => o,
        Err(e) => return eprintln!("{e}"),
    };
    let t = std::time::Instant::now();
    match ocr.recognize_language(px, w, h, lang) {
        Ok(lines) => {
            for l in &lines {
                let r = l.words.first().map(|w| w.rect).unwrap_or_default();
                println!("[{:5.0} {:5.0}] {}", r[0], r[1], l.text());
            }
            eprintln!("{} lines in {:?}", lines.len(), t.elapsed());
        }
        Err(e) => eprintln!("{e}"),
    }
}

fn parse_pam(b: &[u8]) -> Option<(u32, u32, u32, &[u8])> {
    let end = b.windows(7).position(|w| w == b"ENDHDR\n")? + 7;
    let head = std::str::from_utf8(b.get(..end)?).ok()?;
    let field = |k: &str| head.lines().find_map(|l| l.strip_prefix(k)).and_then(|v| v.trim().parse::<u32>().ok());
    Some((field("WIDTH ")?, field("HEIGHT ")?, field("DEPTH ")?, b.get(end..)?))
}
