//! The "reading colours" view setting (Acrobat's Replace Document Colors): solid text and
//! line-art paints are remapped for readability while rendering. Display only — the document
//! itself never changes. The setting flows into [`hayro::RenderSettings`] through
//! `RenderConfig`.

/// The reading-colours setting for one document. `params: None` means off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReadingColors {
    /// The colours and flags, or `None` when the setting is off.
    pub params: Option<ReadingParams>,
}

/// Colours and flags of the reading-colours mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReadingParams {
    /// The sRGB colour that dark paints are mapped towards.
    pub text: [u8; 3],
    /// The sRGB colour that light paints are mapped towards.
    pub background: [u8; 3],
    /// When `true`, only near-black paints are mapped; lighter ones keep their colour.
    pub only_black: bool,
    /// When `true`, line-art paints are mapped in addition to text paints.
    pub line_art: bool,
    /// When `true`, apply hue-preserving perceptual lightness inversion across the rendered page
    /// (so scanned PDFs and white-background images turn dark while blue/red ink keeps its hue).
    #[serde(default)]
    pub smart_invert: bool,
}

impl ReadingColors {
    /// Black text on a white page.
    pub const BLACK_ON_WHITE: Self = Self {
        params: Some(ReadingParams {
            text: [0x00, 0x00, 0x00],
            background: [0xff, 0xff, 0xff],
            only_black: false,
            line_art: true,
            smart_invert: false,
        }),
    };
    /// White text on a black page.
    pub const WHITE_ON_BLACK: Self = Self {
        params: Some(ReadingParams {
            text: [0xff, 0xff, 0xff],
            background: [0x00, 0x00, 0x00],
            only_black: false,
            line_art: true,
            smart_invert: false,
        }),
    };
    /// Yellow text on a black page.
    pub const YELLOW_ON_BLACK: Self = Self {
        params: Some(ReadingParams {
            text: [0xff, 0xff, 0x00],
            background: [0x00, 0x00, 0x00],
            only_black: false,
            line_art: true,
            smart_invert: false,
        }),
    };
    /// Green text on a black page.
    pub const GREEN_ON_BLACK: Self = Self {
        params: Some(ReadingParams {
            text: [0x00, 0xff, 0x00],
            background: [0x00, 0x00, 0x00],
            only_black: false,
            line_art: true,
            smart_invert: false,
        }),
    };
    /// Hue-preserving Smart Dark Paper: calm obsidian charcoal paper + crisp light text for both
    /// digital vector PDFs and scanned PDFs, keeping signatures, stamps and colours true to hue.
    pub const SMART_DARK: Self = Self {
        params: Some(ReadingParams {
            text: [0xe8, 0xee, 0xf5],
            background: [0x1a, 0x1e, 0x26],
            only_black: true,
            line_art: true,
            smart_invert: true,
        }),
    };
    /// Warm sepia parchment reading comfort for daytime reading.
    pub const WARM_SEPIA: Self = Self {
        params: Some(ReadingParams {
            text: [0x24, 0x1e, 0x17],
            background: [0xf4, 0xec, 0xdc],
            only_black: false,
            line_art: true,
            smart_invert: false,
        }),
    };

    /// Parses tool/settings input. `mode` is one of `off | black-on-white | white-on-black |
    /// yellow-on-black | green-on-black | custom`; `custom` needs `text` and `background` as
    /// `#rrggbb`; the flags override the preset defaults when given. `off` ignores colours.
    /// Errors are actionable strings.
    pub fn parse(mode: &str, text: Option<&str>, background: Option<&str>, only_black: Option<bool>, line_art: Option<bool>) -> Result<Self, String> {
        // Every mode accepts the flags: they override the preset defaults, and are the custom
        // mode's own values.
        let with_flags = |mut colors: Self| {
            if let Some(p) = colors.params.as_mut() {
                if let Some(v) = only_black {
                    p.only_black = v;
                }
                if let Some(v) = line_art {
                    p.line_art = v;
                }
            }
            colors
        };
        match mode {
            "off" => Ok(Self::default()),
            "black-on-white" => Ok(with_flags(Self::BLACK_ON_WHITE)),
            "white-on-black" => Ok(with_flags(Self::WHITE_ON_BLACK)),
            "yellow-on-black" => Ok(with_flags(Self::YELLOW_ON_BLACK)),
            "green-on-black" => Ok(with_flags(Self::GREEN_ON_BLACK)),
            "smart-dark" => Ok(with_flags(Self::SMART_DARK)),
            "sepia" => Ok(with_flags(Self::WARM_SEPIA)),
            "custom" => match (text, background) {
                (None, None) => Err("custom needs text and background as #rrggbb".into()),
                (None, Some(_)) => Err("custom needs text as #rrggbb".into()),
                (Some(_), None) => Err("custom needs background as #rrggbb".into()),
                (Some(text), Some(background)) => Ok(with_flags(Self {
                    params: Some(ReadingParams {
                        text: parse_hex("text", text)?,
                        background: parse_hex("background", background)?,
                        only_black: false,
                        line_art: true,
                        smart_invert: false,
                    }),
                })),
            },
            other => {
                Err(format!("unknown mode {other:?}; expected one of: off, black-on-white, white-on-black, yellow-on-black, green-on-black, custom"))
            }
        }
    }

    /// The mode name for echoes and display: `"off"`, a preset name, or `"custom"`.
    pub fn mode_name(&self) -> &'static str {
        match self.params {
            None => "off",
            Some(params) => {
                if Some(params) == Self::BLACK_ON_WHITE.params {
                    "black-on-white"
                } else if Some(params) == Self::WHITE_ON_BLACK.params {
                    "white-on-black"
                } else if Some(params) == Self::YELLOW_ON_BLACK.params {
                    "yellow-on-black"
                } else if Some(params) == Self::GREEN_ON_BLACK.params {
                    "green-on-black"
                } else if Some(params) == Self::SMART_DARK.params {
                    "smart-dark"
                } else if Some(params) == Self::WARM_SEPIA.params {
                    "sepia"
                } else {
                    "custom"
                }
            }
        }
    }

    /// The text colour as lowercase `#rrggbb`, or `None` when off.
    pub fn text_hex(&self) -> Option<String> {
        self.params.map(|p| hex(p.text))
    }

    /// The background colour as lowercase `#rrggbb`, or `None` when off.
    pub fn background_hex(&self) -> Option<String> {
        self.params.map(|p| hex(p.background))
    }
}

impl From<ReadingParams> for hayro::ColorReplacement {
    fn from(p: ReadingParams) -> Self {
        hayro::ColorReplacement { text: p.text, background: p.background, only_black: p.only_black, line_art: p.line_art }
    }
}

/// Apply hue-preserving perceptual lightness inversion across an RGBA8 page buffer in place.
/// Turns bright white/grey paper (including scanned JPEGs and raster diagrams) into `background`
/// and dark ink into `text`, while preserving the hue of coloured stamps, signatures and charts.
pub(crate) fn apply_smart_invert(rgba: &mut [u8], background: [u8; 3], text: [u8; 3]) {
    let bg = background.map(|v| f32::from(v) / 255.0);
    let tx = text.map(|v| f32::from(v) / 255.0);
    let bg_l = 0.2126 * bg[0] + 0.7152 * bg[1] + 0.0722 * bg[2];
    let tx_l = 0.2126 * tx[0] + 0.7152 * tx[1] + 0.0722 * tx[2];

    // Precompute exact LUT for neutral/near-neutral pixels (95%+ of documents and scans).
    let mut gray_lut = [[0u8; 3]; 256];
    for (i, slot) in gray_lut.iter_mut().enumerate() {
        // Gentle paper snap so slightly off-white scanned paper (240..255) settles cleanly to `background`.
        let norm = (i as f32 / 248.0).min(1.0);
        let t = 1.0 - norm;
        *slot = [
            ((bg[0] + (tx[0] - bg[0]) * t) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((bg[1] + (tx[1] - bg[1]) * t) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((bg[2] + (tx[2] - bg[2]) * t) * 255.0).round().clamp(0.0, 255.0) as u8,
        ];
    }

    for px in rgba.chunks_exact_mut(4) {
        let (r, g, b) = (px[0], px[1], px[2]);
        let hi = r.max(g).max(b);
        let lo = r.min(g).min(b);
        if hi - lo <= 10 {
            let y = ((u32::from(r) * 54 + u32::from(g) * 183 + u32::from(b) * 19) >> 8).min(255) as usize;
            let mapped = gray_lut[y];
            px[0] = mapped[0];
            px[1] = mapped[1];
            px[2] = mapped[2];
            continue;
        }
        let (rf, gf, bf) = (f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0);
        let y = 0.2126 * rf + 0.7152 * gf + 0.0722 * bf;
        let t = 1.0 - (y / (248.0 / 255.0)).min(1.0);
        let y_dst = bg_l + (tx_l - bg_l) * t;

        // Hue-preserving shift: move along neutral axis, then clip chroma uniformly toward y_dst if needed.
        let mut nr = rf - y;
        let mut ng = gf - y;
        let mut nb = bf - y;
        let mut scale = 1.0f32;
        for c in [nr, ng, nb] {
            if y_dst + c > 1.0 && c > 1e-5 {
                scale = scale.min((1.0 - y_dst) / c);
            } else if y_dst + c < 0.0 && c < -1e-5 {
                scale = scale.min(-y_dst / c);
            }
        }
        scale = scale.clamp(0.0, 1.0);
        nr = y_dst + nr * scale;
        ng = y_dst + ng * scale;
        nb = y_dst + nb * scale;

        // Smoothly blend low-chroma tints (yellowed paper / scan cast) with the target dark neutral tone.
        let chroma = f32::from(hi - lo) / 255.0;
        let mix = ((chroma - 10.0 / 255.0) / (36.0 / 255.0)).clamp(0.0, 1.0);
        let base_r = bg[0] + (tx[0] - bg[0]) * t;
        let base_g = bg[1] + (tx[1] - bg[1]) * t;
        let base_b = bg[2] + (tx[2] - bg[2]) * t;

        px[0] = ((base_r + (nr - base_r) * mix) * 255.0).round().clamp(0.0, 255.0) as u8;
        px[1] = ((base_g + (ng - base_g) * mix) * 255.0).round().clamp(0.0, 255.0) as u8;
        px[2] = ((base_b + (nb - base_b) * mix) * 255.0).round().clamp(0.0, 255.0) as u8;
    }
}

/// Parses a colour given as `#rrggbb` — exactly this shape, either case of digits. The error
/// names the argument and the expected shape.
fn parse_hex(name: &str, value: &str) -> Result<[u8; 3], String> {
    let invalid = || format!("invalid {name} colour {value:?}; expected #rrggbb (six hex digits, e.g. #00ff00)");
    let Some(digits) = value.strip_prefix('#') else { return Err(invalid()) };
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    let mut rgb = [0u8; 3];
    for (i, channel) in rgb.iter_mut().enumerate() {
        // Length and charset are checked above, so the parse cannot actually fail; the mapping
        // only keeps it total without panicking.
        *channel = u8::from_str_radix(&digits[i * 2..i * 2 + 2], 16).map_err(|_| invalid())?;
    }
    Ok(rgb)
}

/// Formats sRGB bytes as lowercase `#rrggbb`.
fn hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_round_trips_every_mode() {
        let off = ReadingColors::parse("off", None, None, None, None).unwrap();
        assert_eq!(off, ReadingColors::default());
        assert_eq!(off.mode_name(), "off");
        assert_eq!(off.text_hex(), None);
        assert_eq!(off.background_hex(), None);
        // `off` ignores colour and flag arguments.
        assert_eq!(ReadingColors::parse("off", Some("zzz"), Some("#000000"), Some(true), Some(false)).unwrap(), off);

        for (mode, text, background) in [
            ("black-on-white", "#000000", "#ffffff"),
            ("white-on-black", "#ffffff", "#000000"),
            ("yellow-on-black", "#ffff00", "#000000"),
            ("green-on-black", "#00ff00", "#000000"),
        ] {
            let colors = ReadingColors::parse(mode, None, None, None, None).unwrap();
            assert_eq!(colors.mode_name(), mode, "{mode}");
            assert_eq!(colors.text_hex().as_deref(), Some(text), "{mode}");
            assert_eq!(colors.background_hex().as_deref(), Some(background), "{mode}");
            let params = colors.params.unwrap();
            assert!(!params.only_black && params.line_art, "{mode}");
        }

        // The flags override the preset defaults; a changed preset is no longer one.
        let overridden = ReadingColors::parse("white-on-black", None, None, Some(true), Some(false)).unwrap();
        let params = overridden.params.unwrap();
        assert!(params.only_black && !params.line_art);
        assert_eq!(overridden.mode_name(), "custom");

        // `custom` takes either case of hex and echoes lowercase.
        let custom = ReadingColors::parse("custom", Some("#AaBbCc"), Some("#123456"), Some(true), None).unwrap();
        assert_eq!(custom.mode_name(), "custom");
        assert_eq!(custom.text_hex().as_deref(), Some("#aabbcc"));
        assert_eq!(custom.background_hex().as_deref(), Some("#123456"));
        let params = custom.params.unwrap();
        assert!(params.only_black && params.line_art);
    }

    #[test]
    fn parse_rejects_unknown_mode() {
        assert_eq!(
            ReadingColors::parse("nope", None, None, None, None),
            Err("unknown mode \"nope\"; expected one of: off, black-on-white, white-on-black, yellow-on-black, green-on-black, custom".to_string())
        );
    }

    #[test]
    fn parse_rejects_malformed_hex() {
        for bad in ["zzz", "000000", "#000", "#0000000", "#00g000", ""] {
            assert_eq!(
                ReadingColors::parse("custom", Some(bad), Some("#000000"), None, None),
                Err(format!("invalid text colour {bad:?}; expected #rrggbb (six hex digits, e.g. #00ff00)")),
                "{bad}"
            );
        }
        assert_eq!(
            ReadingColors::parse("custom", Some("#000000"), Some("ffffff"), None, None),
            Err("invalid background colour \"ffffff\"; expected #rrggbb (six hex digits, e.g. #00ff00)".to_string())
        );
    }

    #[test]
    fn parse_rejects_custom_missing_colours() {
        assert_eq!(ReadingColors::parse("custom", None, None, None, None), Err("custom needs text and background as #rrggbb".to_string()));
        assert_eq!(ReadingColors::parse("custom", None, Some("#000000"), None, None), Err("custom needs text as #rrggbb".to_string()));
        assert_eq!(ReadingColors::parse("custom", Some("#000000"), None, None, None), Err("custom needs background as #rrggbb".to_string()));
    }

    #[test]
    fn smart_invert_darkens_paper_lightens_ink_and_preserves_hues() {
        let p = ReadingColors::SMART_DARK.params.unwrap();
        // White paper, black ink, cobalt blue signature, crimson red stamp.
        let mut rgba = vec![
            255, 255, 255, 255, // paper
            0, 0, 0, 255, // black text
            20, 80, 210, 255, // blue signature
            200, 30, 30, 255, // red stamp
        ];
        apply_smart_invert(&mut rgba, p.background, p.text);
        // White paper -> dark charcoal background.
        assert_eq!(&rgba[0..3], &p.background);
        // Black ink -> crisp light text.
        assert_eq!(&rgba[4..7], &p.text);
        // Blue signature stays clearly blue-dominant (B > R and B > G).
        assert!(rgba[10] > rgba[8] + 35 && rgba[10] > rgba[9] + 20, "blue shifted: {:?}", &rgba[8..11]);
        // Red stamp stays clearly red-dominant (R > G and R > B).
        assert!(rgba[12] > rgba[13] + 35 && rgba[12] > rgba[14] + 35, "red shifted: {:?}", &rgba[12..15]);
        // Round-trip preset parsing works.
        assert_eq!(ReadingColors::parse("smart-dark", None, None, None, None).unwrap(), ReadingColors::SMART_DARK);
        assert_eq!(ReadingColors::parse("sepia", None, None, None, None).unwrap(), ReadingColors::WARM_SEPIA);
    }
}
