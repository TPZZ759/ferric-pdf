//! Edit text ▸ Find and replace (Ctrl+H): a floating panel over the document with the two
//! fields, the options, Find next / Replace / Replace all, the count, and a list of what could
//! not be replaced. The matches come from the engine (`Document::find_text`: the text Edit text
//! sees, across line breaks of a paragraph), so they are exactly what Replace edits; they are
//! outlined on the page (the current one stronger) and the page scrolls to it. Replace and
//! Replace all queue one `Edit::FindReplace` (one undo step) through the view's pending edit.

use egui::{Align2, Color32, CornerRadius, Rect, Stroke, vec2};
use pdfcraft_engine::{Document, Edit, FindOptions, Occurrence, ReplaceFailure};
use pdfcraft_render::DocInfo;

use crate::canvas::{DocView, PageXform};
use crate::theme::{self, Tokens};
use crate::{icons, widgets};

/// Up to this many pages the matches follow the typing; longer documents search when asked
/// (Enter, Find next, an option) so typing never waits for the whole file.
const LIVE_PAGES: usize = 40;

/// A replace this panel queued and is waiting to see applied.
#[derive(Clone, Debug)]
struct Pending {
    generation: u64,
    frames: u8,
}

fn danger(t: &Tokens) -> Color32 {
    if t.dark() { Color32::from_rgb(0xFF, 0x8A, 0x80) } else { Color32::from_rgb(0xB3, 0x26, 0x1E) }
}

/// The state of the panel for one document view.
#[derive(Default)]
pub struct ReplaceUi {
    pub find: String,
    pub with: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// Matches across line breaks are off only when this is set.
    pub within_lines: bool,
    pub this_page: bool,
    pub focus: bool,
    pub matches: Vec<Occurrence>,
    pub current: Option<usize>,
    /// The search `matches` came from, and the document state it saw.
    searched: Option<(String, [bool; 5], usize, u64)>,
    /// The query could not be searched (an invalid regular expression).
    pub error: Option<String>,
    pub status: Option<String>,
    pub failed: Vec<ReplaceFailure>,
    pub warnings: Vec<String>,
    pending: Option<Pending>,
    /// Match → its boxes from the page's text layer (view space, exact glyph positions), once that
    /// page's text has been read; the engine's own boxes are the fallback.
    refined: std::collections::HashMap<usize, Vec<[f32; 4]>>,
    /// Scroll to the current match on the next frame.
    reveal: bool,
    /// Find next has been used since the query last changed.
    stepped: bool,
}

impl ReplaceUi {
    pub fn open() -> Self {
        Self { focus: true, ..Default::default() }
    }

    fn options(&self) -> FindOptions {
        FindOptions { case_sensitive: self.case_sensitive, whole_word: self.whole_word, regex: self.regex, across_lines: !self.within_lines }
    }

    fn key(&self, page: usize, generation: u64) -> (String, [bool; 5], usize, u64) {
        let flags = [self.case_sensitive, self.whole_word, self.regex, self.within_lines, self.this_page];
        (self.find.clone(), flags, if self.this_page { page } else { 0 }, generation)
    }

    /// Search again if the query, an option, the page or the document changed (`force`: always).
    fn refresh(&mut self, doc: &Document, page: usize, pages: usize, force: bool) {
        let key = self.key(page, doc.edit_generation());
        if self.searched.as_ref() == Some(&key) && !force {
            return;
        }
        let live = pages <= LIVE_PAGES;
        let inputs_changed = self.searched.as_ref().is_none_or(|k| k.0 != key.0 || k.1 != key.1 || k.2 != key.2);
        if !force && !live && inputs_changed {
            // A long document: the old matches no longer fit the query; wait for Enter or a button.
            if self.searched.take().is_some() {
                self.matches.clear();
                self.current = None;
            }
            return;
        }
        let was = self.current.and_then(|c| self.matches.get(c)).map(|m| (m.page, m.index));
        if self.searched.as_ref().is_none_or(|k| k.0 != key.0 || k.1 != key.1) {
            self.stepped = false;
        }
        self.matches.clear();
        self.refined.clear();
        self.current = None;
        self.error = None;
        if self.find.is_empty() {
            self.searched = Some(key);
            return;
        }
        let only_page = [page];
        let scope = self.this_page.then_some(&only_page[..]);
        match doc.find_text(scope, &self.find, &self.options()) {
            Ok(found) => self.matches = found.occurrences,
            Err(e) => self.error = Some(e),
        }
        // Stay on the same occurrence when the search was only refreshed; otherwise start at the
        // first one at or after the page being viewed.
        self.current = was
            .and_then(|w| self.matches.iter().position(|m| (m.page, m.index) == w))
            .or_else(|| self.matches.iter().position(|m| m.page >= page))
            .or(if self.matches.is_empty() { None } else { Some(0) });
        self.searched = Some(key);
    }

    /// Take exact boxes for the matches from the text layers that are loaded: a plain search of the
    /// layer finds the same words, each is paired with the occurrence it sits in.
    fn refine(&mut self, view_texts: &std::collections::HashMap<usize, std::sync::Arc<pdfcraft_render::PageText>>, doc: &Document) {
        if self.regex || self.find.is_empty() {
            return;
        }
        let mut pages: Vec<usize> = self.matches.iter().map(|m| m.page).collect();
        pages.dedup();
        for page in pages {
            let Some(text) = view_texts.get(&page) else { continue };
            let Some(info) = doc.info.pages.get(page) else { continue };
            if self.matches.iter().enumerate().all(|(k, m)| m.page != page || self.refined.contains_key(&k)) {
                continue;
            }
            let found: Vec<Vec<[f32; 4]>> =
                text.find_opts(&self.find, self.case_sensitive, self.whole_word).into_iter().map(|r| text.line_rects(r)).collect();
            for (k, m) in self.matches.iter().enumerate().filter(|(_, m)| m.page == page) {
                // The occurrence's centre in view space, and the word of the layer around it.
                let [x0, y0, x1, y1] = m.rect.map(|v| v as f32);
                let (a, b) = (info.user_to_view(x0, y0), info.user_to_view(x1, y1));
                let (cx, cy) = ((a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0);
                let hit =
                    found.iter().find(|rects| rects.iter().any(|r| cx >= r[0] - 1.0 && cx <= r[2] + 1.0 && cy >= r[1] - 1.0 && cy <= r[3] + 1.0));
                self.refined.insert(k, hit.cloned().unwrap_or_default());
            }
        }
    }

    fn step(&mut self, forward: bool) {
        let n = self.matches.len();
        if n == 0 {
            return;
        }
        let c = self.current.unwrap_or(if forward { n - 1 } else { 0 });
        self.current = Some(if forward { (c + 1) % n } else { (c + n - 1) % n });
        self.reveal = true;
    }
}

/// Open the panel (or focus it), closing the find bar it replaces.
pub(crate) fn open(view: &mut DocView) {
    view.find = None;
    match view.replace.as_mut() {
        Some(r) => r.focus = true,
        None => view.replace = Some(ReplaceUi::open()),
    }
}

/// The matches on `page`, outlined on the canvas (the current match stronger).
pub(crate) fn paint_matches(painter: &egui::Painter, view: &DocView, xf: &PageXform, info: &DocInfo, page: usize) {
    let Some(r) = view.replace.as_ref() else { return };
    for (k, m) in r.matches.iter().enumerate() {
        if m.page != page {
            continue;
        }
        let current = r.current == Some(k);
        let fill = if current { Color32::from_rgba_unmultiplied(255, 140, 0, 110) } else { Color32::from_rgba_unmultiplied(255, 214, 0, 90) };
        if let Some(exact) = r.refined.get(&k).filter(|v| !v.is_empty()) {
            for g in exact {
                painter.rect_filled(xf.view_rect(*g).expand(1.0), CornerRadius::same(2), fill);
            }
            continue;
        }
        for rect in m.rects.iter().chain(m.rects.is_empty().then_some(&m.rect)) {
            let user = [rect[0] as f32, rect[1] as f32, rect[2] as f32, rect[3] as f32];
            if user.iter().all(|v| v.is_finite()) {
                painter.rect_filled(xf.user_rect(info, page, user).expand(1.0), CornerRadius::same(2), fill);
            }
        }
    }
}

/// The panel. Returns nothing; a Replace queues `view.pending_edit`.
pub(crate) fn panel(ctx: &egui::Context, view: &mut DocView, doc: &Document, area: Rect, t: &Tokens, can_modify: bool) {
    let Some(mut r) = view.replace.take() else { return };
    let pages = doc.info.pages.len();
    let page = view.current.min(pages.saturating_sub(1));
    // A replace this panel queued has been applied (or refused): read what it did.
    let mut force = false;
    if let Some(p) = r.pending.clone() {
        if doc.edit_generation() != p.generation {
            r.pending = None;
            force = true;
            match doc.find_replace_report.as_ref() {
                Some(rep) => {
                    r.failed = rep.failed.clone();
                    r.warnings = rep.warnings.clone();
                    r.status = Some(if rep.failed.is_empty() {
                        crate::i18n::fmt(tl!("Replaced {n}"), &[("n", &rep.replaced.to_string())])
                    } else {
                        crate::i18n::fmt(
                            tl!("Replaced {n}, could not replace {failed}"),
                            &[("n", &rep.replaced.to_string()), ("failed", &rep.failed.len().to_string())],
                        )
                    });
                }
                None => r.status = None,
            }
        } else if p.frames > 2 {
            // Refused (the notice says why).
            r.pending = None;
        } else {
            r.pending = Some(Pending { frames: p.frames + 1, ..p });
        }
    }
    r.refresh(doc, page, pages, force);
    r.refine(&view.texts, doc);

    let mut close = false;
    let mut step: Option<bool> = None;
    let mut replace_one = false;
    let mut replace_all = false;
    let mut search_now = false;
    egui::Area::new(egui::Id::new("replace-panel"))
        .order(egui::Order::Middle)
        .pivot(Align2::RIGHT_TOP)
        .fixed_pos(area.right_top() + vec2(-18.0, 12.0))
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(t.card)
                .stroke(Stroke::new(1.0, t.border))
                .corner_radius(CornerRadius::same(10))
                .shadow(egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(if t.dark() { 90 } else { 30 }) })
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(360.0);
                    widgets::begin_dialog(ui);
                    ui.horizontal(|ui| {
                        ui.add(icons::image("replace", 16.0, t.text_muted));
                        ui.label(egui::RichText::new(tl!("Find and replace")).font(theme::semibold(13.5)));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icons::button(ui, "x", 26.0, false, tl!("Close (Esc)")).clicked() {
                                close = true;
                            }
                        });
                    });
                    ui.add_space(4.0);
                    let find_id = egui::Id::new("replace-find-input");
                    let f = ui.add(widgets::line(&mut r.find).id(find_id).hint_text(tl!("Find text")).desired_width(f32::INFINITY));
                    f.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, tl!("Find text")));
                    if r.focus {
                        f.request_focus();
                        r.focus = false;
                    }
                    if f.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        step = Some(!ui.input(|i| i.modifiers.shift));
                        search_now = true;
                        f.request_focus();
                    }
                    if f.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close = true;
                    }
                    ui.add_space(4.0);
                    let w = ui.add(
                        widgets::line(&mut r.with)
                            .id(egui::Id::new("replace-with-input"))
                            .hint_text(tl!("Replace with"))
                            .desired_width(f32::INFINITY),
                    );
                    w.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, tl!("Replace with")));
                    if w.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        replace_one = true;
                    }
                    ui.add_space(4.0);
                    let mut changed = false;
                    ui.horizontal(|ui| {
                        changed |= ui.add(widgets::checkbox(&mut r.case_sensitive, tl!("Case-sensitive"))).changed();
                        ui.add_space(8.0);
                        changed |= ui.add(widgets::checkbox(&mut r.whole_word, tl!("Whole words only"))).changed();
                    });
                    ui.horizontal(|ui| {
                        changed |= ui.add(widgets::checkbox(&mut r.regex, tl!("Regular expression"))).changed();
                        ui.add_space(8.0);
                        let mut across = !r.within_lines;
                        if ui.add(widgets::checkbox(&mut across, tl!("Across line breaks"))).changed() {
                            r.within_lines = !across;
                            changed = true;
                        }
                    });
                    changed |= ui.add(widgets::checkbox(&mut r.this_page, tl!("This page only"))).changed();
                    if changed {
                        search_now = true;
                    }
                    ui.add_space(2.0);
                    // The count, or why there is none.
                    let n = r.matches.len();
                    let line = if let Some(e) = &r.error {
                        (e.clone(), danger(t))
                    } else if r.find.is_empty() {
                        (r.status.clone().unwrap_or_default(), t.text_muted)
                    } else if n == 0 {
                        (r.status.clone().unwrap_or_else(|| tl!("No matches").to_string()), t.text_muted)
                    } else {
                        let at = r.current.map_or(0, |c| c + 1);
                        let base = crate::i18n::fmt(tl!("Match {c} of {n}"), &[("c", &at.to_string()), ("n", &n.to_string())]);
                        (base, t.text_muted)
                    };
                    ui.label(egui::RichText::new(line.0).font(theme::regular(12.0)).color(line.1));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if icons::button(ui, "chevron-up", 26.0, false, tl!("Previous match")).clicked() {
                            step = Some(false);
                        }
                        if icons::button(ui, "chevron-down", 26.0, false, tl!("Next match")).clicked() {
                            step = Some(true);
                        }
                        if widgets::pill_button(ui, tl!("Find next"), false).clicked() {
                            step = Some(true);
                            search_now = true;
                        }
                        let ok = can_modify && n > 0 && r.error.is_none();
                        ui.add_enabled_ui(ok, |ui| {
                            if widgets::pill_button(ui, tl!("Replace"), false).clicked() {
                                replace_one = true;
                            }
                            if widgets::pill_button(ui, tl!("Replace all"), true).clicked() {
                                replace_all = true;
                            }
                        });
                    });
                    for w in &r.warnings {
                        ui.add_space(2.0);
                        ui.label(egui::RichText::new(w).font(theme::regular(11.5)).color(t.text_muted));
                    }
                    if !r.failed.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(crate::i18n::fmt(tl!("Could not replace {n}:"), &[("n", &r.failed.len().to_string())]))
                                .font(theme::semibold(12.0))
                                .color(danger(t)),
                        );
                        egui::ScrollArea::vertical().max_height(110.0).id_salt("replace-failed").show(ui, |ui| {
                            for f in r.failed.iter().take(200) {
                                let page_label = crate::i18n::fmt(tl!("Page {label}"), &[("label", &(f.page + 1).to_string())]);
                                ui.label(
                                    egui::RichText::new(format!("{page_label}: {} — {}", f.context, f.reason))
                                        .font(theme::regular(11.5))
                                        .color(t.text_muted),
                                );
                            }
                        });
                    }
                });
        });

    if close {
        return;
    }
    if search_now {
        r.status = None;
        r.failed.clear();
        r.warnings.clear();
        r.refresh(doc, page, pages, true);
    }
    if let Some(forward) = step {
        // The first Find next after the query changed goes to the match the search found (the
        // first in view), not past it.
        if r.stepped {
            r.step(forward);
        } else {
            r.stepped = true;
            r.reveal = true;
        }
    }
    let with = r.with.clone();
    let queue = |r: &mut ReplaceUi, view: &mut DocView, only: bool| {
        let current = r.current.and_then(|c| r.matches.get(c)).map(|m| (m.page, m.index));
        let scope = if r.this_page { Some(vec![page]) } else { None };
        view.pending_edit = Some(Edit::FindReplace {
            pages: if only { None } else { scope },
            query: r.find.clone(),
            replacement: with.clone(),
            options: r.options(),
            only: if only { current } else { None },
        });
        r.pending = Some(Pending { generation: doc.edit_generation(), frames: 0 });
        r.status = None;
        r.failed.clear();
        r.warnings.clear();
    };
    if replace_one && can_modify && r.current.is_some() && r.error.is_none() {
        // The next occurrence takes the replaced one's place in the list; when the replacement
        // itself contains the query, step past it so Replace keeps moving.
        r.stepped = true;
        let skip = !r.regex && !with.is_empty() && with.to_lowercase().contains(&r.find.to_lowercase());
        queue(&mut r, view, true);
        if skip && let Some(c) = r.current {
            r.current = Some(c + 1);
        }
    } else if replace_all && can_modify && !r.matches.is_empty() && r.error.is_none() {
        r.stepped = true;
        queue(&mut r, view, false);
    }
    // Keep the current match in view.
    let moved = r.reveal || r.current != view.replace_seen;
    if moved && let Some(m) = r.current.and_then(|c| r.matches.get(c)) {
        r.reveal = false;
        view.replace_seen = r.current;
        if let Some(info) = doc.info.pages.get(m.page) {
            let top = info.user_to_view(m.rect[0] as f32, m.rect[3] as f32)[1].min(info.user_to_view(m.rect[0] as f32, m.rect[1] as f32)[1]);
            let height = info.height;
            let frac = if height > 0.0 { ((top - 60.0) / height).clamp(0.0, 1.0) } else { 0.0 };
            view.goto = Some((m.page, frac));
            view.current = m.page;
        }
    }
    view.replace = Some(r);
}
