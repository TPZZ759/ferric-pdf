//! Arabic presentation forms read back as the letters they show.
//!
//! PDF writers map each shaped Arabic glyph (ToUnicode) to the character the font's cmap gives
//! it: a joined letter to its presentation form (U+FB50–U+FDFF, U+FE70–U+FEFF: `ﺳ` for `س`, `ﻻ`
//! for `لا`). Copy, search and edit want the letters a person types, so text read from a page
//! goes through [`normalize_presentation_forms`]: NFKC for those two blocks only, every other
//! character as it is. The letters of a ligature come out in logical (typing) order, so a
//! right-to-left line reversed glyph by glyph still reads right.

use unicode_normalization::UnicodeNormalization;

/// The Arabic Presentation Forms-A and -B blocks.
fn presentation_form(c: char) -> bool {
    matches!(u32::from(c), 0xFB50..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Letters only Persian, Urdu and related languages use (and their presentation forms).
pub fn persian_or_urdu(c: char) -> bool {
    matches!(u32::from(c), 0x067E | 0x0686 | 0x0698 | 0x06A9 | 0x06AF | 0x0679 | 0x0688 | 0x0691 | 0x06BA | 0x06D2 | 0x06D3 | 0xFB56..=0xFB95 | 0xFBA0..=0xFBAB | 0xFBAE..=0xFBB1)
}

/// `s` with its Arabic presentation forms replaced by the letters they show (NFKC), or `None`
/// when it has none. Fonts share the initial and medial forms of yeh and heh between Arabic and
/// Persian (the Persian codes U+FBFE, U+FBFF, U+FBAC, U+FBAD): they read as the Arabic letters
/// unless `persian` (the text around uses letters only Persian or Urdu have, [`persian_or_urdu`]).
pub fn normalize_presentation_forms(s: &str, persian: bool) -> Option<String> {
    if !s.chars().any(presentation_form) {
        return None;
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if !presentation_form(c) {
            out.push(c);
            continue;
        }
        let c = match u32::from(c) {
            0xFBFE | 0xFBFF if !persian => '\u{064A}',
            0xFBAC | 0xFBAD if !persian => '\u{0647}',
            _ => c,
        };
        out.extend(std::iter::once(c).nfkc());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_forms_read_as_letters_in_logical_order() {
        let n = |s: &str| normalize_presentation_forms(s, false);
        // Isolated, final, initial and medial forms; the lam-alef ligature in typing order.
        assert_eq!(n("\u{FEB3}\u{FEE0}\u{FE8E}\u{FEE1}").as_deref(), Some("سلام"));
        assert_eq!(n("\u{FEFB}").as_deref(), Some("لا"));
        assert_eq!(n("\u{FDF2}").as_deref(), Some("الله"));
        // Forms-A (Persian peh) and yeh shared between Arabic and Persian.
        assert_eq!(n("\u{FB58}").as_deref(), Some("\u{067E}"));
        assert_eq!(n("\u{FBFE}").as_deref(), Some("\u{064A}"));
        assert_eq!(normalize_presentation_forms("\u{FBFE}", true).as_deref(), Some("\u{06CC}"));
        // Other text is left alone, even what NFKC would change elsewhere.
        assert_eq!(n("abc ﬁ ① مرحبا"), None);
        assert_eq!(n("x\u{FEB3}y ﬁ").as_deref(), Some("xسy ﬁ"));
        assert_eq!(n(""), None);
    }

    #[test]
    fn persian_letters_are_told_apart() {
        assert!(persian_or_urdu('\u{067E}'));
        assert!(!persian_or_urdu('\u{0628}'));
    }
}
