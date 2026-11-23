//! Design tokens and egui style (plan/acrobat/02-ui-ux.md §1: neutral chrome, white panels,
//! one blue accent; Dark Gray keeps pages white). Every custom widget reads `Tokens::get`.

use std::sync::Arc;

use egui::epaint::text::{FontTweak, HintingTarget, SmoothHinting};
use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Rect, Response, Stroke, Vec2, Visuals};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ThemeKind {
    #[default]
    Light,
    Dark,
}

/// Light viewer chrome themes (PDF pages always stay crisp white).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum LightTheme {
    /// Crisp cool Fluent porcelain & cool slate.
    #[default]
    Porcelain,
    /// Colour-neutral studio silver for accurate print proofing.
    Silver,
    /// Soft paper-warm alabaster & stone for gentle daytime reading.
    Alabaster,
    /// Cool airy mist-blue executive workspace.
    Frost,
}

impl LightTheme {
    pub const ALL: [Self; 4] = [Self::Porcelain, Self::Silver, Self::Alabaster, Self::Frost];

    pub fn label(self) -> &'static str {
        match self {
            Self::Porcelain => "Porcelain Slate",
            Self::Silver => "Classic Silver",
            Self::Alabaster => "Warm Alabaster",
            Self::Frost => "Nordic Frost",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Porcelain => "porcelain",
            Self::Silver => "silver",
            Self::Alabaster => "alabaster",
            Self::Frost => "frost",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.id().eq_ignore_ascii_case(s.trim()))
    }

    /// Preview swatch `(pasteboard, chrome)` for the quick switcher.
    pub fn swatch(self) -> (Color32, Color32) {
        let t = Tokens::for_spec(ThemeSpec { kind: ThemeKind::Light, light: self, dark: DarkTheme::Obsidian, accent: AccentColor::Blue });
        (t.pasteboard, t.panel)
    }
}

/// Dark viewer chrome themes (PDF pages stay crisp white unless Reading Colours is enabled).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum DarkTheme {
    /// Modern Fluent 11 deep obsidian charcoal.
    #[default]
    Obsidian,
    /// Executive deep sapphire-navy studio.
    Midnight,
    /// Classic colour-neutral dark grey (zero blue tint, ideal for print proofing).
    Graphite,
    /// Ultra-deep black for OLED displays and maximum focus.
    Pitch,
    /// Warm dark charcoal/espresso to reduce blue-light fatigue.
    Espresso,
}

impl DarkTheme {
    pub const ALL: [Self; 5] = [Self::Obsidian, Self::Midnight, Self::Graphite, Self::Pitch, Self::Espresso];

    pub fn label(self) -> &'static str {
        match self {
            Self::Obsidian => "Obsidian Dark",
            Self::Midnight => "Midnight Navy",
            Self::Graphite => "Graphite Pro",
            Self::Pitch => "Pure Pitch (OLED)",
            Self::Espresso => "Warm Charcoal",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Obsidian => "obsidian",
            Self::Midnight => "midnight",
            Self::Graphite => "graphite",
            Self::Pitch => "pitch",
            Self::Espresso => "espresso",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.id().eq_ignore_ascii_case(s.trim()))
    }

    /// Preview swatch `(pasteboard, chrome)` for the quick switcher.
    pub fn swatch(self) -> (Color32, Color32) {
        let t = Tokens::for_spec(ThemeSpec { kind: ThemeKind::Dark, light: LightTheme::Porcelain, dark: self, accent: AccentColor::Blue });
        (t.pasteboard, t.card)
    }
}

/// Selectable viewer accent colour (active tabs, buttons, highlights, focus rings).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum AccentColor {
    #[default]
    Blue,
    Indigo,
    Teal,
    Green,
    Amber,
    Ruby,
    Slate,
}

impl AccentColor {
    pub const ALL: [Self; 7] = [Self::Blue, Self::Indigo, Self::Teal, Self::Green, Self::Amber, Self::Ruby, Self::Slate];

    pub fn label(self) -> &'static str {
        match self {
            Self::Blue => "Fluent Blue",
            Self::Indigo => "Royal Indigo",
            Self::Teal => "Emerald Teal",
            Self::Green => "Forest Green",
            Self::Amber => "Warm Amber",
            Self::Ruby => "Crimson Ruby",
            Self::Slate => "Monochrome Slate",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Blue => "blue",
            Self::Indigo => "indigo",
            Self::Teal => "teal",
            Self::Green => "green",
            Self::Amber => "amber",
            Self::Ruby => "ruby",
            Self::Slate => "slate",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id().eq_ignore_ascii_case(s.trim()))
    }

    /// Swatch dot colour shown in the theme picker.
    pub fn swatch(self) -> Color32 {
        match self {
            Self::Blue => Color32::from_rgb(0x1D, 0x76, 0xDB),
            Self::Indigo => Color32::from_rgb(0x63, 0x66, 0xF1),
            Self::Teal => Color32::from_rgb(0x0D, 0x94, 0x88),
            Self::Green => Color32::from_rgb(0x16, 0xA3, 0x4A),
            Self::Amber => Color32::from_rgb(0xD9, 0x77, 0x06),
            Self::Ruby => Color32::from_rgb(0xE1, 0x1D, 0x48),
            Self::Slate => Color32::from_rgb(0x64, 0x74, 0x8B),
        }
    }

    /// `(accent, accent_text, accent_soft, selected, badge_new)` tuned for WCAG AA contrast.
    fn palette(self, dark: bool) -> (Color32, Color32, Color32, Color32, Color32) {
        if dark {
            match self {
                Self::Blue => (
                    Color32::from_rgb(0x3B, 0x9E, 0xFF),
                    Color32::from_rgb(0x7C, 0xC2, 0xFF),
                    Color32::from_rgb(0x17, 0x31, 0x52),
                    Color32::from_rgb(0x1B, 0x3B, 0x66),
                    Color32::from_rgb(0x2F, 0x8D, 0xF0),
                ),
                Self::Indigo => (
                    Color32::from_rgb(0x81, 0x8C, 0xF8),
                    Color32::from_rgb(0xA5, 0xB4, 0xFC),
                    Color32::from_rgb(0x23, 0x26, 0x54),
                    Color32::from_rgb(0x2D, 0x31, 0x6B),
                    Color32::from_rgb(0x63, 0x66, 0xF1),
                ),
                Self::Teal => (
                    Color32::from_rgb(0x2D, 0xD4, 0xBF),
                    Color32::from_rgb(0x5E, 0xEA, 0xD4),
                    Color32::from_rgb(0x13, 0x38, 0x36),
                    Color32::from_rgb(0x18, 0x49, 0x46),
                    Color32::from_rgb(0x14, 0xB8, 0xA6),
                ),
                Self::Green => (
                    Color32::from_rgb(0x4A, 0xDE, 0x80),
                    Color32::from_rgb(0x86, 0xEF, 0xAC),
                    Color32::from_rgb(0x14, 0x37, 0x23),
                    Color32::from_rgb(0x1A, 0x49, 0x2E),
                    Color32::from_rgb(0x22, 0xC5, 0x5E),
                ),
                Self::Amber => (
                    Color32::from_rgb(0xFB, 0xBF, 0x24),
                    Color32::from_rgb(0xFC, 0xD3, 0x4D),
                    Color32::from_rgb(0x3E, 0x2C, 0x10),
                    Color32::from_rgb(0x52, 0x39, 0x13),
                    Color32::from_rgb(0xF5, 0x9E, 0x0B),
                ),
                Self::Ruby => (
                    Color32::from_rgb(0xFB, 0x71, 0x85),
                    Color32::from_rgb(0xFD, 0xA4, 0xAF),
                    Color32::from_rgb(0x47, 0x18, 0x25),
                    Color32::from_rgb(0x5E, 0x1F, 0x30),
                    Color32::from_rgb(0xF4, 0x3F, 0x5E),
                ),
                Self::Slate => (
                    Color32::from_rgb(0x94, 0xA3, 0xB8),
                    Color32::from_rgb(0xCB, 0xD5, 0xE1),
                    Color32::from_rgb(0x26, 0x2D, 0x38),
                    Color32::from_rgb(0x32, 0x3B, 0x4A),
                    Color32::from_rgb(0x64, 0x74, 0x8B),
                ),
            }
        } else {
            match self {
                Self::Blue => (
                    Color32::from_rgb(0x0F, 0x6C, 0xBD),
                    Color32::from_rgb(0x0B, 0x53, 0x94),
                    Color32::from_rgb(0xE8, 0xF3, 0xFC),
                    Color32::from_rgb(0xDC, 0xEB, 0xFA),
                    Color32::from_rgb(0x0F, 0x6C, 0xBD),
                ),
                Self::Indigo => (
                    Color32::from_rgb(0x4F, 0x46, 0xE5),
                    Color32::from_rgb(0x37, 0x30, 0xA3),
                    Color32::from_rgb(0xEE, 0xF0, 0xFF),
                    Color32::from_rgb(0xE0, 0xE5, 0xFF),
                    Color32::from_rgb(0x4F, 0x46, 0xE5),
                ),
                Self::Teal => (
                    Color32::from_rgb(0x0D, 0x7A, 0x6F),
                    Color32::from_rgb(0x0A, 0x5C, 0x54),
                    Color32::from_rgb(0xE6, 0xF7, 0xF5),
                    Color32::from_rgb(0xCF, 0xEF, 0xEB),
                    Color32::from_rgb(0x0D, 0x7A, 0x6F),
                ),
                Self::Green => (
                    Color32::from_rgb(0x15, 0x7A, 0x3B),
                    Color32::from_rgb(0x12, 0x5E, 0x2E),
                    Color32::from_rgb(0xE8, 0xF7, 0xED),
                    Color32::from_rgb(0xD3, 0xF0, 0xDD),
                    Color32::from_rgb(0x15, 0x7A, 0x3B),
                ),
                Self::Amber => (
                    Color32::from_rgb(0xB4, 0x53, 0x09),
                    Color32::from_rgb(0x8A, 0x3E, 0x06),
                    Color32::from_rgb(0xFE, 0xF3, 0xE2),
                    Color32::from_rgb(0xFC, 0xE5, 0xC2),
                    Color32::from_rgb(0xB4, 0x53, 0x09),
                ),
                Self::Ruby => (
                    Color32::from_rgb(0xBE, 0x12, 0x3C),
                    Color32::from_rgb(0x93, 0x0E, 0x2F),
                    Color32::from_rgb(0xFD, 0xEA, 0xEF),
                    Color32::from_rgb(0xFA, 0xD4, 0xDE),
                    Color32::from_rgb(0xBE, 0x12, 0x3C),
                ),
                Self::Slate => (
                    Color32::from_rgb(0x33, 0x41, 0x55),
                    Color32::from_rgb(0x1E, 0x29, 0x3B),
                    Color32::from_rgb(0xEB, 0xEE, 0xF2),
                    Color32::from_rgb(0xDC, 0xE2, 0xEA),
                    Color32::from_rgb(0x33, 0x41, 0x55),
                ),
            }
        }
    }
}

/// Complete resolved viewer theme configuration (mode + light/dark variant + accent colour).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThemeSpec {
    pub kind: ThemeKind,
    pub light: LightTheme,
    pub dark: DarkTheme,
    pub accent: AccentColor,
}

/// The saved user choice, independent of the light/dark colours currently displayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    /// The colours to draw. `system` is what the operating system says, `None` when it says
    /// nothing; `fallback` is supplied by the caller. PdfCraft uses Light for an unknown desktop.
    pub fn resolve(self, system: Option<bool>, fallback: ThemeKind) -> ThemeKind {
        match self {
            Self::Light => ThemeKind::Light,
            Self::Dark => ThemeKind::Dark,
            Self::System => match system {
                Some(true) => ThemeKind::Dark,
                Some(false) => ThemeKind::Light,
                None => fallback,
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Tokens {
    pub kind: ThemeKind,
    /// Title/tab strip.
    pub titlebar: Color32,
    /// Mode bar, panels.
    pub chrome: Color32,
    pub panel: Color32,
    /// Document area behind pages.
    pub pasteboard: Color32,
    pub card: Color32,
    pub border: Color32,
    pub divider: Color32,
    pub text: Color32,
    pub text_muted: Color32,
    pub text_faint: Color32,
    pub icon: Color32,
    pub hover: Color32,
    pub pressed: Color32,
    pub selected: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub accent_soft: Color32,
    pub field: Color32,
    pub badge_new: Color32,
    pub page_shadow: Color32,
    pub radius: u8,
}

impl Tokens {
    pub fn for_kind(kind: ThemeKind) -> Self {
        Self::for_spec(ThemeSpec { kind, ..ThemeSpec::default() })
    }

    pub fn for_spec(spec: ThemeSpec) -> Self {
        let dark = spec.kind == ThemeKind::Dark;
        let (accent, accent_text, accent_soft, selected, badge_new) = spec.accent.palette(dark);
        match spec.kind {
            ThemeKind::Light => match spec.light {
                LightTheme::Porcelain => Self {
                    kind: ThemeKind::Light,
                    titlebar: Color32::from_rgb(0xE4, 0xE9, 0xF0),
                    chrome: Color32::from_rgb(0xFA, 0xFB, 0xFD),
                    panel: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                    pasteboard: Color32::from_rgb(0xE5, 0xEA, 0xF1),
                    card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                    border: Color32::from_rgb(0xCF, 0xD7, 0xE3),
                    divider: Color32::from_rgb(0xE2, 0xE8, 0xF0),
                    text: Color32::from_rgb(0x18, 0x20, 0x2C),
                    text_muted: Color32::from_rgb(0x4A, 0x56, 0x68),
                    text_faint: Color32::from_rgb(0x55, 0x61, 0x73),
                    icon: Color32::from_rgb(0x3B, 0x48, 0x5B),
                    hover: Color32::from_rgb(0xED, 0xF2, 0xF7),
                    pressed: Color32::from_rgb(0xDC, 0xE5, 0xF0),
                    selected,
                    accent,
                    accent_text,
                    accent_soft,
                    field: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                    badge_new,
                    page_shadow: Color32::from_black_alpha(40),
                    radius: 6,
                },
                LightTheme::Silver => Self {
                    kind: ThemeKind::Light,
                    titlebar: Color32::from_rgb(0xDC, 0xDF, 0xE4),
                    chrome: Color32::from_rgb(0xEE, 0xF0, 0xF3),
                    panel: Color32::from_rgb(0xF7, 0xF8, 0xFA),
                    pasteboard: Color32::from_rgb(0xDF, 0xE2, 0xE6),
                    card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                    border: Color32::from_rgb(0xC6, 0xCA, 0xD1),
                    divider: Color32::from_rgb(0xD9, 0xDD, 0xE3),
                    text: Color32::from_rgb(0x1A, 0x1C, 0x20),
                    text_muted: Color32::from_rgb(0x49, 0x4D, 0x55),
                    text_faint: Color32::from_rgb(0x52, 0x57, 0x60),
                    icon: Color32::from_rgb(0x3A, 0x3E, 0x46),
                    hover: Color32::from_rgb(0xE6, 0xE9, 0xEE),
                    pressed: Color32::from_rgb(0xD6, 0xDA, 0xE1),
                    selected,
                    accent,
                    accent_text,
                    accent_soft,
                    field: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                    badge_new,
                    page_shadow: Color32::from_black_alpha(44),
                    radius: 6,
                },
                LightTheme::Alabaster => Self {
                    kind: ThemeKind::Light,
                    titlebar: Color32::from_rgb(0xE4, 0xDE, 0xD3),
                    chrome: Color32::from_rgb(0xF6, 0xF2, 0xEA),
                    panel: Color32::from_rgb(0xFC, 0xFA, 0xF5),
                    pasteboard: Color32::from_rgb(0xE7, 0xE2, 0xD8),
                    card: Color32::from_rgb(0xFF, 0xFE, 0xFB),
                    border: Color32::from_rgb(0xD1, 0xC8, 0xBA),
                    divider: Color32::from_rgb(0xE4, 0xDD, 0xD0),
                    text: Color32::from_rgb(0x23, 0x1F, 0x1A),
                    text_muted: Color32::from_rgb(0x54, 0x4C, 0x42),
                    text_faint: Color32::from_rgb(0x5C, 0x53, 0x49),
                    icon: Color32::from_rgb(0x47, 0x40, 0x37),
                    hover: Color32::from_rgb(0xEE, 0xE8, 0xDD),
                    pressed: Color32::from_rgb(0xE1, 0xD9, 0xCB),
                    selected,
                    accent,
                    accent_text,
                    accent_soft,
                    field: Color32::from_rgb(0xFF, 0xFE, 0xFB),
                    badge_new,
                    page_shadow: Color32::from_black_alpha(38),
                    radius: 6,
                },
                LightTheme::Frost => Self {
                    kind: ThemeKind::Light,
                    titlebar: Color32::from_rgb(0xD7, 0xE4, 0xF5),
                    chrome: Color32::from_rgb(0xF1, 0xF6, 0xFD),
                    panel: Color32::from_rgb(0xFA, 0xFC, 0xFF),
                    pasteboard: Color32::from_rgb(0xDC, 0xE7, 0xF6),
                    card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                    border: Color32::from_rgb(0xC2, 0xD3, 0xEA),
                    divider: Color32::from_rgb(0xD9, 0xE5, 0xF5),
                    text: Color32::from_rgb(0x13, 0x20, 0x33),
                    text_muted: Color32::from_rgb(0x40, 0x51, 0x69),
                    text_faint: Color32::from_rgb(0x4A, 0x5B, 0x73),
                    icon: Color32::from_rgb(0x31, 0x45, 0x61),
                    hover: Color32::from_rgb(0xE5, 0xEE, 0xFA),
                    pressed: Color32::from_rgb(0xD2, 0xE1, 0xF5),
                    selected,
                    accent,
                    accent_text,
                    accent_soft,
                    field: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                    badge_new,
                    page_shadow: Color32::from_black_alpha(42),
                    radius: 6,
                },
            },
            ThemeKind::Dark => match spec.dark {
                DarkTheme::Obsidian => Self {
                    kind: ThemeKind::Dark,
                    titlebar: Color32::from_rgb(0x11, 0x14, 0x1A),
                    chrome: Color32::from_rgb(0x1A, 0x1F, 0x28),
                    panel: Color32::from_rgb(0x16, 0x1A, 0x22),
                    pasteboard: Color32::from_rgb(0x0C, 0x0E, 0x13),
                    card: Color32::from_rgb(0x21, 0x27, 0x33),
                    border: Color32::from_rgb(0x32, 0x3C, 0x4E),
                    divider: Color32::from_rgb(0x25, 0x2C, 0x39),
                    text: Color32::from_rgb(0xF0, 0xF4, 0xF8),
                    text_muted: Color32::from_rgb(0xA6, 0xB3, 0xC6),
                    text_faint: Color32::from_rgb(0x94, 0xA2, 0xB7),
                    icon: Color32::from_rgb(0xD0, 0xD9, 0xE6),
                    hover: Color32::from_rgb(0x28, 0x30, 0x40),
                    pressed: Color32::from_rgb(0x33, 0x3D, 0x50),
                    selected,
                    accent,
                    accent_text,
                    accent_soft,
                    field: Color32::from_rgb(0x10, 0x13, 0x19),
                    badge_new,
                    page_shadow: Color32::from_black_alpha(180),
                    radius: 6,
                },
                DarkTheme::Midnight => Self {
                    kind: ThemeKind::Dark,
                    titlebar: Color32::from_rgb(0x0B, 0x12, 0x21),
                    chrome: Color32::from_rgb(0x14, 0x20, 0x36),
                    panel: Color32::from_rgb(0x10, 0x1A, 0x2D),
                    pasteboard: Color32::from_rgb(0x08, 0x0E, 0x1A),
                    card: Color32::from_rgb(0x1B, 0x29, 0x44),
                    border: Color32::from_rgb(0x2C, 0x3E, 0x61),
                    divider: Color32::from_rgb(0x1F, 0x2E, 0x4A),
                    text: Color32::from_rgb(0xEE, 0xF4, 0xFC),
                    text_muted: Color32::from_rgb(0xA5, 0xB8, 0xD4),
                    text_faint: Color32::from_rgb(0x96, 0xAA, 0xC7),
                    icon: Color32::from_rgb(0xCC, 0xDA, 0xEE),
                    hover: Color32::from_rgb(0x21, 0x32, 0x52),
                    pressed: Color32::from_rgb(0x2B, 0x40, 0x66),
                    selected,
                    accent,
                    accent_text,
                    accent_soft,
                    field: Color32::from_rgb(0x0C, 0x14, 0x24),
                    badge_new,
                    page_shadow: Color32::from_black_alpha(190),
                    radius: 6,
                },
                DarkTheme::Graphite => Self {
                    kind: ThemeKind::Dark,
                    titlebar: Color32::from_rgb(0x1C, 0x1D, 0x1F),
                    chrome: Color32::from_rgb(0x2A, 0x2B, 0x2E),
                    panel: Color32::from_rgb(0x23, 0x24, 0x27),
                    pasteboard: Color32::from_rgb(0x18, 0x19, 0x1B),
                    card: Color32::from_rgb(0x31, 0x32, 0x36),
                    border: Color32::from_rgb(0x45, 0x47, 0x4D),
                    divider: Color32::from_rgb(0x36, 0x38, 0x3D),
                    text: Color32::from_rgb(0xF2, 0xF2, 0xF4),
                    text_muted: Color32::from_rgb(0xB6, 0xB8, 0xBE),
                    text_faint: Color32::from_rgb(0xA6, 0xA9, 0xB0),
                    icon: Color32::from_rgb(0xD6, 0xD8, 0xDC),
                    hover: Color32::from_rgb(0x39, 0x3B, 0x40),
                    pressed: Color32::from_rgb(0x44, 0x46, 0x4C),
                    selected,
                    accent,
                    accent_text,
                    accent_soft,
                    field: Color32::from_rgb(0x1B, 0x1C, 0x1E),
                    badge_new,
                    page_shadow: Color32::from_black_alpha(175),
                    radius: 6,
                },
                DarkTheme::Pitch => Self {
                    kind: ThemeKind::Dark,
                    titlebar: Color32::from_rgb(0x08, 0x09, 0x0C),
                    chrome: Color32::from_rgb(0x12, 0x15, 0x1C),
                    panel: Color32::from_rgb(0x0D, 0x0F, 0x14),
                    pasteboard: Color32::from_rgb(0x04, 0x05, 0x07),
                    card: Color32::from_rgb(0x18, 0x1C, 0x25),
                    border: Color32::from_rgb(0x2B, 0x32, 0x40),
                    divider: Color32::from_rgb(0x1F, 0x24, 0x2E),
                    text: Color32::from_rgb(0xF4, 0xF7, 0xFB),
                    text_muted: Color32::from_rgb(0xA4, 0xAF, 0xC0),
                    text_faint: Color32::from_rgb(0x90, 0x9C, 0xAF),
                    icon: Color32::from_rgb(0xD2, 0xDA, 0xE6),
                    hover: Color32::from_rgb(0x21, 0x26, 0x32),
                    pressed: Color32::from_rgb(0x2C, 0x33, 0x42),
                    selected,
                    accent,
                    accent_text,
                    accent_soft,
                    field: Color32::from_rgb(0x07, 0x08, 0x0B),
                    badge_new,
                    page_shadow: Color32::from_black_alpha(210),
                    radius: 6,
                },
                DarkTheme::Espresso => Self {
                    kind: ThemeKind::Dark,
                    titlebar: Color32::from_rgb(0x17, 0x14, 0x12),
                    chrome: Color32::from_rgb(0x25, 0x21, 0x1D),
                    panel: Color32::from_rgb(0x1E, 0x1B, 0x18),
                    pasteboard: Color32::from_rgb(0x13, 0x11, 0x0F),
                    card: Color32::from_rgb(0x2D, 0x28, 0x24),
                    border: Color32::from_rgb(0x42, 0x3B, 0x34),
                    divider: Color32::from_rgb(0x32, 0x2C, 0x27),
                    text: Color32::from_rgb(0xF5, 0xF0, 0xEA),
                    text_muted: Color32::from_rgb(0xBD, 0xB3, 0xA8),
                    text_faint: Color32::from_rgb(0xAC, 0xA2, 0x97),
                    icon: Color32::from_rgb(0xDB, 0xD2, 0xC8),
                    hover: Color32::from_rgb(0x36, 0x30, 0x2B),
                    pressed: Color32::from_rgb(0x42, 0x3A, 0x34),
                    selected,
                    accent,
                    accent_text,
                    accent_soft,
                    field: Color32::from_rgb(0x16, 0x13, 0x11),
                    badge_new,
                    page_shadow: Color32::from_black_alpha(185),
                    radius: 6,
                },
            },
        }
    }

    pub fn get(ctx: &egui::Context) -> Self {
        ctx.data(|d| d.get_temp::<Tokens>(egui::Id::new("pdfcraft-theme"))).unwrap_or_else(|| Self::for_kind(ThemeKind::Light))
    }

    pub fn dark(&self) -> bool {
        self.kind == ThemeKind::Dark
    }
}

/// Hover and press amounts for chrome controls. The wash eases in; holding the pointer
/// darkens it and drops the content one pixel, so a click reads as a key settling.
#[derive(Clone, Copy, Debug)]
pub struct Press {
    pub hover: f32,
    pub down: f32,
}

impl Press {
    pub fn track(ui: &egui::Ui, resp: &Response) -> Self {
        let hot = resp.hovered() || resp.is_pointer_button_down_on();
        let ease = egui::emath::easing::quadratic_out;
        // With animation effects off the wash and the press are simply there.
        let (hover, down) = if crate::motion::animated(ui.ctx()) { (0.12, 0.06) } else { (0.0, 0.0) };
        Self {
            hover: ui.ctx().animate_bool_with_time_and_easing(resp.id.with("chrome-hover"), hot, hover, ease),
            down: ui.ctx().animate_bool_with_time_and_easing(resp.id.with("chrome-down"), resp.is_pointer_button_down_on(), down, ease),
        }
    }

    pub fn fill(self, rest: Color32, hover: Color32, pressed: Color32) -> Color32 {
        rest.lerp_to_gamma(hover, self.hover).lerp_to_gamma(pressed, self.down)
    }

    /// One pixel down at a full press.
    pub fn offset(self) -> Vec2 {
        Vec2::new(0.0, self.down)
    }

    /// The colour [`Self::wash`] paints.
    pub fn wash_color(self, t: &Tokens, selected: bool) -> Color32 {
        if selected {
            self.fill(t.accent_soft, t.accent_soft.lerp_to_gamma(t.accent, 0.16), t.selected)
        } else {
            self.fill(Color32::TRANSPARENT, t.hover, t.pressed)
        }
    }

    /// Soft wash behind a control. `selected` keeps the accent fill.
    pub fn wash(self, ui: &egui::Ui, rect: Rect, radius: impl Into<CornerRadius>, selected: bool) {
        let fill = self.wash_color(&Tokens::get(ui.ctx()), selected);
        if fill.a() > 0 {
            ui.painter().rect_filled(rect, radius, fill);
        }
    }
}

/// Pointing hand, the cursor for a control that clicks.
pub fn hand(resp: Response) -> Response {
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn install_fonts(ctx: &egui::Context) {
    install_fonts_for(ctx, CjkPreference::Default);
}

/// The interface language's claim on the CJK fallback faces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CjkPreference {
    /// Japanese faces first (every non-Chinese language).
    #[default]
    Default,
    SimplifiedChinese,
    TraditionalChinese,
}

impl CjkPreference {
    /// The preference for a UI language code (`zh-hans`, `zh-hant`, anything else).
    pub fn for_language(code: &str) -> Self {
        match code {
            "zh-hans" => Self::SimplifiedChinese,
            "zh-hant" => Self::TraditionalChinese,
            _ => Self::Default,
        }
    }
}

/// Install the interface fonts with the CJK fallback order for the UI language (Chinese
/// first for Chinese, Japanese first otherwise). Call it when the language changes; the new
/// faces take effect next frame.
pub fn install_fonts_for(ctx: &egui::Context, cjk: CjkPreference) {
    ctx.set_fonts(installed_font_definitions(cjk));
}

/// The name of the installed face [`installed_font_definitions`] may add after the embedded ones.
pub const SYSTEM_FALLBACK: &str = "system-fallback";
/// The name of the installed Devanagari (Hindi) face [`installed_font_definitions`] may add.
pub const SYSTEM_DEVANAGARI_FALLBACK: &str = "system-devanagari-fallback";

/// What [`install_fonts_for`] installs: [`font_definitions_for`], then, on desktop, one face
/// already installed on this machine. It only draws characters no embedded face has.
///
/// - In a Chinese interface built without a `Hans` craft-fonts face (every release so far,
///   #826), it is a Chinese system face (Microsoft YaHei, PingFang, …), placed before the
///   Japanese craft-fonts faces: they lack hundreds of the catalog's characters (欢, 导, 签, …),
///   and one line drawn from two faces with different vertical metrics would not sit on one
///   baseline.
/// - Otherwise it is the last fallback of every family (an Arabic file name in a build without
///   craft-fonts).
///
/// An installed Devanagari face, when there is one, ends every family just before that one, so
/// Hindi text draws in a build without a Devanagari face.
///
/// `PDFCRAFT_SYSTEM_FONTS=0` leaves them out.
pub fn installed_font_definitions(cjk: CjkPreference) -> FontDefinitions {
    #[cfg_attr(target_arch = "wasm32", expect(unused_mut))]
    let mut fonts = font_definitions_for(cjk == CjkPreference::SimplifiedChinese);
    #[cfg(not(target_arch = "wasm32"))]
    {
        use crate::system_fonts::{Need, fallback};
        // Before the general installed face, which stays the last fallback outside Chinese.
        if let Some(data) = crate::system_fonts::devanagari_fallback() {
            fonts.font_data.insert(SYSTEM_DEVANAGARI_FALLBACK.to_owned(), data);
            for stack in fonts.families.values_mut() {
                stack.push(SYSTEM_DEVANAGARI_FALLBACK.to_owned());
            }
        }
        let need = match cjk {
            _ if !pdfcraft_fonts::ui_chinese_fonts().is_empty() => Need::Other,
            CjkPreference::SimplifiedChinese => Need::Hans,
            CjkPreference::TraditionalChinese => Need::Hant,
            CjkPreference::Default => Need::Other,
        };
        if let Some(data) = fallback(need) {
            fonts.font_data.insert(SYSTEM_FALLBACK.to_owned(), data);
            let japanese: Vec<String> = pdfcraft_fonts::ui_japanese_fonts().iter().map(|f| f.name()).collect();
            for stack in fonts.families.values_mut() {
                let at = match need {
                    Need::Other => None,
                    Need::Hans | Need::Hant => stack.iter().position(|n| japanese.contains(n)),
                };
                stack.insert(at.unwrap_or(stack.len()), SYSTEM_FALLBACK.to_owned());
            }
        }
    }
    fonts
}

/// The interface fonts: Inter (and JetBrains Mono for code) first, then egui's defaults, then
/// the CJK, Arabic, Telugu, Hebrew and Thai faces of the optional craft-fonts build input as the
/// last fallback in every family. Without craft-fonts there is no Japanese, Chinese, Arabic,
/// Telugu, Hebrew or Thai face here.
pub fn font_definitions() -> FontDefinitions {
    font_definitions_for(false)
}

/// [`font_definitions`] with the CJK fallback order for the UI language. Simplified Chinese
/// must come first in Chinese mode: otherwise shared characters render in the Japanese face
/// while Simplified-only characters (e.g. U+6B22 欢) fall through to the Chinese face, and
/// the mixed vertical metrics sink them below the line.
pub fn font_definitions_for(prefer_hans: bool) -> FontDefinitions {
    font_definitions_for_platform(prefer_hans, current_font_policy_platform())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontPolicyPlatform {
    Windows,
    Other,
}

fn current_font_policy_platform() -> FontPolicyPlatform {
    if cfg!(target_os = "windows") { FontPolicyPlatform::Windows } else { FontPolicyPlatform::Other }
}

fn primary_font_tweak(platform: FontPolicyPlatform, name: &str) -> FontTweak {
    let mut tweak = FontTweak::default();
    if platform == FontPolicyPlatform::Windows && name == "JetBrainsMono" {
        tweak.hinting_target = HintingTarget::Smooth(SmoothHinting { symmetric_rendering: false, ..SmoothHinting::default() });
    }
    tweak
}

fn font_definitions_for_platform(prefer_hans: bool, platform: FontPolicyPlatform) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let add = |fonts: &mut FontDefinitions, name: &str, bytes: &'static [u8]| {
        let data = FontData::from_static(bytes);
        let data = if ["Inter", "Inter-Medium", "Inter-SemiBold", "JetBrainsMono"].contains(&name) {
            data.tweak(primary_font_tweak(platform, name))
        } else {
            data
        };
        fonts.font_data.insert(name.to_owned(), Arc::new(data));
    };
    // Shared with typed signatures' fallback glyphs, so the font is embedded once.
    add(&mut fonts, "Inter", pdfcraft_fonts::INTER_REGULAR);
    add(&mut fonts, "Inter-Medium", include_bytes!("../../../assets/fonts/Inter-Medium.ttf"));
    add(&mut fonts, "Inter-SemiBold", include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf"));
    add(&mut fonts, "JetBrainsMono", include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf"));
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "Inter".to_owned());
    fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "JetBrainsMono".to_owned());
    // The same static bytes pdfcraft-fonts uses for Japanese/Chinese text in PDFs: one copy, not two.
    for face in pdfcraft_fonts::ui_cjk_fonts(prefer_hans) {
        let name = face.name();
        // Japanese and Chinese faces have distinct family names, so no collision here.
        if !fonts.font_data.contains_key(&name) {
            add(&mut fonts, &name, face.bytes);
        }
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push(name.clone());
        }
    }
    // Arabic-script faces (file names, document titles), Telugu faces (the Telugu interface,
    // file names), Hebrew faces (file names, text being edited) and Thai faces after the CJK ones; the
    // ranges don't overlap.
    for face in pdfcraft_fonts::ui_arabic_fonts()
        .into_iter()
        .chain(pdfcraft_fonts::ui_telugu_fonts())
        .chain(pdfcraft_fonts::ui_hebrew_fonts())
        .chain(pdfcraft_fonts::ui_thai_fonts())
    {
        let name = face.name();
        if !fonts.font_data.contains_key(&name) {
            add(&mut fonts, &name, face.bytes);
        }
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let stack = fonts.families.entry(family).or_default();
            if !stack.contains(&name) {
                stack.push(name.clone());
            }
        }
    }
    let fallback: Vec<String> = fonts.families[&FontFamily::Proportional].clone();
    for (fam, primary) in [("medium", "Inter-Medium"), ("semibold", "Inter-SemiBold")] {
        let mut stack = vec![primary.to_owned()];
        stack.extend(fallback.iter().cloned());
        fonts.families.insert(FontFamily::Name(fam.into()), stack);
    }
    fonts
}

pub fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}
pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub fn apply(ctx: &egui::Context, kind: ThemeKind) {
    apply_spec(ctx, ThemeSpec { kind, ..ThemeSpec::default() });
}

pub fn apply_spec(ctx: &egui::Context, spec: ThemeSpec) {
    // Keep the native window inherited. A concrete egui theme pins macOS's
    // NSWindow appearance and prevents winit from delivering ThemeChanged.
    // Our saved choice owns the palette; both egui branches receive it below.
    ctx.set_theme(egui::ThemePreference::System);
    let t = Tokens::for_spec(spec);
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("pdfcraft-theme"), t));
    let mut v = if t.dark() { Visuals::dark() } else { Visuals::light() };
    v.panel_fill = t.panel;
    v.window_fill = t.card;
    v.window_stroke = Stroke::new(1.0, t.border);
    v.extreme_bg_color = t.field;
    v.faint_bg_color = t.hover;
    v.selection.bg_fill = t.accent_soft;
    v.selection.stroke = Stroke::new(1.0, t.accent);
    v.slider_trailing_fill = true;
    v.hyperlink_color = t.accent_text;
    v.override_text_color = Some(t.text);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(if t.dark() { 110 } else { 38 }) };
    v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(if t.dark() { 90 } else { 30 }) };
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = CornerRadius::same(t.radius);
        w.fg_stroke.color = t.text;
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, t.divider);
    v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    v.widgets.inactive.bg_fill = t.field;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.hovered.weak_bg_fill = t.hover;
    v.widgets.hovered.bg_fill = t.hover;
    v.widgets.hovered.bg_stroke = Stroke::NONE;
    v.widgets.active.weak_bg_fill = t.pressed;
    v.widgets.active.bg_fill = t.pressed;
    // Stock buttons (menus, dialogs) use the same pointing hand as the custom chrome.
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);
    v.widgets.open.weak_bg_fill = t.hover;
    // Crisper text at 100–150 % scaling (#76): glyphs sit on whole pixels instead of being
    // rendered at quarter-pixel offsets, which egui notes blurs them. In the light theme, a mild
    // gamma darkens the antialiased edges of dark text (egui's default is linear, which reads thin
    // and grey next to the system's text); the dark theme keeps egui's own curve. At 200 % both
    // make little difference.
    v.text_options.subpixel_binning = false;
    if !t.dark() {
        v.text_options.color_transfer_function = egui::epaint::FontColorTransferFunction::Gamma(0.75);
    }
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
        s.spacing.menu_margin = egui::Margin::same(6);
        s.spacing.scroll.bar_width = 8.0;
        s.spacing.scroll.floating = true;
        s.spacing.scroll.floating_width = 3.0;
        s.spacing.scroll.foreground_color = true;
        s.text_styles.insert(egui::TextStyle::Body, regular(13.0));
        s.text_styles.insert(egui::TextStyle::Button, regular(13.0));
        s.text_styles.insert(egui::TextStyle::Small, regular(11.0));
        s.text_styles.insert(egui::TextStyle::Heading, semibold(17.0));
        s.interaction.tooltip_delay = 0.35;
    });
    let style = ctx.global_style();
    ctx.set_style_of(egui::Theme::Light, style.clone());
    ctx.set_style_of(egui::Theme::Dark, style);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::text::{Fonts, TextOptions};

    const HINTING_CORPUS: [&str; 4] = ["Il1MWmw", "Hamburgefonts", "0123456789 .,;:!?()[]{}+-=/\\", "Café Ångström déjà-vu Ωμέγα Ελληνικά Журнал"];
    const HINTING_SIZES: [f32; 6] = [10.0, 11.0, 12.0, 13.0, 14.0, 16.0];
    const HINTING_PPPS: [f32; 4] = [1.0, 1.25, 1.5, 2.0];

    fn primary_families() -> [(FontFamily, &'static str); 4] {
        [
            (FontFamily::Proportional, "Inter"),
            (FontFamily::Name("medium".into()), "Inter-Medium"),
            (FontFamily::Name("semibold".into()), "Inter-SemiBold"),
            (FontFamily::Monospace, "JetBrainsMono"),
        ]
    }

    fn raster_edge_and_ink(fonts: &mut Fonts, id: FontId, text: &str, ppp: f32) -> (u64, u64) {
        let galley = {
            let mut view = fonts.with_pixels_per_point(ppp);
            view.layout_no_wrap(text.to_owned(), id, Color32::BLACK).as_ref().clone()
        };
        let image = fonts.image();
        let mut edge = 0u64;
        let mut ink = 0u64;
        for glyph in galley.rows.iter().flat_map(|row| &row.glyphs) {
            let [x0, y0] = glyph.uv_rect.min.map(usize::from);
            let [x1, y1] = glyph.uv_rect.max.map(usize::from);
            for y in y0..y1 {
                for x in x0..x1 {
                    let alpha = image.pixels[y * image.size[0] + x].a();
                    ink += u64::from(alpha);
                    if x > x0 {
                        let left = image.pixels[y * image.size[0] + x - 1].a();
                        edge += u64::from(alpha.abs_diff(left));
                    }
                }
            }
        }
        (edge, ink)
    }

    fn mono_raster_measure(fonts: &mut Fonts, ppp: f32) -> (u64, u64) {
        let mut edge = 0;
        let mut ink = 0;
        for size in HINTING_SIZES {
            for text in HINTING_CORPUS {
                let (glyph_edge, glyph_ink) = raster_edge_and_ink(fonts, FontId::monospace(size), text, ppp);
                edge += glyph_edge;
                ink += glyph_ink;
            }
        }
        (edge, ink)
    }

    fn layout_signature(galley: &egui::Galley) -> Vec<u32> {
        let mut signature = vec![
            galley.rect.min.x.to_bits(),
            galley.rect.min.y.to_bits(),
            galley.rect.max.x.to_bits(),
            galley.rect.max.y.to_bits(),
            u32::from(galley.elided),
            galley.rows.len() as u32,
        ];
        for row in &galley.rows {
            signature.extend([
                u32::from(row.ends_with_newline),
                row.pos.x.to_bits(),
                row.pos.y.to_bits(),
                row.size.x.to_bits(),
                row.size.y.to_bits(),
                row.glyphs.len() as u32,
            ]);
            for glyph in &row.glyphs {
                signature.extend([
                    glyph.chr as u32,
                    glyph.pos.x.to_bits(),
                    glyph.pos.y.to_bits(),
                    glyph.advance_width.to_bits(),
                    glyph.line_height.to_bits(),
                    glyph.font_ascent.to_bits(),
                    glyph.font_height.to_bits(),
                    glyph.font_face_ascent.to_bits(),
                    glyph.font_face_height.to_bits(),
                ]);
            }
        }
        signature
    }

    fn galley(fonts: &mut Fonts, family: FontFamily, size: f32, ppp: f32, text: &str) -> egui::Galley {
        let mut view = fonts.with_pixels_per_point(ppp);
        view.layout_no_wrap(text.to_owned(), FontId::new(size, family), Color32::BLACK).as_ref().clone()
    }

    fn hinting_test_fonts(platform: FontPolicyPlatform) -> Fonts {
        Fonts::new(
            TextOptions {
                subpixel_binning: false,
                color_transfer_function: egui::epaint::FontColorTransferFunction::Gamma(0.75),
                ..TextOptions::default()
            },
            font_definitions_for_platform(false, platform),
        )
    }

    #[test]
    fn windows_hinting_changes_only_the_jetbrains_symmetric_rendering_field() {
        let baseline = font_definitions_for_platform(false, FontPolicyPlatform::Other);
        let windows = font_definitions_for_platform(false, FontPolicyPlatform::Windows);

        assert_eq!(baseline.families, windows.families);
        assert_eq!(baseline.font_data.keys().collect::<Vec<_>>(), windows.font_data.keys().collect::<Vec<_>>());
        for (family, name) in primary_families() {
            let baseline_data = &baseline.font_data[name];
            let windows_data = &windows.font_data[name];
            assert_eq!(baseline_data.tweak, FontTweak::default(), "baseline {name}");
            if name == "JetBrainsMono" {
                assert_eq!(
                    windows_data.tweak,
                    FontTweak {
                        hinting_target: HintingTarget::Smooth(SmoothHinting { symmetric_rendering: false, ..SmoothHinting::default() }),
                        ..FontTweak::default()
                    },
                    "Windows {name}"
                );
            } else {
                assert_eq!(windows_data.tweak, baseline_data.tweak, "Windows {name}");
            }
            assert_eq!(primary_font_tweak(FontPolicyPlatform::Other, name), baseline_data.tweak, "non-Windows policy for {family:?}");
        }
        for (name, data) in &baseline.font_data {
            if !["Inter", "Inter-Medium", "Inter-SemiBold", "JetBrainsMono"].contains(&name.as_str()) {
                assert_eq!(windows.font_data[name].tweak, data.tweak, "Windows fallback {name}");
            }
        }
        assert_eq!(
            font_definitions_for(false).font_data["JetBrainsMono"].tweak,
            font_definitions_for_platform(false, current_font_policy_platform()).font_data["JetBrainsMono"].tweak
        );
    }

    #[test]
    #[ignore = "measurement probe: asserts exact egui rasterisation deltas, which change with egui upgrades; run with --ignored when retuning the hinting"]
    fn windows_hinting_improves_low_dpi_mono_raster_without_changing_layout_or_coverage() {
        let mut baseline = hinting_test_fonts(FontPolicyPlatform::Other);
        let mut windows = hinting_test_fonts(FontPolicyPlatform::Windows);

        for ppp in HINTING_PPPS {
            let (baseline_edge, baseline_ink) = mono_raster_measure(&mut baseline, ppp);
            let (windows_edge, windows_ink) = mono_raster_measure(&mut windows, ppp);
            // Compare horizontal alpha-edge energy per ink alpha; this is a deterministic
            // vertical-stem sharpness proxy, not an absolute typography quality score.
            let baseline_sharpness = baseline_edge as f64 / baseline_ink as f64;
            let windows_sharpness = windows_edge as f64 / windows_ink as f64;
            let sharpness_change = windows_sharpness / baseline_sharpness - 1.0;
            let weight_change = windows_ink as f64 / baseline_ink as f64 - 1.0;
            if ppp < 2.0 {
                assert!(sharpness_change > 0.002, "{ppp} ppp sharpness change: {sharpness_change:.2}%", sharpness_change = sharpness_change * 100.0);
            } else {
                assert!(sharpness_change >= -0.01, "{ppp} ppp sharpness change: {sharpness_change:.2}%", sharpness_change = sharpness_change * 100.0);
            }
            assert!(weight_change.abs() < 0.05, "{ppp} ppp ink change: {weight_change:.2}%", weight_change = weight_change * 100.0);
        }

        for ppp in HINTING_PPPS {
            for size in HINTING_SIZES {
                for (family, _) in primary_families() {
                    for text in HINTING_CORPUS {
                        assert_eq!(
                            baseline.has_glyphs(&FontId::new(size, family.clone()), text),
                            windows.has_glyphs(&FontId::new(size, family.clone()), text),
                            "{family:?} {text:?}"
                        );
                        assert_eq!(
                            layout_signature(&galley(&mut baseline, family.clone(), size, ppp, text)),
                            layout_signature(&galley(&mut windows, family.clone(), size, ppp, text)),
                            "{family:?}, {size} pt, {ppp} ppp, {text:?}"
                        );
                    }
                }
            }
        }
    }

    /// "Use system setting" draws what the operating system says, dark or light.
    #[test]
    fn following_the_system_draws_what_the_system_says() {
        assert_eq!(ThemePreference::System.resolve(Some(true), ThemeKind::Light), ThemeKind::Dark);
        assert_eq!(ThemePreference::System.resolve(Some(false), ThemeKind::Dark), ThemeKind::Light);
    }

    /// An operating system that says nothing leaves the last choice standing, and an explicit
    /// Light or Dark is never overridden by what the system says.
    #[test]
    fn an_answerless_system_leaves_the_choice_and_an_explicit_one_stands() {
        assert_eq!(ThemePreference::System.resolve(None, ThemeKind::Light), ThemeKind::Light);
        assert_eq!(ThemePreference::System.resolve(None, ThemeKind::Dark), ThemeKind::Dark);
        assert_eq!(ThemePreference::Light.resolve(Some(true), ThemeKind::Dark), ThemeKind::Light);
        assert_eq!(ThemePreference::Dark.resolve(Some(false), ThemeKind::Light), ThemeKind::Dark);
    }

    /// WCAG 2 contrast ratio between two opaque colours.
    fn contrast(a: Color32, b: Color32) -> f32 {
        let lum = |c: Color32| {
            let lin = |v: u8| {
                let s = v as f32 / 255.0;
                if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
        };
        let (x, y) = (lum(a) + 0.05, lum(b) + 0.05);
        x.max(y) / x.min(y)
    }

    #[test]
    fn press_darkens_then_sinks() {
        let rest = Color32::from_rgb(0xFF, 0xFF, 0xFF);
        let hover = Color32::from_rgb(0xF0, 0xF0, 0xF3);
        let pressed = Color32::from_rgb(0xE4, 0xE4, 0xE9);
        let idle = Press { hover: 0.0, down: 0.0 };
        assert_eq!(idle.fill(rest, hover, pressed), rest);
        assert_eq!(idle.offset(), Vec2::ZERO);
        let held = Press { hover: 1.0, down: 1.0 };
        assert_eq!(held.fill(rest, hover, pressed), pressed);
        assert_eq!(held.offset(), Vec2::new(0.0, 1.0));
    }

    #[test]
    fn text_is_readable_on_every_surface() {
        // Exhaustively verify every light theme, dark theme, and accent colour hits WCAG AA >= 4.5:1.
        for accent in AccentColor::ALL {
            for light in LightTheme::ALL {
                let t = Tokens::for_spec(ThemeSpec { kind: ThemeKind::Light, light, dark: DarkTheme::Obsidian, accent });
                for (name, fg) in [("text", t.text), ("text_muted", t.text_muted), ("text_faint", t.text_faint), ("accent_text", t.accent_text)] {
                    for bg in [t.chrome, t.panel, t.card, t.pasteboard] {
                        let r = contrast(fg, bg);
                        assert!(r >= 4.5, "Light/{light:?}/{accent:?} {name} on {bg:?}: {r:.2}:1, WCAG AA needs 4.5:1");
                    }
                }
            }
            for dark in DarkTheme::ALL {
                let t = Tokens::for_spec(ThemeSpec { kind: ThemeKind::Dark, light: LightTheme::Porcelain, dark, accent });
                for (name, fg) in [("text", t.text), ("text_muted", t.text_muted), ("text_faint", t.text_faint), ("accent_text", t.accent_text)] {
                    for bg in [t.chrome, t.panel, t.card, t.pasteboard] {
                        let r = contrast(fg, bg);
                        assert!(r >= 4.5, "Dark/{dark:?}/{accent:?} {name} on {bg:?}: {r:.2}:1, WCAG AA needs 4.5:1");
                    }
                }
            }
        }
    }
}
