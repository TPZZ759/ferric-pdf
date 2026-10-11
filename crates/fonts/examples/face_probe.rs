//! `cargo run -p pdfcraft-fonts --example face_probe -- "ABCDEF+Calibri-Bold" [bold] [italic]`:
//! which face edited text in that PDF font would borrow missing glyphs from.
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let base = args.get(1).map_or("Calibri", String::as_str);
    let bold = args.iter().any(|a| a == "bold");
    let italic = args.iter().any(|a| a == "italic");
    let t = std::time::Instant::now();
    match pdfcraft_fonts::faces::face_for(base, bold, italic) {
        Some(f) => println!("{base}: {} ({:?}) in {:?}", f.family, f.source, t.elapsed()),
        None => println!("{base}: no face in {:?}", t.elapsed()),
    }
}
