//! Redact a PDF (execution plan M8.5–M8.6): mark text and areas with the Redact tool (drag across
//! text to mark it, drag elsewhere to mark a box), mark whole pages, find text or Smart Patterns
//! (Emails, Phones/AU, Credit Cards, ABN/ACN, Dates, SSN/TFN) and mark every match, set the
//! default box colour and overlay text, apply all marks, and display a crisp green
//! **"Redaction Verified"** receipt confirming zero residual matches.

use std::ops::Range;

use egui::{Align2, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, pos2, vec2};
use pdfcraft_engine::{Edit, NewAnnotation, REDACT_PATTERNS, REDACTION_CODE_SETS, RedactPattern, RedactionCodeSet, Rgb, Shape, Style, rect_quad};
use pdfcraft_render::DocInfo;

use crate::canvas::{DocView, PageXform};
use crate::theme::{self, ThemeKind, Tokens};
use crate::{PdfCraftApp, icons, widgets};

const MARK_RED: Color32 = Color32::from_rgb(0xE3, 0x22, 0x22);

/// Quick-select Smart Redaction Patterns tailored for business & Australian/global PII.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SmartPattern {
    Emails,
    PhonesAu,
    CreditCards,
    AbnAcn,
    Dates,
    SsnTfn,
}

/// All six Smart Patterns in toolbar display order.
pub const SMART_PATTERNS: [SmartPattern; 6] =
    [SmartPattern::Emails, SmartPattern::PhonesAu, SmartPattern::CreditCards, SmartPattern::AbnAcn, SmartPattern::Dates, SmartPattern::SsnTfn];

impl SmartPattern {
    pub fn label(self) -> &'static str {
        match self {
            Self::Emails => "Emails",
            Self::PhonesAu => "Phones/AU",
            Self::CreditCards => "Credit Cards",
            Self::AbnAcn => "ABN/ACN",
            Self::Dates => "Dates",
            Self::SsnTfn => "SSN/TFN",
        }
    }

    /// Corresponding built-in engine [`RedactPattern`], when one maps directly.
    pub fn engine_pattern(self) -> Option<RedactPattern> {
        match self {
            Self::Emails => Some(RedactPattern::Email),
            Self::PhonesAu => Some(RedactPattern::Phone),
            Self::CreditCards => Some(RedactPattern::CreditCard),
            Self::Dates => Some(RedactPattern::Date),
            Self::SsnTfn => Some(RedactPattern::Ssn),
            Self::AbnAcn => None,
        }
    }

    /// Find all character-index ranges matching this smart pattern in `chars`.
    pub fn find_matches(self, chars: &[char]) -> Vec<Range<usize>> {
        let mut ranges = Vec::new();
        match self {
            Self::Emails => ranges.extend(pdfcraft_engine::find_pattern(RedactPattern::Email, chars)),
            Self::PhonesAu => {
                ranges.extend(pdfcraft_engine::find_pattern(RedactPattern::Phone, chars));
                ranges.extend(find_au_phones(chars));
            }
            Self::CreditCards => ranges.extend(pdfcraft_engine::find_pattern(RedactPattern::CreditCard, chars)),
            Self::AbnAcn => ranges.extend(find_abn_acn(chars)),
            Self::Dates => ranges.extend(pdfcraft_engine::find_pattern(RedactPattern::Date, chars)),
            Self::SsnTfn => {
                ranges.extend(pdfcraft_engine::find_pattern(RedactPattern::Ssn, chars));
                ranges.extend(find_au_tfn(chars));
            }
        }
        merge_ranges(ranges)
    }
}

fn merge_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.retain(|r| r.start < r.end);
    ranges.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| b.end.cmp(&a.end)));
    let mut out: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = out.last_mut()
            && r.start <= last.end
        {
            last.end = last.end.max(r.end);
        } else {
            out.push(r);
        }
    }
    out
}

fn is_word_char(c: Option<&char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric())
}

fn preceded_by_keyword(chars: &[char], start: usize, keyword: &str) -> bool {
    let lookback = start.saturating_sub(14);
    let prefix: String = chars[lookback..start].iter().collect();
    prefix.to_ascii_uppercase().contains(keyword)
}

/// Extract a contiguous run of digits separated only by single characters in `seps` starting at `start`.
fn scan_digit_run(chars: &[char], start: usize, seps: &[char], max_digits: usize) -> Option<(usize, Vec<u8>, usize)> {
    if !chars.get(start).is_some_and(char::is_ascii_digit) {
        return None;
    }
    if start > 0 && is_word_char(chars.get(start - 1)) {
        return None;
    }
    let mut digits = Vec::new();
    let mut seps_seen = 0usize;
    let mut i = start;
    let mut last_digit_end = start;
    while i < chars.len() && digits.len() <= max_digits {
        let c = chars[i];
        if c.is_ascii_digit() {
            digits.push(c as u8 - b'0');
            i += 1;
            last_digit_end = i;
        } else if seps.contains(&c) && chars.get(i + 1).is_some_and(char::is_ascii_digit) {
            seps_seen += 1;
            i += 1;
        } else {
            break;
        }
    }
    if is_word_char(chars.get(last_digit_end)) {
        return None;
    }
    Some((last_digit_end, digits, seps_seen))
}

/// Official ATO ABN check (11 digits, weighted mod 89).
pub fn is_valid_abn(digits: &[u8]) -> bool {
    if digits.len() != 11 || digits[0] == 0 {
        return false;
    }
    const WEIGHTS: [u32; 11] = [10, 1, 3, 5, 7, 9, 11, 13, 15, 17, 19];
    let mut sum = u32::from(digits[0] - 1) * WEIGHTS[0];
    for (d, w) in digits[1..].iter().zip(&WEIGHTS[1..]) {
        sum += u32::from(*d) * w;
    }
    sum.is_multiple_of(89)
}

/// Official ASIC ACN check (9 digits, weighted mod 10).
pub fn is_valid_acn(digits: &[u8]) -> bool {
    if digits.len() != 9 {
        return false;
    }
    const WEIGHTS: [u32; 8] = [8, 7, 6, 5, 4, 3, 2, 1];
    let sum: u32 = digits[..8].iter().zip(&WEIGHTS).map(|(d, w)| u32::from(*d) * w).sum();
    let check = (10 - (sum % 10)) % 10;
    u32::from(digits[8]) == check
}

/// Official ATO TFN check (9-digit or legacy 8-digit weighted mod 11).
pub fn is_valid_tfn(digits: &[u8]) -> bool {
    match digits.len() {
        9 => {
            const WEIGHTS: [u32; 9] = [1, 4, 3, 7, 5, 8, 6, 9, 10];
            let sum: u32 = digits.iter().zip(&WEIGHTS).map(|(d, w)| u32::from(*d) * w).sum();
            sum > 0 && sum.is_multiple_of(11)
        }
        8 => {
            const WEIGHTS: [u32; 8] = [10, 7, 8, 4, 6, 3, 5, 1];
            let sum: u32 = digits.iter().zip(&WEIGHTS).map(|(d, w)| u32::from(*d) * w).sum();
            sum > 0 && sum.is_multiple_of(11)
        }
        _ => false,
    }
}

fn find_abn_acn(chars: &[char]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some((end, digits, seps)) = scan_digit_run(chars, i, &[' ', '-'], 12) {
            let abn_ok = digits.len() == 11 && is_valid_abn(&digits) && (seps >= 1 || preceded_by_keyword(chars, i, "ABN"));
            let acn_ok = digits.len() == 9 && is_valid_acn(&digits) && (seps >= 2 || preceded_by_keyword(chars, i, "ACN"));
            if abn_ok || acn_ok {
                out.push(i..end);
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn find_au_tfn(chars: &[char]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some((end, digits, seps)) = scan_digit_run(chars, i, &[' ', '-'], 10) {
            let formatted = (digits.len() == 9 && seps == 2) || (digits.len() == 8 && seps >= 1);
            let labelled = (digits.len() == 9 || digits.len() == 8) && preceded_by_keyword(chars, i, "TFN");
            if (formatted || labelled) && is_valid_tfn(&digits) {
                out.push(i..end);
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn find_au_phones(chars: &[char]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if let Some((end, digits, seps)) = scan_digit_run(chars, i, &[' ', '-'], 11) {
            // Unspaced AU mobile (`0412345678`) or spaced 6-digit 13-number (`13 11 14`).
            let au_mobile = digits.len() == 10 && digits[0] == 0 && digits[1] == 4;
            let au_13 = digits.len() == 6 && seps == 2 && digits[0] == 1 && digits[1] == 3;
            let au_1300_1800 = digits.len() == 10 && digits[0] == 1 && (digits[1] == 3 || digits[1] == 8) && digits[2] == 0 && digits[3] == 0;
            if au_mobile || au_13 || au_1300_1800 {
                out.push(i..end);
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Post-apply verification receipt confirming applied redactions and residual match count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedactionReceipt {
    /// Number of redaction marks permanently applied.
    pub applied_count: usize,
    /// Remaining unredacted matches found in the document text layer (expected `0`).
    pub residual_matches: usize,
    /// Smart pattern verified against, if any.
    pub pattern: Option<SmartPattern>,
    /// Phrase verified against, if any.
    pub query: Option<String>,
}

impl RedactionReceipt {
    /// `true` when at least one redaction was applied and zero residual matches remain.
    pub fn is_verified(&self) -> bool {
        self.applied_count > 0 && self.residual_matches == 0
    }

    /// Concise receipt detail line shown inside the verification banner.
    pub fn detail_line(&self) -> String {
        let noun = if self.applied_count == 1 { "redaction" } else { "redactions" };
        if self.residual_matches == 0 {
            format!("{} {noun} applied · 0 residual matches verified", self.applied_count)
        } else {
            let match_noun = if self.residual_matches == 1 { "match" } else { "matches" };
            format!("{} {noun} applied · {} residual {match_noun} remaining", self.applied_count, self.residual_matches)
        }
    }
}

/// Re-scan `doc` after applying redactions and produce a [`RedactionReceipt`].
pub fn verify_redactions(doc: &pdfcraft_engine::Document, draft: &SearchDraft, applied_count: usize) -> RedactionReceipt {
    let mut residual = doc.redaction_marks();
    let needles = match draft.mode {
        SearchMode::Phrase if !draft.text.trim().is_empty() => vec![draft.text.clone()],
        SearchMode::Words => pdfcraft_engine::redact_word_list(&draft.words),
        SearchMode::Phrase | SearchMode::Patterns => Vec::new(),
    };
    let should_scan = draft.mode == SearchMode::Patterns || !needles.is_empty();
    if should_scan {
        let config = pdfcraft_render::RenderConfig { password: doc.password.as_deref().map(std::sync::Arc::from), ..Default::default() };
        let mut r = pdfcraft_render::PageRenderer::new(doc.bytes.clone(), config);
        for page in 0..doc.info.pages.len() {
            let out = r.render(pdfcraft_render::RenderRequest { page, kind: pdfcraft_render::RequestKind::Text, scale: 1.0, ..Default::default() });
            let Some(text) = out.text else { continue };
            let hits = match draft.mode {
                SearchMode::Patterns => {
                    if let Some(sp) = draft.smart_pattern {
                        text.find_with(|c| sp.find_matches(c))
                    } else {
                        text.find_with(|c| pdfcraft_engine::find_pattern(draft.pattern, c))
                    }
                }
                _ => needles.iter().flat_map(|w| text.find_opts(w, draft.case_sensitive, draft.whole_words)).collect(),
            };
            residual = residual.saturating_add(hits.len());
        }
    }
    RedactionReceipt {
        applied_count,
        residual_matches: residual,
        pattern: (draft.mode == SearchMode::Patterns).then_some(draft.smart_pattern).flatten(),
        query: (draft.mode == SearchMode::Phrase && !draft.text.trim().is_empty()).then(|| draft.text.trim().to_owned()),
    }
}

/// Render the crisp green **"Redaction Verified"** receipt banner (or amber warning when residual
/// matches were detected). Returns `true` if the user clicked the dismiss button.
pub fn verification_receipt_banner(ui: &mut egui::Ui, receipt: &RedactionReceipt, t: &Tokens) -> bool {
    let dark = t.kind == ThemeKind::Dark;
    let verified = receipt.is_verified();
    let (fill, border, accent_col, icon_name, heading) = if verified {
        (
            if dark { Color32::from_rgb(0x13, 0x34, 0x22) } else { Color32::from_rgb(0xE8, 0xF7, 0xED) },
            if dark { Color32::from_rgb(0x22, 0xC5, 0x5E) } else { Color32::from_rgb(0x16, 0xA3, 0x4A) },
            if dark { Color32::from_rgb(0x86, 0xEF, 0xAC) } else { Color32::from_rgb(0x12, 0x5E, 0x2E) },
            "shield-check",
            "Redaction Verified",
        )
    } else {
        (
            if dark { Color32::from_rgb(0x3E, 0x2C, 0x10) } else { Color32::from_rgb(0xFE, 0xF3, 0xE2) },
            if dark { Color32::from_rgb(0xF5, 0x9E, 0x0B) } else { Color32::from_rgb(0xD9, 0x77, 0x06) },
            if dark { Color32::from_rgb(0xFC, 0xD3, 0x4D) } else { Color32::from_rgb(0x8A, 0x3E, 0x06) },
            "triangle-alert",
            "Redaction Check",
        )
    };
    let mut dismissed = false;
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.25, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (icon_rect, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                icons::paint(ui, icon_rect, icon_name, 17.0, border);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(egui::RichText::new(heading).font(theme::semibold(12.5)).color(accent_col));
                    ui.label(egui::RichText::new(receipt.detail_line()).font(theme::regular(11.5)).color(t.text));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icons::button(ui, "x", 22.0, false, "Dismiss receipt").clicked() {
                        dismissed = true;
                    }
                });
            });
        });
    dismissed
}

/// Redaction Tool Properties: what new marks look like once applied.
#[derive(Clone, Debug, PartialEq)]
pub struct RedactPrefs {
    /// Box colour (`None` = no box, the content just disappears).
    pub fill: Option<Rgb>,
    pub use_overlay: bool,
    pub overlay: String,
    /// The overlay text is the picked redaction codes instead of `overlay`.
    pub use_code: bool,
    pub code_set: RedactionCodeSet,
    pub codes: Vec<&'static str>,
    /// Overlay text font, size (0 = auto), colour, alignment and repetition.
    pub look: pdfcraft_engine::OverlayLook,
}

impl Default for RedactPrefs {
    fn default() -> Self {
        Self {
            fill: Some([0.0, 0.0, 0.0]),
            use_overlay: false,
            overlay: String::new(),
            use_code: false,
            // Infallible: a non-empty constant array.
            code_set: REDACTION_CODE_SETS[0],
            codes: Vec::new(),
            look: Default::default(),
        }
    }
}

impl RedactPrefs {
    pub fn overlay_text(&self) -> String {
        match (self.use_overlay, self.use_code) {
            (false, _) => String::new(),
            (true, false) => self.overlay.clone(),
            // `codes` only ever holds codes of `code_set`, so this can't fail.
            (true, true) => self.code_set.overlay(&self.codes).unwrap_or_default(),
        }
    }

    pub fn mark(&self, page: usize, quads: Vec<[f64; 8]>, author: &str) -> Edit {
        let shape = Shape::Redact { quads, overlay: self.overlay_text(), look: self.look };
        let mut style = Style::default_for(&shape);
        style.fill = self.fill;
        Edit::AddAnnotation(NewAnnotation { page, shape, style, contents: String::new(), author: author.to_string() })
    }
}

/// Redact pages: which pages to mark.
#[derive(Clone, Debug, PartialEq)]
pub struct PagesDraft {
    pub current: bool,
    pub from: usize,
    pub to: usize,
}

impl Default for PagesDraft {
    fn default() -> Self {
        Self { current: true, from: 1, to: 1 }
    }
}

/// What Find text and redact looks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchMode {
    #[default]
    Phrase,
    /// Every word or phrase of a list, one per line.
    Words,
    Patterns,
}

/// Find text and redact.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchDraft {
    pub mode: SearchMode,
    pub text: String,
    /// The word list, one word or phrase per line.
    pub words: String,
    pub case_sensitive: bool,
    pub whole_words: bool,
    pub pattern: RedactPattern,
    /// Active Smart Pattern quick-select preset (overrides `pattern` when set in `Patterns` mode).
    pub smart_pattern: Option<SmartPattern>,
    /// The result of the last search (matches marked), shown in the dialog.
    pub found: Option<usize>,
    /// Last post-apply verification receipt, displayed as the green "Redaction Verified" banner.
    pub last_receipt: Option<RedactionReceipt>,
}

impl Default for SearchDraft {
    fn default() -> Self {
        Self {
            mode: SearchMode::Phrase,
            text: String::new(),
            words: String::new(),
            case_sensitive: false,
            whole_words: false,
            pattern: RedactPattern::Phone,
            smart_pattern: None,
            found: None,
            last_receipt: None,
        }
    }
}

/// The largest word list file Import list accepts.
pub(crate) const MAX_WORD_LIST_BYTES: usize = 1 << 20;

/// A box being drawn with the Redact tool: (page, start).
pub type AreaDrag = Option<(usize, Pos2)>;

fn to_user(xf: &PageXform, info: &DocInfo, page: usize, p: Pos2) -> [f64; 2] {
    let (vx, vy) = xf.screen_to_view(p);
    let u = info.pages[page].view_to_user(vx, vy);
    [u[0] as f64, u[1] as f64]
}

/// Redact tool input on a page. Presses on text are left to text selection (the selection is
/// marked when it ends, see [`after_text`]); presses elsewhere draw a box. Returns `true` when
/// the gesture is a box.
pub(crate) fn page_input(
    ui: &egui::Ui,
    resp: &egui::Response,
    xf: &PageXform,
    page: usize,
    info: &DocInfo,
    over_text: impl Fn(Pos2) -> bool,
    view: &mut DocView,
) -> bool {
    let pointer = ui.input(|i| i.pointer.hover_pos().or(i.pointer.interact_pos()));
    if let Some((dp, start)) = view.redact_drag
        && dp == page
    {
        if resp.drag_stopped() || !ui.input(|i| i.pointer.primary_down()) {
            view.redact_drag = None;
            let end = pointer.unwrap_or(start);
            let r = Rect::from_two_pos(start, end).intersect(xf.rect);
            if r.width() >= 3.0 && r.height() >= 3.0 {
                let (a, b) = (to_user(xf, info, page, r.min), to_user(xf, info, page, r.max));
                view.pending_redaction = Some((page, vec![rect_quad([a[0], a[1], b[0], b[1]])]));
            }
        }
        return true;
    }
    let Some(p) = pointer.filter(|p| xf.rect.contains(*p)) else { return false };
    if !over_text(p) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    if resp.drag_started() {
        let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(p);
        if !over_text(origin) {
            view.redact_drag = Some((page, origin));
            return true;
        }
    }
    false
}

/// A finished text selection with the Redact tool becomes a mark.
pub(crate) fn after_text(resp: &egui::Response, page: usize, info: &DocInfo, view: &mut DocView) {
    if !(resp.drag_stopped() || resp.double_clicked()) || view.redact_drag.is_some() {
        return;
    }
    if let Some((p, quads)) = view.selection_quads(info).filter(|(p, _)| *p == page) {
        view.clear_selection();
        view.pending_redaction = Some((p, quads));
    }
}

/// The box being drawn.
pub(crate) fn paint(ui: &egui::Ui, painter: &egui::Painter, page: usize, view: &DocView) {
    if let (Some((dp, start)), Some(p)) = (view.redact_drag, ui.input(|i| i.pointer.hover_pos()))
        && dp == page
    {
        let r = Rect::from_two_pos(start, p);
        painter.rect_filled(r, CornerRadius::ZERO, MARK_RED.gamma_multiply(0.12));
        painter.rect_stroke(r, CornerRadius::ZERO, Stroke::new(1.5, MARK_RED), egui::StrokeKind::Inside);
    }
}

impl PdfCraftApp {
    /// Mark every match of the search draft on every page; returns how many were marked.
    pub fn redact_search(&mut self) -> usize {
        let Some((_, id)) = self.active_ids() else { return 0 };
        let Some(doc) = self.session.get(id) else { return 0 };
        let d = self.redact_search.clone();
        let needles = match d.mode {
            SearchMode::Phrase if !d.text.trim().is_empty() => vec![d.text.clone()],
            SearchMode::Words => pdfcraft_engine::redact_word_list(&d.words),
            SearchMode::Phrase | SearchMode::Patterns => Vec::new(),
        };
        if d.mode != SearchMode::Patterns && needles.is_empty() {
            return 0;
        }
        let config = pdfcraft_render::RenderConfig { password: doc.password.as_deref().map(std::sync::Arc::from), ..Default::default() };
        let mut r = pdfcraft_render::PageRenderer::new(doc.bytes.clone(), config);
        let mut edits = Vec::new();
        let author = self.comment_prefs.author.clone();
        for (page, page_info) in doc.info.pages.iter().enumerate() {
            let out = r.render(pdfcraft_render::RenderRequest { page, kind: pdfcraft_render::RequestKind::Text, scale: 1.0, ..Default::default() });
            let Some(text) = out.text else { continue };
            let hits = match d.mode {
                SearchMode::Patterns => {
                    if let Some(sp) = d.smart_pattern {
                        text.find_with(|c| sp.find_matches(c))
                    } else {
                        text.find_with(|c| pdfcraft_engine::find_pattern(d.pattern, c))
                    }
                }
                _ => needles.iter().flat_map(|w| text.find_opts(w, d.case_sensitive, d.whole_words)).collect(),
            };
            for h in hits {
                let quads: Vec<[f64; 8]> = text.line_rects(h).into_iter().map(|r| page_info.view_rect_to_quad(r)).collect();
                if !quads.is_empty() {
                    edits.push(self.redact_prefs.mark(page, quads, &author));
                }
            }
        }
        let n = edits.len();
        if n > 0 {
            self.apply_edit(Edit::Batch { label: "Mark for redaction".into(), edits });
        }
        n
    }

    /// Apply all pending redaction marks on the active document, verify zero residual matches,
    /// store the [`RedactionReceipt`] in `self.redact_search.last_receipt`, and return it.
    pub fn apply_redactions_and_verify(&mut self) -> Option<RedactionReceipt> {
        let (_, id) = self.active_ids()?;
        let marks = self.session.get(id).map_or(0, |d| d.redaction_marks());
        if marks == 0 {
            return None;
        }
        if !self.apply_edit(Edit::ApplyRedactions { pages: None }) {
            return None;
        }
        let doc = self.session.get(id)?;
        let receipt = verify_redactions(doc, &self.redact_search, marks);
        self.redact_search.last_receipt = Some(receipt.clone());
        self.notify(receipt.detail_line());
        Some(receipt)
    }

    /// Mark the pages of the Redact pages draft.
    pub fn redact_pages(&mut self) {
        let Some((i, id)) = self.active_ids() else { return };
        let Some(doc) = self.session.get(id) else { return };
        let n = doc.info.pages.len();
        let d = self.redact_pages_draft.clone();
        let pages: Vec<usize> = if d.current { vec![self.views[i].current] } else { (d.from.max(1) - 1..d.to.min(n)).collect() };
        let author = self.comment_prefs.author.clone();
        let edits: Vec<Edit> = pages
            .iter()
            .map(|&p| {
                let c = doc.info.pages[p].crop;
                self.redact_prefs.mark(p, vec![rect_quad([c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64])], &author)
            })
            .collect();
        match <[Edit; 1]>::try_from(edits) {
            Ok([one]) => {
                self.apply_edit(one);
            }
            Err(edits) if edits.is_empty() => {}
            Err(edits) => {
                self.apply_edit(Edit::Batch { label: "Mark pages for redaction".into(), edits });
            }
        }
    }
}

/// Render the 1-click **"Smart Patterns"** quick-select chip bar (Emails, Phones/AU, Credit Cards,
/// ABN/ACN, Dates, SSN/TFN). Clicking any chip switches `d.mode` to [`SearchMode::Patterns`] and
/// selects that pattern. Returns `Some(pattern)` on click.
pub fn smart_patterns_bar(ui: &mut egui::Ui, d: &mut SearchDraft, t: &Tokens) -> Option<SmartPattern> {
    ui.label(egui::RichText::new("Smart Patterns").font(theme::semibold(12.0)).color(t.text_muted));
    ui.add_space(4.0);
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for sp in SMART_PATTERNS {
            let active = d.mode == SearchMode::Patterns && d.smart_pattern == Some(sp);
            let font = if active { theme::semibold(11.5) } else { theme::medium(11.5) };
            let label = sp.label();
            let w = widgets::text_width(ui, label, &font) + 20.0;
            let (rect, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, label));
            let press = theme::Press::track(ui, &resp);
            let (fill, stroke, text_col) = if active {
                (t.accent_soft, Stroke::new(1.5, t.accent), t.accent_text)
            } else {
                (press.fill(t.card, t.hover, t.pressed), Stroke::new(1.0, t.border), t.text)
            };
            let body = rect.translate(press.offset());
            ui.painter().rect(body, CornerRadius::same(13), fill, stroke, egui::StrokeKind::Inside);
            ui.painter().text(pos2(body.center().x, body.center().y), Align2::CENTER_CENTER, label, font, text_col);
            if theme::hand(resp).clicked() {
                d.mode = SearchMode::Patterns;
                d.smart_pattern = Some(sp);
                if let Some(ep) = sp.engine_pattern() {
                    d.pattern = ep;
                }
                picked = Some(sp);
            }
        }
    });
    picked
}

/// Redact pages ("Mark Page Range"). Returns (apply, cancel).
pub(crate) fn pages_body(ui: &mut egui::Ui, d: &mut PagesDraft, pages: usize, _t: &Tokens) -> (bool, bool) {
    ui.label(egui::RichText::new(tl!("Mark Page Range")).font(crate::theme::semibold(18.0)));
    ui.add_space(8.0);
    widgets::radio_value(ui, &mut d.current, true, tl!("Current page"));
    ui.horizontal(|ui| {
        widgets::radio_value(ui, &mut d.current, false, tl!("Pages from"));
        ui.add_enabled(!d.current, egui::DragValue::new(&mut d.from).range(1..=pages));
        ui.label(tl!("to"));
        ui.add_enabled(!d.current, egui::DragValue::new(&mut d.to).range(1..=pages));
        ui.label(crate::i18n::fmt(tl!("of {name}"), &[("name", &pages.to_string())]));
    });
    d.to = d.to.max(d.from);
    ui.add_space(12.0);
    buttons(ui, "OK", true)
}

/// Find text and redact. Returns (search, cancel, import a word list).
pub(crate) fn search_body(ui: &mut egui::Ui, d: &mut SearchDraft, t: &Tokens) -> (bool, bool, bool) {
    ui.set_width(430.0);
    ui.label(egui::RichText::new(tl!("Find text and redact")).font(crate::theme::semibold(18.0)));
    ui.add_space(6.0);

    // Show the green "Redaction Verified" receipt banner when present.
    if let Some(receipt) = d.last_receipt.clone() {
        if verification_receipt_banner(ui, &receipt, t) {
            d.last_receipt = None;
        }
        ui.add_space(8.0);
    }

    // 1-click Smart Patterns quick-select bar.
    smart_patterns_bar(ui, d, t);
    ui.add_space(6.0);
    ui.separator();
    ui.add_space(6.0);

    widgets::radio_value(ui, &mut d.mode, SearchMode::Phrase, tl!("Single word or phrase"));
    let mut enter = false;
    ui.add_enabled_ui(d.mode == SearchMode::Phrase, |ui| {
        let r = ui.add(crate::widgets::line(&mut d.text).hint_text(tl!("Text to find")).desired_width(390.0));
        enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    });
    ui.add_space(6.0);
    widgets::radio_value(ui, &mut d.mode, SearchMode::Words, tl!("Multiple words or phrases"));
    let mut import = false;
    ui.add_enabled_ui(d.mode == SearchMode::Words, |ui| {
        egui::ScrollArea::vertical().id_salt("redact-words").max_height(120.0).show(ui, |ui| {
            ui.add(egui::TextEdit::multiline(&mut d.words).hint_text(tl!("One word or phrase per line")).desired_width(390.0).desired_rows(4));
        });
        ui.horizontal(|ui| {
            import = ui.button(tl!("Import list…")).clicked();
            let n = pdfcraft_engine::redact_word_list(&d.words).len();
            ui.label(egui::RichText::new(crate::i18n::fmt(tl!("{n} word(s) or phrase(s)"), &[("n", &n.to_string())])).small().color(t.text_faint));
        });
    });
    ui.add_enabled_ui(d.mode != SearchMode::Patterns, |ui| {
        ui.add(widgets::checkbox(&mut d.whole_words, tl!("Whole words only")));
        ui.add(widgets::checkbox(&mut d.case_sensitive, tl!("Case-sensitive")));
    });
    ui.add_space(6.0);
    widgets::radio_value(ui, &mut d.mode, SearchMode::Patterns, tl!("Patterns"));
    ui.add_enabled_ui(d.mode == SearchMode::Patterns, |ui| {
        let selected_label = match d.smart_pattern {
            Some(sp) => sp.label().to_owned(),
            None => tl!(d.pattern.label()).to_owned(),
        };
        egui::ComboBox::from_id_salt("redact-pattern").selected_text(selected_label).width(240.0).show_ui(ui, |ui| {
            for p in REDACT_PATTERNS {
                if ui.selectable_value(&mut d.pattern, p, tl!(p.label())).clicked() {
                    d.smart_pattern = None;
                }
            }
        });
    });
    ui.add_space(6.0);
    ui.label(egui::RichText::new(tl!("Text in images isn't found; recognise text (OCR) first.")).small().color(t.text_faint));
    if let Some(n) = d.found {
        ui.label(
            egui::RichText::new(if n == 0 {
                tl!("No matches.").to_string()
            } else {
                crate::i18n::fmt(tl!("{n} match(es) marked for redaction."), &[("n", &n.to_string())])
            })
            .color(t.text_muted),
        );
    }
    ui.add_space(12.0);
    let (go, cancel) = buttons(ui, "Mark all", true);
    (go || enter, cancel, import)
}

/// Redaction Tool Properties. Returns (apply, cancel).
pub(crate) fn props_body(ui: &mut egui::Ui, d: &mut RedactPrefs, _t: &Tokens) -> (bool, bool) {
    ui.set_width(380.0);
    ui.label(egui::RichText::new(tl!("Redaction Tool Properties")).font(crate::theme::semibold(18.0)));
    ui.add_space(8.0);
    egui::Grid::new("redact-props").num_columns(2).spacing([12.0, 10.0]).show(ui, |ui| {
        ui.label(tl!("Redacted area fill colour:"));
        ui.horizontal(|ui| {
            let mut none = d.fill.is_none();
            if ui.add(widgets::checkbox(&mut none, tl!("No colour"))).changed() {
                d.fill = if none { None } else { Some([0.0, 0.0, 0.0]) };
            }
        });
        ui.end_row();
        ui.label("");
        if let Some(c) = crate::comments::swatch_grid(ui, d.fill) {
            d.fill = Some(c);
        }
        ui.end_row();
        ui.label("");
        ui.add(widgets::checkbox(&mut d.use_overlay, tl!("Use overlay text")));
        ui.end_row();
        let on = d.use_overlay;
        let l = ui.add_enabled(on, widgets::radio(!d.use_code, tl!("Custom text:")));
        if l.clicked() {
            d.use_code = false;
        }
        ui.add_enabled(on && !d.use_code, crate::widgets::line(&mut d.overlay).desired_width(220.0)).labelled_by(l.id);
        ui.end_row();
        if ui.add_enabled(on, widgets::radio(d.use_code, tl!("Redaction code:"))).clicked() {
            d.use_code = true;
        }
        let codes_on = on && d.use_code;
        ui.add_enabled_ui(codes_on, |ui| {
            egui::ComboBox::from_id_salt("redaction-code-set").selected_text(d.code_set.name).show_ui(ui, |ui| {
                for set in REDACTION_CODE_SETS {
                    if ui.selectable_label(d.code_set == set, set.name).clicked() && d.code_set != set {
                        d.code_set = set;
                        d.codes.clear();
                    }
                }
            });
        });
        ui.end_row();
        for row in d.code_set.codes.chunks(4) {
            ui.label("");
            ui.add_enabled_ui(codes_on, |ui| {
                ui.horizontal(|ui| {
                    for &code in row {
                        let mut picked = d.codes.contains(&code);
                        if ui.add_sized([62.0, 18.0], widgets::checkbox(&mut picked, code)).changed() {
                            d.codes.retain(|c| *c != code);
                            if picked {
                                d.codes.push(code);
                            }
                        }
                    }
                });
            });
            ui.end_row();
        }
        let look = &mut d.look;
        ui.label(tl!("Font:"));
        ui.add_enabled_ui(on, |ui| {
            egui::ComboBox::from_id_salt("overlay-font").selected_text(look.font.name()).show_ui(ui, |ui| {
                for f in pdfcraft_engine::OverlayFont::ALL {
                    ui.selectable_value(&mut look.font, f, f.name());
                }
            });
        });
        ui.end_row();
        ui.label(tl!("Font size:"));
        ui.add_enabled_ui(on, |ui| {
            ui.horizontal(|ui| {
                let mut auto = look.size <= 0.0;
                if ui.add(widgets::checkbox(&mut auto, tl!("Auto-size text to fit redaction region"))).changed() {
                    look.size = if auto { 0.0 } else { 10.0 };
                }
                if !auto {
                    ui.add(egui::DragValue::new(&mut look.size).range(2.0..=144.0).suffix(" pt"));
                }
            });
        });
        ui.end_row();
        ui.label(tl!("Font colour:"));
        ui.add_enabled_ui(on, |ui| {
            if let Some(c) = crate::comments::swatch_grid(ui, Some(look.color)) {
                look.color = c;
            }
        });
        ui.end_row();
        ui.label("");
        ui.add_enabled(on, widgets::checkbox(&mut look.repeat, tl!("Repeat overlay text")));
        ui.end_row();
        ui.label(tl!("Text alignment:"));
        ui.add_enabled_ui(on, |ui| {
            ui.horizontal(|ui| {
                for (a, label) in [(0u8, tl!("Left")), (1, tl!("Center")), (2, tl!("Right"))] {
                    widgets::radio_value(ui, &mut look.align, a, label);
                }
            });
        });
        ui.end_row();
    });
    ui.add_space(12.0);
    buttons(ui, "OK", true)
}

/// Apply redactions confirmation, optionally showing a verification receipt banner. Returns `(apply, cancel)`.
pub fn apply_body_with_receipt(ui: &mut egui::Ui, marks: usize, receipt: Option<&RedactionReceipt>, t: &Tokens) -> (bool, bool) {
    ui.set_width(420.0);
    ui.label(egui::RichText::new(tl!("Apply redactions")).font(crate::theme::semibold(18.0)));
    ui.add_space(8.0);
    if let Some(r) = receipt {
        let _ = verification_receipt_banner(ui, r, t);
        ui.add_space(8.0);
    }
    ui.label(if marks == 1 {
        tl!("You are about to apply 1 redaction mark. Text, images and drawings under the marks, and comments and form fields that overlap them, are removed permanently.").to_string()
    } else {
        crate::i18n::fmt(tl!("You are about to apply {n} redaction marks. Text, images and drawings under the marks, and comments and form fields that overlap them, are removed permanently."), &[("n", &marks.to_string())])
    });
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new(tl!("Save the document afterwards: saving rewrites the whole file so no trace of the removed content stays in it."))
            .small()
            .color(t.text_muted),
    );
    ui.add_space(12.0);
    buttons(ui, "Apply", true)
}

/// Apply redactions confirmation. Returns (apply, cancel).
pub(crate) fn apply_body(ui: &mut egui::Ui, marks: usize, t: &Tokens) -> (bool, bool) {
    apply_body_with_receipt(ui, marks, None, t)
}

fn buttons(ui: &mut egui::Ui, ok: &str, primary: bool) -> (bool, bool) {
    let (mut a, mut c) = (false, false);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        // `ok` stays English internally; only the display is translated.
        if widgets::pill_button(ui, tl!(ok), primary).clicked() {
            a = true;
        }
        if widgets::pill_button(ui, tl!("Cancel"), false).clicked() {
            c = true;
        }
    });
    (a, c)
}

/// Remove Hidden Information: each category with what was found, checked by default when
/// something was.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HiddenDraft {
    pub found: Vec<(pdfcraft_engine::Hidden, usize, bool)>,
}

impl PdfCraftApp {
    pub fn open_remove_hidden(&mut self) {
        let Some((_, id)) = self.active_ids() else { return };
        let Some(doc) = self.session.get(id) else { return };
        self.hidden_draft = HiddenDraft { found: doc.hidden_info().into_iter().map(|(h, n)| (h, n, n > 0)).collect() };
        self.dialog = Some(crate::Dialog::RemoveHidden);
    }
}

/// Returns (remove, cancel).
pub(crate) fn hidden_body(ui: &mut egui::Ui, d: &mut HiddenDraft, t: &Tokens) -> (bool, bool) {
    ui.set_width(440.0);
    ui.label(egui::RichText::new(tl!("Remove hidden information")).font(crate::theme::semibold(18.0)));
    ui.add_space(4.0);
    ui.label(egui::RichText::new(tl!("Select the items to remove from this document.")).color(t.text_muted));
    ui.add_space(8.0);
    let total: usize = d.found.iter().map(|f| f.1).sum();
    for (h, n, on) in d.found.iter_mut() {
        ui.add_enabled_ui(*n > 0, |ui| {
            ui.horizontal(|ui| {
                ui.add(widgets::checkbox(on, tl!(h.label())));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(if *n == 0 { tl!("None found").to_string() } else { n.to_string() }).color(t.text_muted));
                });
            });
        });
    }
    ui.add_space(6.0);
    ui.label(
        egui::RichText::new(tl!("Form fields are flattened: their values stay visible. Saving rewrites the whole file.")).small().color(t.text_faint),
    );
    ui.add_space(12.0);
    let any = d.found.iter().any(|f| f.2 && f.1 > 0);
    let (mut a, mut c) = (false, false);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui.add_enabled_ui(any && total > 0, |ui| widgets::pill_button(ui, tl!("Remove"), true)).inner.clicked() {
            a = true;
        }
        if widgets::pill_button(ui, tl!("Cancel"), false).clicked() {
            c = true;
        }
    });
    (a, c)
}

/// Sanitize Document confirmation. Returns (sanitize, cancel).
pub(crate) fn sanitize_body(ui: &mut egui::Ui, t: &Tokens) -> (bool, bool) {
    ui.set_width(440.0);
    ui.label(egui::RichText::new(tl!("Sanitize document")).font(crate::theme::semibold(18.0)));
    ui.add_space(8.0);
    ui.label(tl!("Sanitizing removes hidden information from the document: metadata, file attachments, comments, form fields (flattened), hidden text and layers, bookmarks, links, actions and scripts, and private application data."));
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new(tl!("Save the document afterwards; saving rewrites the whole file so nothing removed stays in it."))
            .small()
            .color(t.text_muted),
    );
    ui.add_space(12.0);
    buttons(ui, "Sanitize", true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    fn matched_strings(pattern: SmartPattern, text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        pattern.find_matches(&chars).into_iter().map(|r| chars[r].iter().collect()).collect()
    }

    #[test]
    fn smart_patterns_detect_australian_abn_acn_tfn_and_phones_with_checksums() {
        // ATO published valid ABN (51 824 753 556) vs invalid checksum (51 824 753 557),
        // ASIC published valid ACN (004 085 616) vs invalid (004 085 617).
        let text = "Vendor ABN 51 824 753 556, invalid 51 824 753 557, ACN 004 085 616, bad 004 085 617.";
        let abn_acn = matched_strings(SmartPattern::AbnAcn, text);
        assert_eq!(abn_acn, vec!["51 824 753 556", "004 085 616"]);

        // Valid ATO TFN (865 414 088) + US SSN (123-45-6789) vs invalid TFN (865 414 089).
        let id_text = "TFN 865 414 088 and invalid 865 414 089; US SSN 123-45-6789.";
        let ssn_tfn = matched_strings(SmartPattern::SsnTfn, id_text);
        assert_eq!(ssn_tfn, vec!["865 414 088", "123-45-6789"]);

        // AU phones: mobile spaced, mobile compact, +61, landline, 1300, 13-number.
        let phone_text = "Call 0412 345 678, 0498765432, +61 412 345 678, (02) 9123 4567, 1300 655 506, or 13 11 14.";
        let phones = matched_strings(SmartPattern::PhonesAu, phone_text);
        assert!(phones.iter().any(|p| p.contains("0412 345 678")), "{phones:?}");
        assert!(phones.iter().any(|p| p == "0498765432"), "{phones:?}");
        assert!(phones.iter().any(|p| p.contains("+61 412 345 678")), "{phones:?}");
        assert!(phones.iter().any(|p| p.contains("1300 655 506")), "{phones:?}");
        assert!(phones.iter().any(|p| p == "13 11 14"), "{phones:?}");

        // Emails.
        let emails = matched_strings(SmartPattern::Emails, "Send invoices to finance@acme.com.au today.");
        assert_eq!(emails, vec!["finance@acme.com.au"]);
    }

    #[test]
    fn apply_redactions_and_verify_confirms_zero_residual_matches() {
        let mut app = PdfCraftApp::new();
        app.set_option("language", "en").unwrap();
        let text = "Confidential client ABN 51 824 753 556 and email alice@example.com.";
        app.open_bytes("client.txt", None, text.as_bytes().to_vec()).unwrap();

        app.redact_search.mode = SearchMode::Patterns;
        app.redact_search.smart_pattern = Some(SmartPattern::AbnAcn);
        let marked = app.redact_search();
        assert_eq!(marked, 1, "ABN should be marked for redaction");

        let receipt = app.apply_redactions_and_verify().expect("receipt produced");
        assert_eq!(receipt.applied_count, 1);
        assert_eq!(receipt.residual_matches, 0);
        assert!(receipt.is_verified());
        assert_eq!(receipt.detail_line(), "1 redaction applied · 0 residual matches verified");
    }

    #[test]
    fn smart_pattern_chips_and_verified_banner_render_and_interact() {
        let mut draft = SearchDraft {
            last_receipt: Some(RedactionReceipt { applied_count: 3, residual_matches: 0, pattern: Some(SmartPattern::AbnAcn), query: None }),
            ..SearchDraft::default()
        };
        let mut ready = false;
        let mut h = Harness::builder().with_size(vec2(520.0, 560.0)).build_ui_state(
            move |ui, d: &mut SearchDraft| {
                if !ready {
                    ready = true;
                    ui.ctx().set_fonts(theme::font_definitions());
                    egui_extras::install_image_loaders(ui.ctx());
                    theme::apply(ui.ctx(), theme::ThemeKind::Light);
                    return;
                }
                let t = Tokens::get(ui.ctx());
                let _ = search_body(ui, d, &t);
            },
            draft.clone(),
        );
        h.run_steps(3);

        h.get_by_label("Redaction Verified");
        h.get_by_label("3 redactions applied · 0 residual matches verified");

        h.get_by_label("ABN/ACN").click();
        h.run_steps(1);
        assert_eq!(h.state().mode, SearchMode::Patterns);
        assert_eq!(h.state().smart_pattern, Some(SmartPattern::AbnAcn));

        h.get_by_label("SSN/TFN").click();
        h.run_steps(1);
        assert_eq!(h.state().smart_pattern, Some(SmartPattern::SsnTfn));

        h.get_by_label("Dismiss receipt").click();
        h.run_steps(1);
        assert!(h.state().last_receipt.is_none());
        draft.last_receipt = None;
    }
}
