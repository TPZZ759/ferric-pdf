//! Guard for drawing TrueType outlines from untrusted font programs.
//!
//! read-fonts 0.41 (under skrifa 0.44 and harfrust 0.12) indexes out of bounds when it reads the
//! points of a simple glyph with no contours but some flag bytes after its instructions (a
//! damaged subset: pdf.js issue 3438 embeds an Arial Bold with hundreds of them). read-fonts 0.44
//! returns an empty outline for such a glyph instead. Until skrifa moves to it, outline drawing of
//! embedded, installed or source programs asks [`drawable`] first and treats the rest as empty.

use skrifa::raw::TableProvider as _;
use skrifa::raw::tables::glyf::{Glyf, Glyph};
use skrifa::raw::tables::loca::Loca;
use skrifa::{FontRef, GlyphId};

/// Composite nesting followed (skrifa itself stops at a similar depth).
const MAX_DEPTH: u8 = 16;
/// Glyph records looked at per question, so a composite fan-out can't make it expensive.
const MAX_VISITS: u32 = 4096;

/// Whether skrifa can draw glyph `gid` of `font` without reaching the read-fonts panic: `false`
/// for a simple glyph with no points but flag data, or a composite using one (or nested too deep).
/// Fonts without `glyf` (CFF, Type 1) are always drawable here.
pub(crate) fn drawable(font: &FontRef<'_>, gid: GlyphId) -> bool {
    let (Ok(loca), Ok(glyf)) = (font.loca(None), font.glyf()) else { return true };
    let mut visits = 0u32;
    ok(&loca, &glyf, gid, 0, &mut visits)
}

fn ok(loca: &Loca<'_>, glyf: &Glyf<'_>, gid: GlyphId, depth: u8, visits: &mut u32) -> bool {
    *visits += 1;
    if depth > MAX_DEPTH || *visits > MAX_VISITS {
        return false;
    }
    match loca.get_glyf(gid, glyf) {
        Ok(Some(Glyph::Simple(s))) => s.num_points() > 0 || s.glyph_data().is_empty(),
        Ok(Some(Glyph::Composite(c))) => c.components().all(|part| ok(loca, glyf, GlyphId::from(part.glyph), depth + 1, visits)),
        // No outline, or an unreadable record: skrifa reports those as errors, it doesn't panic.
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal TrueType font: `head`, `loca` (long) and `glyf` holding `glyphs`.
    fn font(glyphs: &[Vec<u8>]) -> Vec<u8> {
        let mut glyf = Vec::new();
        let mut loca = Vec::new();
        for g in glyphs {
            loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
            glyf.extend_from_slice(g);
            while glyf.len() % 4 != 0 {
                glyf.push(0);
            }
        }
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        head[50..52].copy_from_slice(&1i16.to_be_bytes()); // long loca offsets
        let n = glyphs.len() as u16;
        let mut maxp = vec![0u8; 32];
        maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&n.to_be_bytes());
        for at in [6, 8, 10, 12, 14] {
            maxp[at..at + 2].copy_from_slice(&64u16.to_be_bytes()); // points, contours, composite limits
        }
        maxp[14..16].copy_from_slice(&2u16.to_be_bytes()); // zones
        maxp[28..30].copy_from_slice(&4u16.to_be_bytes()); // component elements
        maxp[30..32].copy_from_slice(&4u16.to_be_bytes()); // component depth
        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
        hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
        hhea[34..36].copy_from_slice(&n.to_be_bytes());
        let hmtx: Vec<u8> = (0..n).flat_map(|_| [0x01, 0xF4, 0, 0]).collect(); // advance 500
        let tables: [(&[u8; 4], Vec<u8>); 6] = [(b"glyf", glyf), (b"head", head), (b"hhea", hhea), (b"hmtx", hmtx), (b"loca", loca), (b"maxp", maxp)];
        let mut out = Vec::new();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0, 64, 0, 2, 0, 0]);
        let mut offset = 12 + 16 * tables.len();
        let mut body = Vec::new();
        for (tag, data) in &tables {
            out.extend_from_slice(*tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            body.extend_from_slice(data);
            while body.len() % 4 != 0 {
                body.push(0);
            }
            offset = 12 + 16 * tables.len() + body.len();
        }
        out.extend_from_slice(&body);
        out
    }

    fn header(contours: i16) -> Vec<u8> {
        let mut g = contours.to_be_bytes().to_vec();
        g.extend_from_slice(&[0; 8]); // bounding box
        g
    }

    /// pdf.js issue 3438: a simple glyph with zero contours followed by flag bytes. skrifa 0.44
    /// panicked drawing it (index out of bounds in read-fonts 0.41); it is refused instead, and the
    /// program-stroke estimate and outline drawing that read every glyph finish.
    #[test]
    fn zero_contour_glyphs_with_flag_bytes_are_not_drawn() {
        // gid 1: a triangle; gid 2: no contours, no instructions, then stray flag bytes;
        // gid 3: a composite of gid 2.
        let mut triangle = header(1);
        triangle.extend_from_slice(&2u16.to_be_bytes()); // last point index
        triangle.extend_from_slice(&0u16.to_be_bytes()); // no instructions
        triangle.extend_from_slice(&[1, 1, 1]); // on-curve flags, long coordinates
        for v in [0i16, 500, -250, 0, 700, 0] {
            triangle.extend_from_slice(&v.to_be_bytes());
        }
        let mut broken = header(0);
        broken.extend_from_slice(&0u16.to_be_bytes());
        broken.extend_from_slice(&[0x11, 0x22, 0x33, 0x44]);
        let mut composite = header(-1);
        composite.extend_from_slice(&0x0002u16.to_be_bytes()); // ARGS_ARE_XY_VALUES, byte args
        composite.extend_from_slice(&2u16.to_be_bytes());
        composite.extend_from_slice(&[0, 0]);
        let bytes = font(&[Vec::new(), triangle, broken, composite]);
        let f = FontRef::new(&bytes).unwrap();
        assert!(drawable(&f, GlyphId::new(0)), "an empty glyph");
        assert!(drawable(&f, GlyphId::new(1)));
        assert!(!drawable(&f, GlyphId::new(2)));
        assert!(!drawable(&f, GlyphId::new(3)), "a composite using the broken glyph");
        assert!(drawable(&f, GlyphId::new(99)), "out of range: skrifa reports it");
        // skrifa reads the font, and every glyph-walking caller finishes.
        assert!(skrifa::MetadataProvider::outline_glyphs(&f).get(GlyphId::new(1)).is_some());
        let _ = crate::weight::program_stroke(&bytes);
    }
}
