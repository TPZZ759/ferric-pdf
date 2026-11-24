//! Edit ▸ Advanced Search (⇧⌘F): the search in a side panel that lists every match with its
//! context, page by page; click a result to go to it. It shares the find bar's search.

use egui::text::LayoutJob;
use egui::{Color32, FontId, TextFormat};

use crate::canvas::DocView;
use crate::theme::{self, Tokens};
use crate::widgets;

/// Glyphs of context shown on each side of a match.
const CONTEXT: usize = 36;

pub(crate) fn panel(ui: &mut egui::Ui, t: &Tokens, view: &mut DocView, pages: usize) {
    crate::widgets::begin_dialog(ui);
    let searched = view.texts.len() + view.text_failed.len();
    let Some(find) = view.find.as_mut() else { return };
    find.in_panel = true;
    let l = ui.label(egui::RichText::new(tl!("What word or phrase would you like to search for?")).color(t.text_muted));
    let r = ui
        .add(crate::widgets::line(&mut find.query).id(egui::Id::new("search-panel-input")).hint_text(tl!("Search")).desired_width(f32::INFINITY))
        .labelled_by(l.id);
    if find.focus {
        r.request_focus();
        find.focus = false;
    }
    ui.horizontal(|ui| {
        // Outlined boxes (the panel and the check-box fill are alike), as in dialogs.
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.bg_stroke = egui::Stroke::new(1.0, t.border);
        w.inactive.bg_fill = t.hover;
        let a = ui.add(widgets::checkbox(&mut find.whole_words, tl!("Whole words only"))).changed();
        let b = ui.add(widgets::checkbox(&mut find.case_sensitive, tl!("Case-sensitive"))).changed();
        if a || b {
            find.case_query.clear();
        }
    });
    if find.query != find.case_query {
        view.rerun_find();
    }
    let Some(find) = view.find.as_ref() else { return };
    ui.add_space(6.0);
    let status = if find.query.trim().is_empty() {
        String::new()
    } else if find.matches.is_empty() && searched < pages {
        crate::i18n::fmt(tl!("Searching… {s} of {p} pages"), &[("s", &searched.to_string()), ("p", &pages.to_string())])
    } else {
        let n = find.matches.len();
        let more = if searched < pages {
            crate::i18n::fmt(tl!(" (searching… {s} of {p} pages)"), &[("s", &searched.to_string()), ("p", &pages.to_string())])
        } else {
            String::new()
        };
        // English keeps its singular; Chinese has no plural.
        let count = if n == 1 { crate::i18n::fmt(tl!("1 instance"), &[]) } else { crate::i18n::fmt(tl!("{n} instances"), &[("n", &n.to_string())]) };
        format!("{count}{more}")
    };
    ui.label(egui::RichText::new(status).font(theme::semibold(12.5)));
    ui.add_space(4.0);
    let mut go = None;
    let mut last_page = None;
    for (i, (p, range)) in find.matches.iter().enumerate().take(2000) {
        if last_page != Some(*p) {
            ui.add_space(4.0);
            ui.label(egui::RichText::new(crate::i18n::fmt(tl!("Page {label}"), &[("label", &(p + 1).to_string())])).small().color(t.text_faint));
            last_page = Some(*p);
        }
        let Some(text) = view.texts.get(p) else { continue };
        let n = text.glyphs.len();
        let before = text.text_of(range.start.saturating_sub(CONTEXT)..range.start.min(n));
        let hit = text.text_of(range.start.min(n)..range.end.min(n));
        let after = text.text_of(range.end.min(n)..(range.end + CONTEXT).min(n));
        let flat = |s: String| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut job = LayoutJob::default();
        let font = FontId::new(12.5, egui::FontFamily::Proportional);
        let plain = TextFormat { font_id: font.clone(), color: t.text_muted, ..Default::default() };
        job.append(&format!("…{} ", flat(before)), 0.0, plain.clone());
        job.append(
            &flat(hit),
            0.0,
            TextFormat {
                font_id: theme::semibold(12.5),
                color: t.text,
                background: Color32::from_rgba_unmultiplied(255, 214, 0, 90),
                ..Default::default()
            },
        );
        job.append(&format!(" {}…", flat(after)), 0.0, plain);
        job.wrap.max_width = ui.available_width();
        let selected = find.current == Some(i);
        let resp = ui.add(egui::Button::selectable(selected, job).wrap()).on_hover_text(tl!("Go to this result"));
        if resp.clicked() {
            go = Some(i);
        }
    }
    if let Some(i) = go {
        view.go_to_match(i);
    }
}

/// Advanced Search panel with the 3-scope segmented selector (`This file` | `Open tabs` | `Folder`).
///
/// Keeps [`panel`] behavior 100% intact for [`crate::multi_search::SearchScope::CurrentDoc`] and
/// delegates cross-tab and recursive folder search to [`crate::multi_search`].
pub fn panel_with_scope(
    ui: &mut egui::Ui,
    t: &Tokens,
    view: &mut DocView,
    pages: usize,
    state: &mut crate::multi_search::MultiSearchState,
    open_tabs: &[crate::multi_search::OpenTabSource],
) -> Option<crate::multi_search::SearchAction> {
    use crate::multi_search::SearchScope;

    let prev_scope = state.scope;
    let changed = crate::multi_search::scope_bar(ui, t, &mut state.scope);
    if changed {
        if prev_scope == SearchScope::CurrentDoc {
            if let Some(find) = view.find.as_ref()
                && state.query.trim().is_empty()
                && !find.query.trim().is_empty()
            {
                state.query = find.query.clone();
            }
            state.focus_input = true;
        } else if state.scope == SearchScope::CurrentDoc {
            let find = view.find.get_or_insert_with(Default::default);
            if find.query.trim().is_empty() && !state.query.trim().is_empty() {
                find.query = state.query.clone();
                find.case_query.clear();
            }
            find.focus = true;
        } else {
            state.focus_input = true;
        }
    }
    ui.add_space(8.0);
    match state.scope {
        SearchScope::CurrentDoc => {
            if view.find.is_none() {
                view.open_find();
            }
            panel(ui, t, view, pages);
            None
        }
        SearchScope::AllOpenTabs => crate::multi_search::all_tabs_panel(ui, t, state, open_tabs),
        SearchScope::Folder => crate::multi_search::folder_panel(ui, t, state),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::ViewDefaults;
    use crate::multi_search::{MultiSearchState, SearchScope, snapshot_open_tabs};
    use pdfcraft_engine::Session;

    #[test]
    fn panel_and_panel_with_scope_render_cleanly_across_all_three_scopes() {
        let mut session = Session::new();
        let bytes = session.create_from_text("Memo", "Quarterly Meridian milestone achieved.").unwrap();
        let id = session.open("memo.pdf", None, bytes, None).unwrap();
        let info = session.get(id).unwrap().info.clone();
        let mut view = DocView::new(id, &info, ViewDefaults::default());
        view.open_find();
        let open_tabs = snapshot_open_tabs(&session, &[DocView::new(id, &info, ViewDefaults::default())]);

        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx, crate::theme::ThemeKind::Light);
        egui_extras::install_image_loaders(&ctx);
        let t = Tokens::for_kind(crate::theme::ThemeKind::Light);

        let mut state = MultiSearchState::default();
        for scope in SearchScope::ALL {
            state.scope = scope;
            state.query = "Meridian".into();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let _ = panel_with_scope(ui, &t, &mut view, info.pages.len(), &mut state, &open_tabs);
            });
            out.textures_delta.clear();
        }
        assert_eq!(state.tab_groups.len(), 1);
        assert_eq!(state.tab_groups[0].hits.len(), 1);
    }
}
