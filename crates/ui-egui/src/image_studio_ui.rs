//! Executive Image Studio side panel for PdfCraft.
//!
//! Displays live resolution & DPI diagnostics, 1-click magic cleanup actions (Auto-Enhance, Remove
//! White BG, Greyscale, B&W Scan, Invert), tone & clarity sliders, opacity, corner radius & frame
//! borders, plus transform, arrange, and file actions.
//!
//! All draft types map 1-to-1 to `pdfcraft_engine::ImageAdjustments` / `RemoveBgOptions` so Wave-2
//! wiring into `object_panel.rs` and `panels.rs` requires only a few lines of glue.

use egui::{Align2, Color32, CornerRadius, Margin, Rect, Sense, Stroke, StrokeKind, Ui, vec2};
use pdfcraft_engine::Arrange;

use crate::theme::{self, Tokens};
use crate::units::Unit;
use crate::{icons, widgets};

const SLIDER_WIDTH: f32 = 150.0;
const OVERSIZED_DPI_THRESHOLD: u32 = 300;
const OPTIMIZE_TARGET_DPI: u32 = 150;

/// Metadata for the currently selected page image or added image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageMeta {
    pub pixel_w: u32,
    pub pixel_h: u32,
    pub width_pt: f64,
    pub height_pt: f64,
    pub is_raster: bool,
    pub is_added: bool,
    pub current_opacity: f32,
    pub current_angle_deg: f32,
    pub current_border_width: f32,
    pub current_border_color: [u8; 3],
}

impl Default for ImageMeta {
    fn default() -> Self {
        Self {
            pixel_w: 0,
            pixel_h: 0,
            width_pt: 0.0,
            height_pt: 0.0,
            is_raster: true,
            is_added: false,
            current_opacity: 1.0,
            current_angle_deg: 0.0,
            current_border_width: 0.0,
            current_border_color: [30, 41, 59],
        }
    }
}

/// Colour-coded print/screen sharpness classification derived from effective DPI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DpiTier {
    LowRes,
    Acceptable,
    Sharp,
    Oversized,
}

impl DpiTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::LowRes => "Low res",
            Self::Acceptable => "Acceptable",
            Self::Sharp => "Sharp",
            Self::Oversized => "Oversized",
        }
    }

    fn colors(self, dark: bool) -> (Color32, Color32) {
        if dark {
            match self {
                Self::Sharp => (Color32::from_rgb(0x14, 0x37, 0x23), Color32::from_rgb(0x86, 0xEF, 0xAC)),
                Self::Acceptable => (Color32::from_rgb(0x17, 0x31, 0x52), Color32::from_rgb(0x7C, 0xC2, 0xFF)),
                Self::LowRes => (Color32::from_rgb(0x47, 0x18, 0x25), Color32::from_rgb(0xFD, 0xA4, 0xAF)),
                Self::Oversized => (Color32::from_rgb(0x3E, 0x2C, 0x10), Color32::from_rgb(0xFC, 0xD3, 0x4D)),
            }
        } else {
            match self {
                Self::Sharp => (Color32::from_rgb(0xE8, 0xF7, 0xED), Color32::from_rgb(0x12, 0x5E, 0x2E)),
                Self::Acceptable => (Color32::from_rgb(0xE8, 0xF3, 0xFC), Color32::from_rgb(0x0B, 0x53, 0x94)),
                Self::LowRes => (Color32::from_rgb(0xFD, 0xEA, 0xEF), Color32::from_rgb(0x93, 0x0E, 0x2F)),
                Self::Oversized => (Color32::from_rgb(0xFE, 0xF3, 0xE2), Color32::from_rgb(0x8A, 0x3E, 0x06)),
            }
        }
    }
}

/// Computed resolution and effective DPI summary for an image on a PDF page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageQualitySummary {
    pub pixel_w: u32,
    pub pixel_h: u32,
    pub width_pt: f64,
    pub height_pt: f64,
    pub dpi_x: f32,
    pub dpi_y: f32,
    pub effective_dpi: u32,
    pub tier: DpiTier,
}

impl ImageQualitySummary {
    /// Compute effective DPI and quality tier from [`ImageMeta`].
    pub fn from_meta(meta: &ImageMeta) -> Self {
        let w_in = (meta.width_pt.abs() / 72.0).max(1e-6);
        let h_in = (meta.height_pt.abs() / 72.0).max(1e-6);
        let (dpi_x, dpi_y) = if meta.is_raster && meta.pixel_w > 0 && meta.pixel_h > 0 && meta.width_pt.is_finite() && meta.height_pt.is_finite() {
            ((f64::from(meta.pixel_w) / w_in) as f32, (f64::from(meta.pixel_h) / h_in) as f32)
        } else {
            (0.0, 0.0)
        };
        let min_dpi = dpi_x.min(dpi_y);
        let effective_dpi = if min_dpi.is_finite() && min_dpi > 0.0 { min_dpi.round().clamp(0.0, 99_999.0) as u32 } else { 0 };
        let tier = if effective_dpi > OVERSIZED_DPI_THRESHOLD {
            DpiTier::Oversized
        } else if effective_dpi >= 150 {
            DpiTier::Sharp
        } else if effective_dpi >= 96 {
            DpiTier::Acceptable
        } else {
            DpiTier::LowRes
        };
        Self { pixel_w: meta.pixel_w, pixel_h: meta.pixel_h, width_pt: meta.width_pt, height_pt: meta.height_pt, dpi_x, dpi_y, effective_dpi, tier }
    }

    pub fn is_oversized(&self) -> bool {
        self.tier == DpiTier::Oversized
    }

    /// Format a compact live canvas badge such as `"124.0 × 82.0 mm · 248 DPI"`.
    pub fn format_live_badge(&self, units: Unit) -> String {
        let dims = units.size(self.width_pt.abs(), self.height_pt.abs());
        if self.effective_dpi > 0 { format!("{dims} · {} DPI", self.effective_dpi) } else { dims }
    }
}

/// Self-contained UI adjustment draft mirroring `pdfcraft_engine::ImageAdjustments` and
/// `RemoveBgOptions` 1-to-1.
#[derive(Clone, Debug, PartialEq)]
pub struct StudioDraft {
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub exposure: f32,
    pub sharpen: f32,
    pub auto_enhance: bool,
    pub greyscale: bool,
    pub bw_sauvola: bool,
    pub invert: bool,
    pub remove_bg_enabled: bool,
    pub bg_tolerance: f32,
    pub bg_feather: f32,
    pub bg_border_flood: bool,
    pub bg_target_rgb: [u8; 3],
    pub corner_radius_pct: f32,
    pub opacity: f32,
    pub border_width: f32,
    pub border_color: [u8; 3],
    pub target_max_dpi: Option<u32>,
}

impl Default for StudioDraft {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 0.0,
            saturation: 0.0,
            exposure: 0.0,
            sharpen: 0.0,
            auto_enhance: false,
            greyscale: false,
            bw_sauvola: false,
            invert: false,
            remove_bg_enabled: false,
            bg_tolerance: 18.0,
            bg_feather: 6.0,
            bg_border_flood: true,
            bg_target_rgb: [255, 255, 255],
            corner_radius_pct: 0.0,
            opacity: 1.0,
            border_width: 0.0,
            border_color: [30, 41, 59],
            target_max_dpi: None,
        }
    }
}

impl StudioDraft {
    /// Whether any pixel-processing adjustment differs from neutral.
    pub fn has_pixel_edits(&self) -> bool {
        self.brightness.abs() > 0.01
            || self.contrast.abs() > 0.01
            || self.saturation.abs() > 0.01
            || self.exposure.abs() > 0.01
            || self.sharpen > 0.01
            || self.auto_enhance
            || self.greyscale
            || self.bw_sauvola
            || self.invert
            || self.remove_bg_enabled
            || self.corner_radius_pct > 0.01
            || self.target_max_dpi.is_some()
    }

    /// Clear all pending pixel-processing adjustments while keeping frame/opacity settings.
    pub fn reset_pixel_edits(&mut self) {
        let opacity = self.opacity;
        let border_width = self.border_width;
        let border_color = self.border_color;
        *self = Self { opacity, border_width, border_color, ..Self::default() };
    }

    /// Wrap this draft into a [`StudioApplyRequest`] for engine execution.
    pub fn to_apply_request(&self, target_key: u64) -> StudioApplyRequest {
        StudioApplyRequest { target_key, draft: self.clone() }
    }

    /// Convert this UI adjustment draft into engine [`pdfcraft_engine::ImageAdjustments`].
    pub fn to_engine_adjustments(&self) -> pdfcraft_engine::ImageAdjustments {
        pdfcraft_engine::ImageAdjustments {
            brightness: (self.brightness / 100.0).clamp(-1.0, 1.0),
            contrast: (self.contrast / 100.0).clamp(-1.0, 1.0),
            saturation: (self.saturation / 100.0).clamp(-1.0, 1.0),
            exposure: (self.exposure / 100.0).clamp(-1.0, 1.0),
            sharpen: (self.sharpen / 100.0).clamp(0.0, 1.0),
            auto_enhance: self.auto_enhance,
            greyscale: self.greyscale,
            bw_sauvola: self.bw_sauvola,
            invert: self.invert,
            remove_bg: self.remove_bg_enabled.then_some(pdfcraft_engine::RemoveBgOptions {
                target_rgb: self.bg_target_rgb,
                tolerance: (self.bg_tolerance / 100.0).clamp(0.0, 1.0),
                feather: (self.bg_feather / 100.0).clamp(0.0, 1.0),
                border_flood: self.bg_border_flood,
            }),
            corner_radius_pct: self.corner_radius_pct.clamp(0.0, 50.0),
            target_max_dpi: self.target_max_dpi,
        }
    }
}

/// Concrete pixel-adjustment request handed to the engine when applying [`StudioDraft`].
#[derive(Clone, Debug, PartialEq)]
pub struct StudioApplyRequest {
    pub target_key: u64,
    pub draft: StudioDraft,
}

/// Persistent panel UI state for the currently inspected image.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageStudioState {
    pub target_key: Option<u64>,
    pub draft: StudioDraft,
    pub expanded_adjust: bool,
    pub rotate_angle_input: f32,
    pub border_enabled: bool,
    border_last_width: f32,
}

impl Default for ImageStudioState {
    fn default() -> Self {
        Self {
            target_key: None,
            draft: StudioDraft::default(),
            expanded_adjust: false,
            rotate_angle_input: 15.0,
            border_enabled: false,
            border_last_width: 1.5,
        }
    }
}

impl ImageStudioState {
    /// Whether the user has pending raster pixel adjustments ready to apply.
    pub fn dirty_adjustments(&self) -> bool {
        self.draft.has_pixel_edits()
    }

    /// Reset all studio sliders and sync live object properties for a newly selected image.
    pub fn reset_for(&mut self, key: u64, meta: &ImageMeta) {
        self.target_key = Some(key);
        self.draft = StudioDraft {
            opacity: if meta.current_opacity.is_finite() { meta.current_opacity.clamp(0.05, 1.0) } else { 1.0 },
            border_width: if meta.current_border_width.is_finite() { meta.current_border_width.max(0.0) } else { 0.0 },
            border_color: meta.current_border_color,
            ..StudioDraft::default()
        };
        self.border_enabled = self.draft.border_width > 0.01;
        if self.border_enabled {
            self.border_last_width = self.draft.border_width;
        }
        self.rotate_angle_input =
            if meta.current_angle_deg.is_finite() && meta.current_angle_deg.abs() > 0.01 { meta.current_angle_deg } else { 15.0 };
    }

    /// Sync state automatically when the selected image key changes.
    pub fn ensure_synced(&mut self, key: u64, meta: &ImageMeta) {
        if self.target_key != Some(key) {
            self.reset_for(key, meta);
        }
    }
}

/// Structured user actions emitted by [`show_studio_panel`].
#[derive(Clone, Debug, PartialEq)]
pub enum StudioPanelAction {
    ApplyAdjustments(StudioDraft),
    SetOpacity(f32),
    SetBorder { width: f32, color: [u8; 3] },
    OptimizeDpi(u32),
    EnterCrop,
    RotateCw,
    RotateCcw,
    RotateBy(f32),
    FlipH,
    FlipV,
    Replace,
    Duplicate,
    CopyToClipboard,
    SaveAs,
    Arrange(Arrange),
    Delete,
}

fn studio_heading(ui: &mut Ui, t: &Tokens, text: &str) {
    ui.add_space(5.0);
    ui.label(egui::RichText::new(text.to_uppercase()).font(theme::semibold(10.0)).color(t.text_faint).extra_letter_spacing(0.6));
    ui.add_space(2.0);
}

fn studio_card(ui: &mut Ui, t: &Tokens, body: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(t.card)
        .stroke(Stroke::new(1.0, t.divider))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width((ui.available_width()).max(160.0));
            body(ui);
        });
}

fn status_pill(ui: &mut Ui, label: &str, bg: Color32, fg: Color32) {
    let font = theme::semibold(10.0);
    let w = widgets::text_width(ui, label, &font);
    let (rect, _) = ui.allocate_exact_size(vec2(w + 12.0, 18.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(9), bg);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, font, fg);
}

fn toggle_chip(ui: &mut Ui, icon: &str, label: &str, active: bool, t: &Tokens) -> egui::Response {
    let font = if active { theme::semibold(11.0) } else { theme::medium(11.0) };
    let w = widgets::text_width(ui, label, &font);
    let (rect, resp) = ui.allocate_exact_size(vec2(w + 26.0, 23.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), active, label));
    let press = theme::Press::track(ui, &resp);
    let (fill, stroke, fg) = if active {
        (press.wash_color(t, true), Stroke::new(1.0, t.accent.gamma_multiply(0.55)), t.accent_text)
    } else {
        (press.fill(t.card, t.hover, t.pressed), Stroke::new(1.0, t.border), t.text)
    };
    ui.painter().rect(rect, CornerRadius::same(11), fill, stroke, StrokeKind::Inside);
    let body = rect.translate(press.offset());
    icons::paint(ui, Rect::from_min_size(egui::pos2(body.left() + 7.0, body.center().y - 6.0), vec2(12.0, 12.0)), icon, 12.0, fg);
    ui.painter().text(egui::pos2(body.left() + 21.0, body.center().y), Align2::LEFT_CENTER, label, font, fg);
    theme::hand(resp)
}

fn action_chip(ui: &mut Ui, icon: &str, label: &str, danger: bool, t: &Tokens) -> egui::Response {
    let font = theme::medium(11.0);
    let w = widgets::text_width(ui, label, &font);
    let (rect, resp) = ui.allocate_exact_size(vec2(w + 26.0, 23.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label));
    let press = theme::Press::track(ui, &resp);
    let danger_fg = if t.dark() { Color32::from_rgb(0xFD, 0xA4, 0xAF) } else { Color32::from_rgb(0xBE, 0x12, 0x3C) };
    let danger_hover = if t.dark() { Color32::from_rgb(0x47, 0x18, 0x25) } else { Color32::from_rgb(0xFD, 0xEA, 0xEF) };
    let (fill, stroke, fg) = if danger {
        (press.fill(t.card, danger_hover, danger_hover), Stroke::new(1.0, danger_fg.gamma_multiply(0.45)), danger_fg)
    } else {
        (press.fill(t.card, t.hover, t.pressed), Stroke::new(1.0, t.border), t.text)
    };
    ui.painter().rect(rect, CornerRadius::same(6), fill, stroke, StrokeKind::Inside);
    let body = rect.translate(press.offset());
    icons::paint(ui, Rect::from_min_size(egui::pos2(body.left() + 7.0, body.center().y - 6.0), vec2(12.0, 12.0)), icon, 12.0, fg);
    ui.painter().text(egui::pos2(body.left() + 21.0, body.center().y), Align2::LEFT_CENTER, label, font, fg);
    theme::hand(resp)
}

fn slider_row(ui: &mut Ui, t: &Tokens, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>, suffix: &str) -> egui::Response {
    let label_w = 72.0;
    let avail = ui.available_width();
    let slider_w = (avail - label_w - 58.0).clamp(52.0, SLIDER_WIDTH);
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(label_w, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.label(egui::RichText::new(label).font(theme::regular(11.5)).color(t.text_muted));
        });
        ui.scope(|ui| {
            ui.spacing_mut().slider_width = slider_w;
            let mut slider = egui::Slider::new(value, range).step_by(1.0).clamping(egui::SliderClamping::Always);
            if !suffix.is_empty() {
                slider = slider.suffix(suffix);
            }
            ui.add(slider)
        })
        .inner
    })
    .inner
}

/// Render the executive Image Studio side panel for a selected image.
///
/// Returns `Some(StudioPanelAction)` whenever the user triggers an action.
pub fn show_studio_panel(ui: &mut Ui, t: &Tokens, units: Unit, meta: &ImageMeta, state: &mut ImageStudioState) -> Option<StudioPanelAction> {
    let mut action: Option<StudioPanelAction> = None;
    let summary = ImageQualitySummary::from_meta(meta);

    // 1. Quality & Dimensions Card.
    studio_card(ui, t, |ui| {
        ui.horizontal(|ui| {
            let icon_rect = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover()).0;
            icons::paint(ui, icon_rect, "image", 15.0, t.accent);
            let title = if meta.is_raster { "Image Studio" } else { "Vector Graphic" };
            ui.label(egui::RichText::new(title).font(theme::semibold(13.0)).color(t.text));
            if meta.is_raster && summary.effective_dpi > 0 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (bg, fg) = summary.tier.colors(t.dark());
                    status_pill(ui, summary.tier.label(), bg, fg);
                });
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if meta.is_raster && meta.pixel_w > 0 && meta.pixel_h > 0 {
                ui.label(egui::RichText::new(format!("{} × {} px", meta.pixel_w, meta.pixel_h)).font(theme::medium(11.5)).color(t.text));
                ui.label(egui::RichText::new("·").color(t.text_faint));
                ui.label(egui::RichText::new(format!("{} DPI", summary.effective_dpi)).font(theme::semibold(11.5)).color(t.text));
            } else {
                ui.label(egui::RichText::new("Resolution-independent vector").font(theme::regular(11.5)).color(t.text_muted));
            }
        });
        ui.label(egui::RichText::new(units.size(meta.width_pt.abs(), meta.height_pt.abs())).font(theme::regular(11.5)).color(t.text_muted));

        if meta.is_raster && summary.is_oversized() {
            ui.add_space(6.0);
            if toggle_chip(ui, "gauge", "Optimize 150 DPI", true, t)
                .on_hover_text("Downsample oversized image to 150 DPI to shrink PDF file size")
                .clicked()
            {
                action = Some(StudioPanelAction::OptimizeDpi(OPTIMIZE_TARGET_DPI));
            }
        }
    });

    // 2. Quick Magic Actions Row (raster images only).
    if meta.is_raster {
        studio_heading(ui, t, "Quick Magic");
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            if toggle_chip(ui, "sparkles", "Auto-Enhance", state.draft.auto_enhance, t).clicked() {
                state.draft.auto_enhance = !state.draft.auto_enhance;
            }
            if toggle_chip(ui, "eraser", "Remove White BG", state.draft.remove_bg_enabled, t).clicked() {
                state.draft.remove_bg_enabled = !state.draft.remove_bg_enabled;
            }
            if toggle_chip(ui, "contrast", "Greyscale", state.draft.greyscale, t).clicked() {
                state.draft.greyscale = !state.draft.greyscale;
                if state.draft.greyscale {
                    state.draft.bw_sauvola = false;
                }
            }
            if toggle_chip(ui, "scan", "B&W Scan", state.draft.bw_sauvola, t).clicked() {
                state.draft.bw_sauvola = !state.draft.bw_sauvola;
                if state.draft.bw_sauvola {
                    state.draft.greyscale = false;
                }
            }
            if toggle_chip(ui, "blend", "Invert", state.draft.invert, t).clicked() {
                state.draft.invert = !state.draft.invert;
            }
        });

        // Remove White BG sub-controls when active.
        if state.draft.remove_bg_enabled {
            ui.add_space(6.0);
            studio_card(ui, t, |ui| {
                ui.label(egui::RichText::new("Background Removal").font(theme::semibold(11.5)).color(t.text));
                ui.add_space(4.0);
                slider_row(ui, t, "Tolerance", &mut state.draft.bg_tolerance, 5.0..=50.0, "%");
                slider_row(ui, t, "Edge Feather", &mut state.draft.bg_feather, 0.0..=25.0, "%");
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.add(widgets::checkbox(&mut state.draft.bg_border_flood, "Edge-only flood"))
                        .on_hover_text("Protects interior white areas by only removing background connected to the edges");
                });
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Target colour").font(theme::regular(11.5)).color(t.text_muted));
                    ui.color_edit_button_srgb(&mut state.draft.bg_target_rgb);
                    if state.draft.bg_target_rgb != [255, 255, 255] && ui.small_button("White").clicked() {
                        state.draft.bg_target_rgb = [255, 255, 255];
                    }
                });
            });
        }
    }

    // 3. Tone & Clarity Sliders + Opacity.
    ui.add_space(6.0);
    let header_resp = ui.horizontal(|ui| {
        let chev = if state.expanded_adjust { "chevron-down" } else { "chevron-right" };
        let (icon_rect, icon_resp) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::click());
        icons::paint(ui, icon_rect, chev, 13.0, t.text_muted);
        let lbl = ui.add(
            egui::Label::new(egui::RichText::new("TONE & CLARITY").font(theme::semibold(10.5)).color(t.text_faint).extra_letter_spacing(0.6))
                .sense(Sense::click()),
        );
        icon_resp.union(lbl)
    });
    if theme::hand(header_resp.inner).clicked() {
        state.expanded_adjust = !state.expanded_adjust;
    }

    if state.expanded_adjust {
        ui.add_space(3.0);
        studio_card(ui, t, |ui| {
            if meta.is_raster {
                slider_row(ui, t, "Brightness", &mut state.draft.brightness, -100.0..=100.0, "");
                slider_row(ui, t, "Contrast", &mut state.draft.contrast, -100.0..=100.0, "");
                slider_row(ui, t, "Saturation", &mut state.draft.saturation, -100.0..=100.0, "");
                slider_row(ui, t, "Exposure", &mut state.draft.exposure, -100.0..=100.0, "");
                slider_row(ui, t, "Sharpness", &mut state.draft.sharpen, 0.0..=100.0, "");
                ui.add_space(2.0);
            }
            let mut opacity_pct = (state.draft.opacity * 100.0).round().clamp(5.0, 100.0);
            let op_resp = slider_row(ui, t, "Opacity", &mut opacity_pct, 5.0..=100.0, "%");
            let new_opacity = (opacity_pct / 100.0).clamp(0.05, 1.0);
            if (new_opacity - state.draft.opacity).abs() > 1e-4 {
                state.draft.opacity = new_opacity;
            }
            if op_resp.drag_stopped() || op_resp.lost_focus() || (op_resp.changed() && !op_resp.dragged()) {
                action = Some(StudioPanelAction::SetOpacity(state.draft.opacity));
            }
        });
    }

    // 4. Style & Frame (Corner Radius + Border).
    studio_heading(ui, t, "Style & Frame");
    studio_card(ui, t, |ui| {
        if meta.is_raster {
            slider_row(ui, t, "Corner Radius", &mut state.draft.corner_radius_pct, 0.0..=50.0, "%");
            ui.label(egui::RichText::new("50% = Circle / Oval").font(theme::regular(10.5)).color(t.text_faint));
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            if ui.add(widgets::checkbox(&mut state.border_enabled, "Border")).changed() {
                if state.border_enabled {
                    state.draft.border_width = state.border_last_width.max(1.0);
                } else {
                    if state.draft.border_width > 0.01 {
                        state.border_last_width = state.draft.border_width;
                    }
                    state.draft.border_width = 0.0;
                }
                action = Some(StudioPanelAction::SetBorder { width: state.draft.border_width, color: state.draft.border_color });
            }
            if state.border_enabled {
                let w_resp = ui.add(egui::DragValue::new(&mut state.draft.border_width).range(0.5..=24.0).speed(0.25).suffix(" pt"));
                if state.draft.border_width > 0.01 {
                    state.border_last_width = state.draft.border_width;
                }
                let c_resp = ui.color_edit_button_srgb(&mut state.draft.border_color);
                if w_resp.drag_stopped() || w_resp.lost_focus() || c_resp.changed() {
                    action = Some(StudioPanelAction::SetBorder { width: state.draft.border_width, color: state.draft.border_color });
                }
            }
        });
    });

    // Pending pixel adjustments Apply / Reset Bar.
    if meta.is_raster && state.dirty_adjustments() {
        ui.add_space(8.0);
        egui::Frame::new()
            .fill(t.accent_soft)
            .stroke(Stroke::new(1.0, t.accent.gamma_multiply(0.45)))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width((ui.available_width()).max(160.0));
                ui.horizontal(|ui| {
                    if widgets::icon_pill(ui, "check", "Apply Adjustments", true).clicked() {
                        action = Some(StudioPanelAction::ApplyAdjustments(state.draft.clone()));
                    }
                    if widgets::pill_button(ui, "Reset", false).clicked() {
                        state.draft.reset_pixel_edits();
                    }
                });
            });
    }

    // 5. Transform & Crop.
    studio_heading(ui, t, "Transform");
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        if ui.add_enabled_ui(meta.is_raster, |ui| action_chip(ui, "crop", "Crop", false, t)).inner.clicked() {
            action = Some(StudioPanelAction::EnterCrop);
        }
        if action_chip(ui, "rotate-ccw", "90° CCW", false, t).clicked() {
            action = Some(StudioPanelAction::RotateCcw);
        }
        if action_chip(ui, "rotate-cw", "90° CW", false, t).clicked() {
            action = Some(StudioPanelAction::RotateCw);
        }
        if action_chip(ui, "flip-horizontal-2", "Flip H", false, t).clicked() {
            action = Some(StudioPanelAction::FlipH);
        }
        if action_chip(ui, "flip-vertical-2", "Flip V", false, t).clicked() {
            action = Some(StudioPanelAction::FlipV);
        }
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Angle").font(theme::regular(12.0)).color(t.text_muted));
        ui.add(egui::DragValue::new(&mut state.rotate_angle_input).range(-360.0..=360.0).speed(1.0).suffix("°"));
        if ui.button("Rotate").clicked() {
            action = Some(StudioPanelAction::RotateBy(state.rotate_angle_input));
        }
    });

    // 6. Arrange (Z-Order).
    studio_heading(ui, t, "Arrange");
    ui.add_enabled_ui(!meta.is_added, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            for (label, how) in
                [("Bring to front", Arrange::Front), ("Forward", Arrange::Forward), ("Backward", Arrange::Backward), ("Send to back", Arrange::Back)]
            {
                if ui.button(label).clicked() {
                    action = Some(StudioPanelAction::Arrange(how));
                }
            }
        });
    });

    // 7. File & Object Actions.
    studio_heading(ui, t, "Actions");
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        if action_chip(ui, "replace", "Replace", false, t).clicked() {
            action = Some(StudioPanelAction::Replace);
        }
        if action_chip(ui, "copy-plus", "Duplicate", false, t).clicked() {
            action = Some(StudioPanelAction::Duplicate);
        }
        if ui.add_enabled_ui(meta.is_raster, |ui| action_chip(ui, "copy", "Copy Image", false, t)).inner.clicked() {
            action = Some(StudioPanelAction::CopyToClipboard);
        }
        if ui.add_enabled_ui(meta.is_raster, |ui| action_chip(ui, "save", "Save As…", false, t)).inner.clicked() {
            action = Some(StudioPanelAction::SaveAs);
        }
        if action_chip(ui, "trash-2", "Delete", true, t).clicked() {
            action = Some(StudioPanelAction::Delete);
        }
    });

    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    #[test]
    fn all_studio_panel_icons_exist() {
        for name in [
            "image",
            "gauge",
            "sparkles",
            "eraser",
            "contrast",
            "scan",
            "blend",
            "chevron-down",
            "chevron-right",
            "check",
            "crop",
            "rotate-ccw",
            "rotate-cw",
            "flip-horizontal-2",
            "flip-vertical-2",
            "replace",
            "copy-plus",
            "copy",
            "save",
            "trash-2",
        ] {
            assert!(crate::icons::exists(name), "missing icon {name:?}");
        }
    }

    #[test]
    fn dpi_quality_tiers_classify_correctly() {
        // 300 x 300 px at 2 x 2 inches (144 pt) = 150 DPI -> Sharp.
        let sharp =
            ImageQualitySummary::from_meta(&ImageMeta { pixel_w: 300, pixel_h: 300, width_pt: 144.0, height_pt: 144.0, ..Default::default() });
        assert_eq!(sharp.effective_dpi, 150);
        assert_eq!(sharp.tier, DpiTier::Sharp);
        assert!(!sharp.is_oversized());
        assert_eq!(sharp.format_live_badge(Unit::Inches), "2.00 × 2.00 in · 150 DPI");

        // 240 x 240 px at 2 x 2 inches = 120 DPI -> Acceptable.
        let ok = ImageQualitySummary::from_meta(&ImageMeta { pixel_w: 240, pixel_h: 240, width_pt: 144.0, height_pt: 144.0, ..Default::default() });
        assert_eq!(ok.effective_dpi, 120);
        assert_eq!(ok.tier, DpiTier::Acceptable);

        // 100 x 100 px at 2 x 2 inches = 50 DPI -> LowRes.
        let low = ImageQualitySummary::from_meta(&ImageMeta { pixel_w: 100, pixel_h: 100, width_pt: 144.0, height_pt: 144.0, ..Default::default() });
        assert_eq!(low.effective_dpi, 50);
        assert_eq!(low.tier, DpiTier::LowRes);

        // 1200 x 1200 px at 2 x 2 inches = 600 DPI -> Oversized.
        let big =
            ImageQualitySummary::from_meta(&ImageMeta { pixel_w: 1200, pixel_h: 1200, width_pt: 144.0, height_pt: 144.0, ..Default::default() });
        assert_eq!(big.effective_dpi, 600);
        assert_eq!(big.tier, DpiTier::Oversized);
        assert!(big.is_oversized());
    }

    #[test]
    fn studio_state_dirty_tracking_and_reset_for_selection() {
        let mut st = ImageStudioState::default();
        assert!(!st.dirty_adjustments());

        st.draft.brightness = 25.0;
        st.draft.remove_bg_enabled = true;
        assert!(st.dirty_adjustments());

        let req = st.draft.to_apply_request(99);
        assert_eq!(req.target_key, 99);
        assert_eq!(req.draft.brightness, 25.0);

        let meta = ImageMeta {
            pixel_w: 800,
            pixel_h: 600,
            width_pt: 200.0,
            height_pt: 150.0,
            current_opacity: 0.75,
            current_border_width: 2.0,
            current_border_color: [10, 20, 30],
            current_angle_deg: 30.0,
            ..Default::default()
        };
        st.reset_for(42, &meta);
        assert_eq!(st.target_key, Some(42));
        assert!(!st.dirty_adjustments());
        assert!((st.draft.opacity - 0.75).abs() < 1e-4);
        assert!(st.border_enabled);
        assert!((st.draft.border_width - 2.0).abs() < 1e-4);
        assert_eq!(st.draft.border_color, [10, 20, 30]);
        assert_eq!(st.rotate_angle_input, 30.0);
    }

    #[test]
    fn interactive_studio_panel_emits_magic_optimize_border_and_apply_actions() {
        struct HarnessState {
            ready: bool,
            meta: ImageMeta,
            studio: ImageStudioState,
            actions: Vec<StudioPanelAction>,
        }
        let meta = ImageMeta {
            pixel_w: 1800,
            pixel_h: 1200,
            width_pt: 216.0, // 3 in -> 600 DPI (Oversized!)
            height_pt: 144.0,
            is_raster: true,
            current_opacity: 1.0,
            ..Default::default()
        };
        let mut studio = ImageStudioState::default();
        studio.reset_for(1, &meta);
        let initial = HarnessState { ready: false, meta, studio, actions: Vec::new() };

        let mut h = Harness::builder().with_size(vec2(340.0, 1400.0)).build_ui_state(
            |ui, st: &mut HarnessState| {
                let ctx = ui.ctx().clone();
                if !st.ready {
                    st.ready = true;
                    ctx.set_fonts(theme::font_definitions());
                    egui_extras::install_image_loaders(&ctx);
                    theme::apply(&ctx, theme::ThemeKind::Light);
                    return;
                }
                let t = Tokens::get(&ctx);
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if let Some(a) = show_studio_panel(ui, &t, Unit::Millimetres, &st.meta, &mut st.studio) {
                        st.actions.push(a);
                    }
                });
            },
            initial,
        );
        h.run_steps(3);

        // Oversized image displays 1-click Optimize 150 DPI button.
        h.get_by_label("Optimize 150 DPI").click();
        h.run_steps(1);
        assert_eq!(h.state().actions.last(), Some(&StudioPanelAction::OptimizeDpi(150)));

        // Toggle Auto-Enhance + Remove White BG + Greyscale -> B&W Scan mutual exclusion.
        h.get_by_label("Auto-Enhance").click();
        h.run_steps(1);
        h.get_by_label("Remove White BG").click();
        h.run_steps(1);
        h.get_by_label("Greyscale").click();
        h.run_steps(1);
        assert!(h.state().studio.draft.greyscale);
        h.get_by_label("B&W Scan").click();
        h.run_steps(2);
        assert!(h.state().studio.draft.bw_sauvola);
        assert!(!h.state().studio.draft.greyscale);
        assert!(h.state().studio.dirty_adjustments());

        h.get_by_label("Apply Adjustments").click();
        h.run_steps(1);
        match h.state().actions.last() {
            Some(StudioPanelAction::ApplyAdjustments(draft)) => {
                assert!(draft.auto_enhance);
                assert!(draft.remove_bg_enabled);
                assert!(draft.bw_sauvola);
                assert!(draft.bg_border_flood);
            }
            other => panic!("expected ApplyAdjustments, got {other:?}"),
        }

        // Reset clears pending pixel adjustments cleanly.
        h.get_by_label("Reset").click();
        h.run_steps(2);
        assert!(!h.state().studio.dirty_adjustments());

        // Toggle Border checkbox -> emits SetBorder with non-zero width.
        h.get_by_label("Border").click();
        h.run_steps(1);
        assert!(matches!(h.state().actions.last(), Some(StudioPanelAction::SetBorder { width, .. }) if *width >= 1.0));

        // Crop, Arrange, Copy, and Delete buttons emit their actions.
        h.get_by_label("Crop").click();
        h.run_steps(1);
        assert_eq!(h.state().actions.last(), Some(&StudioPanelAction::EnterCrop));

        h.get_by_label("Forward").click();
        h.run_steps(1);
        assert_eq!(h.state().actions.last(), Some(&StudioPanelAction::Arrange(Arrange::Forward)));

        h.get_by_label("Copy Image").click();
        h.run_steps(1);
        assert_eq!(h.state().actions.last(), Some(&StudioPanelAction::CopyToClipboard));

        h.get_by_label("Delete").click();
        h.run_steps(1);
        assert_eq!(h.state().actions.last(), Some(&StudioPanelAction::Delete));
    }

    #[test]
    fn studio_panel_renders_cleanly_in_dark_theme_and_vector_mode() {
        let ctx = egui::Context::default();
        ctx.set_fonts(theme::font_definitions());
        egui_extras::install_image_loaders(&ctx);
        theme::apply(&ctx, theme::ThemeKind::Dark);
        let t = Tokens::get(&ctx);
        let meta = ImageMeta { width_pt: 200.0, height_pt: 120.0, is_raster: false, ..Default::default() };
        let mut st = ImageStudioState::default();
        st.ensure_synced(7, &meta);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let _ = show_studio_panel(ui, &t, Unit::Points, &meta, &mut st);
        });
        assert!(!output.shapes.is_empty());
        output.drop_without_applying_deltas();
    }
}
