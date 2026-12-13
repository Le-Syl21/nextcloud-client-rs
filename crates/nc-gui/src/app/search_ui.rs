// SPDX-FileCopyrightText: 2021 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// The unified search page: the egui counterpart of upstream's QML search
// (`src/gui/search/SearchWindow.qml`, `UnifiedSearchFilterBar.qml`,
// `UnifiedSearchResultListItem.qml`, `UnifiedSearchPeoplePopup.qml`, …,
// nextcloud/desktop v35.0.5) over the models of [`crate::search`].

use std::time::Instant;

use nc_daemon::control::Request;
use nc_daemon::ui_event::{AccountSnapshot, FolderSnapshot};
use rust_i18n::t;
use serde_json::Value;

use super::{App, Page};
use crate::calls::Call;
use crate::search::{
    ActiveFilter, DEBOUNCE, DateFilter, Op, Open, PeopleError, PeopleModel, ResultType,
    SearchAccount, SearchError, SearchModel, SearchState, SelectionDirection, Status, ViewMode,
};

/// The search page of one account.
pub struct SearchPage {
    /// Tells the answers of a replaced page from those of this one.
    pub generation: u64,
    pub account: String,
    pub model: SearchModel,
    pub people: PeopleModel,
    pub term: String,
    person_term: String,
    since: String,
    until: String,
}

/// What the page asks of the application.
enum Out {
    Ops(Vec<Op>),
    People(Op),
    Open(Open),
}

fn search_account(a: &AccountSnapshot, apps: Vec<crate::search::NavApp>) -> SearchAccount {
    SearchAccount {
        id: a.id.clone(),
        url: a.url.clone(),
        dav_user: a.user.clone(),
        display_name: String::new(),
        apps,
    }
}

fn error_text(e: SearchError) -> String {
    match e {
        SearchError::Offline => t!("search_offline"),
        SearchError::ProvidersFailed => t!("search_providers_failed"),
        SearchError::NoProviders => t!("search_no_providers"),
        SearchError::AllFailed => t!("search_all_failed"),
    }
    .into_owned()
}

fn date_label(d: DateFilter) -> String {
    match d {
        DateFilter::Today => t!("search_today").into_owned(),
        DateFilter::Last7Days => t!("search_last_7_days").into_owned(),
        DateFilter::Last30Days => t!("search_last_30_days").into_owned(),
        DateFilter::ThisYear => t!("search_this_year").into_owned(),
        DateFilter::LastYear => t!("search_last_year").into_owned(),
        DateFilter::Custom(a, b) => format!("{a} – {b}"),
    }
}

fn status_text(s: &Status) -> String {
    match s {
        Status::None => String::new(),
        Status::Searching => t!("search_searching").into_owned(),
        Status::Cleared => t!("search_cleared").into_owned(),
        Status::ResultsIn(n, p) => t!("search_results_in", count = n, provider = p).into_owned(),
        Status::NoMatching => t!("search_no_matching").into_owned(),
        Status::ResultsPartial(n) => t!("search_results_partial", count = n).into_owned(),
        Status::Results(n) => t!("search_results", count = n).into_owned(),
    }
}

impl App {
    /// Creates the page of `account`, or replaces the page of another one.
    fn ensure_search(&mut self, account: &AccountSnapshot) {
        if self
            .search
            .as_ref()
            .is_some_and(|s| s.account == account.id)
        {
            return;
        }
        let generation = self.search.as_ref().map_or(1, |s| s.generation + 1);
        let apps = self
            .activities
            .nav_apps
            .get(&account.id)
            .cloned()
            .unwrap_or_default();
        let sa = search_account(account, apps);
        let (model, ops) = SearchModel::new(Some(sa.clone()), account.connected);
        let mut people = PeopleModel::new(DEBOUNCE);
        people.set_account(Some(sa), account.connected, Instant::now());
        self.search = Some(SearchPage {
            generation,
            account: account.id.clone(),
            model,
            people,
            term: String::new(),
            person_term: String::new(),
            since: String::new(),
            until: String::new(),
        });
        self.send_search_ops(ops);
    }

    fn send_search_ops(&mut self, ops: Vec<Op>) {
        let Some(p) = &self.search else {
            return;
        };
        let (generation, account) = (p.generation, p.account.clone());
        for op in ops {
            self.call(
                Call::Search(generation, op.id),
                Request::Ocs {
                    account: account.clone(),
                    method: "GET".to_owned(),
                    path: op.path,
                    body: None,
                },
            );
        }
    }

    fn send_people_op(&mut self, op: Op) {
        let Some(p) = &self.search else {
            return;
        };
        let (generation, account) = (p.generation, p.account.clone());
        self.call(
            Call::SearchPeople(generation, op.id),
            Request::Ocs {
                account,
                method: "GET".to_owned(),
                path: op.path,
                body: None,
            },
        );
    }

    /// The answers of the search page's requests.
    pub(super) fn search_answer(&mut self, call: Call, v: &Value) {
        let Some(p) = &mut self.search else {
            return;
        };
        let now = Instant::now();
        let ops = match call {
            Call::Search(g, id) if g == p.generation => p.model.on_reply(id, v, now),
            Call::SearchPeople(g, id) if g == p.generation => {
                p.people.on_reply(id, v);
                Vec::new()
            }
            _ => Vec::new(),
        };
        self.send_search_ops(ops);
    }

    /// Follows the account (connection, navigation apps) and fires the
    /// timers that are due.
    fn search_tick(&mut self, ctx: &egui::Context, account: &AccountSnapshot) {
        let apps = self.activities.nav_apps.get(&account.id).cloned();
        let Some(p) = &mut self.search else {
            return;
        };
        let now = Instant::now();
        if let Some(apps) = apps
            && p.model.account().is_some_and(|a| a.apps != apps)
        {
            p.model.set_apps(apps);
        }
        let mut ops = p.model.set_connected(account.connected);
        p.people.set_connected(account.connected, now);
        ops.extend(p.model.tick(now));
        let people = p.people.tick(now);
        for deadline in [p.model.next_deadline(), p.people.next_deadline()]
            .into_iter()
            .flatten()
        {
            ctx.request_repaint_after(deadline.saturating_duration_since(now));
        }
        self.send_search_ops(ops);
        if let Some(op) = people {
            self.send_people_op(op);
        }
    }

    pub(super) fn search_page(&mut self, ui: &mut egui::Ui) {
        ui.heading(t!("page_search"));
        let accounts = self.model.snapshot.accounts.clone();
        let Some(first) = accounts.first() else {
            ui.label(t!("search_no_account"));
            return;
        };
        let mut chosen = self
            .search
            .as_ref()
            .and_then(|s| accounts.iter().find(|a| a.id == s.account))
            .unwrap_or(first)
            .clone();
        if accounts.len() > 1 {
            ui.horizontal(|ui| {
                let l = ui.label(t!("search_account"));
                egui::ComboBox::from_id_salt("search_account")
                    .selected_text(&chosen.display_name)
                    .show_ui(ui, |ui| {
                        for a in &accounts {
                            if ui
                                .selectable_label(a.id == chosen.id, &a.display_name)
                                .clicked()
                            {
                                chosen = a.clone();
                            }
                        }
                    })
                    .response
                    .labelled_by(l.id);
            });
        }
        self.ensure_search(&chosen);
        let ctx = ui.ctx().clone();
        self.search_tick(&ctx, &chosen);
        let folders = self.model.snapshot.folders.clone();
        let Some(p) = &mut self.search else {
            return;
        };
        let outs = search_page_ui(p, ui, &folders);
        for out in outs {
            match out {
                Out::Ops(ops) => self.send_search_ops(ops),
                Out::People(op) => self.send_people_op(op),
                Out::Open(Open::Local(path)) => Self::open_path(&path.to_string_lossy()),
                Out::Open(Open::Url(url)) => Self::open_url(&url),
            }
        }
    }

    /// Shows the search page (tests and the tray).
    pub fn open_search(&mut self) {
        self.page = Page::Search;
    }
}

fn search_page_ui(p: &mut SearchPage, ui: &mut egui::Ui, folders: &[FolderSnapshot]) -> Vec<Out> {
    let now = Instant::now();
    let mut outs = Vec::new();
    let l = ui.label(t!("search_terms"));
    let response = ui
        .add_enabled(
            p.model.can_edit_search(),
            egui::TextEdit::singleline(&mut p.term)
                .hint_text(t!("search_hint"))
                .desired_width(f32::INFINITY),
        )
        .labelled_by(l.id);
    if response.changed() {
        p.model.set_search_term(&p.term, now);
    }
    if response.has_focus() {
        let (down, up) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
            )
        });
        if down {
            p.model.move_selection(SelectionDirection::Next);
        }
        if up {
            p.model.move_selection(SelectionDirection::Previous);
        }
    }
    if response.lost_focus()
        && ui.input(|i| i.key_pressed(egui::Key::Enter))
        && let Some(open) = p.model.activate_selected(folders)
    {
        outs.push(Out::Open(open));
    }
    if p.model.providers_ready() {
        filter_bar(p, ui, now, &mut outs);
    }
    ui.separator();
    if let Some(e) = p.model.error()
        && p.model.search_state() != SearchState::SearchError
    {
        ui.colored_label(ui.visuals().error_fg_color, error_text(e));
    }
    if p.model.has_partial_failure() {
        ui.horizontal(|ui| {
            ui.colored_label(ui.visuals().warn_fg_color, t!("search_partial_failure"));
            if ui.button(t!("search_retry")).clicked() {
                outs.push(Out::Ops(p.model.retry_failed_providers()));
            }
        });
    }
    match p.model.search_state() {
        SearchState::None | SearchState::Placeholder => {
            ui.weak(t!("search_placeholder"));
        }
        SearchState::Skeleton => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak(t!("search_searching"));
            });
        }
        SearchState::NothingFound => {
            ui.label(t!("search_nothing_found", term = p.model.search_term()));
        }
        SearchState::SearchError => {
            if let Some(e) = p.model.error() {
                ui.colored_label(ui.visuals().error_fg_color, error_text(e));
            }
            if ui.button(t!("search_retry")).clicked() {
                outs.push(Out::Ops(p.model.retry(now)));
            }
        }
        SearchState::Results => results(p, ui, folders, &mut outs),
    }
    let status = status_text(p.model.accessibility_status());
    if !status.is_empty() && p.model.search_state() == SearchState::Results {
        ui.add_space(4.0);
        ui.weak(status);
    }
    outs
}

fn filter_bar(p: &mut SearchPage, ui: &mut egui::Ui, now: Instant, outs: &mut Vec<Out>) {
    ui.horizontal_wrapped(|ui| {
        ui.menu_button(t!("search_types"), |ui| {
            if ui.button(t!("search_all_types")).clicked() {
                p.model.clear_type_filters(now);
            }
            for prov in p.model.providers() {
                if prov.external && !p.model.external_providers_enabled() {
                    continue;
                }
                let mut on = prov.selected;
                if ui.checkbox(&mut on, &prov.name).changed() {
                    p.model.toggle_provider_filter(&prov.id, now);
                }
            }
        });
        if p.model.date_filter_available() {
            ui.menu_button(t!("search_date"), |ui| {
                for (preset, label) in [
                    ("today", t!("search_today")),
                    ("7days", t!("search_last_7_days")),
                    ("30days", t!("search_last_30_days")),
                    ("thisyear", t!("search_this_year")),
                    ("lastyear", t!("search_last_year")),
                ] {
                    if ui.button(label).clicked() {
                        let today = jiff::ZonedDateTime::now().date();
                        p.model.set_date_preset(preset, today, now);
                        ui.close();
                    }
                }
                ui.separator();
                let l = ui.label(t!("search_from"));
                ui.add(egui::TextEdit::singleline(&mut p.since).hint_text("2026-01-31"))
                    .labelled_by(l.id);
                let l = ui.label(t!("search_to"));
                ui.add(egui::TextEdit::singleline(&mut p.until).hint_text("2026-12-31"))
                    .labelled_by(l.id);
                if ui.button(t!("search_apply")).clicked()
                    && p.model
                        .set_custom_date_range(p.since.trim(), p.until.trim(), now)
                {
                    ui.close();
                }
            });
        }
        if p.model.people_filter_available() {
            ui.menu_button(t!("search_person"), |ui| {
                let l = ui.label(t!("search_person"));
                let r = ui
                    .add(
                        egui::TextEdit::singleline(&mut p.person_term)
                            .hint_text(t!("search_person_hint")),
                    )
                    .labelled_by(l.id);
                if r.changed() {
                    p.people.set_search_term(&p.person_term, now);
                }
                if p.people.busy() {
                    ui.spinner();
                }
                match p.people.error() {
                    Some(PeopleError::Unavailable) => {
                        ui.weak(t!("search_people_unavailable"));
                    }
                    Some(PeopleError::LoadFailed) => {
                        ui.weak(t!("search_people_failed"));
                        if ui.button(t!("search_retry")).clicked()
                            && let Some(op) = p.people.retry()
                        {
                            outs.push(Out::People(op));
                        }
                    }
                    None => {}
                }
                for person in p.people.people().to_vec() {
                    if ui
                        .button(&person.display_name)
                        .on_hover_text(&person.id)
                        .clicked()
                    {
                        p.model
                            .set_person_filter(&person.id, &person.display_name, now);
                        ui.close();
                    }
                }
            });
        }
        if p.model.has_external_providers() {
            let mut on = p.model.external_providers_enabled();
            if ui
                .checkbox(&mut on, t!("search_connected_services"))
                .changed()
            {
                p.model.set_external_providers_enabled(on, now);
            }
        }
    });
    let filters = p.model.active_filters();
    if !filters.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for f in filters {
                let (kind, id, label) = match f {
                    ActiveFilter::Provider { id, label } => ("provider", id, label),
                    ActiveFilter::Date(d) => ("date", "date".to_owned(), date_label(d)),
                    ActiveFilter::Person { id, label } => ("person", id, label),
                };
                if ui
                    .button(format!("{label} ×"))
                    .on_hover_text(t!("search_remove_filter"))
                    .clicked()
                {
                    p.model.remove_filter(kind, &id, now);
                }
            }
        });
    }
}

fn results(p: &mut SearchPage, ui: &mut egui::Ui, folders: &[FolderSnapshot], outs: &mut Vec<Out>) {
    if p.model.view_mode() == ViewMode::ProviderDetail {
        ui.horizontal(|ui| {
            if ui.button(t!("search_back")).clicked() {
                p.model.close_provider_detail();
            }
            ui.strong(p.model.detail_provider_name());
        });
    }
    let rows = p.model.results().to_vec();
    for (i, r) in rows.iter().enumerate() {
        match r.kind {
            ResultType::ProviderHeader => {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.strong(&r.title);
                    if r.has_overflow && ui.small_button(t!("search_show_more")).clicked() {
                        p.model.open_provider_detail(&r.provider_id);
                    }
                });
            }
            ResultType::PartialMatchesHeader => {
                ui.add_space(6.0);
                ui.strong(t!("search_partial_matches"));
            }
            ResultType::Default => {
                let resp = ui
                    .selectable_label(r.selected, &r.title)
                    .on_hover_text(&r.resource_url);
                if !r.subline.is_empty() {
                    ui.small(&r.subline);
                }
                if resp.clicked() {
                    p.model.select_row(i);
                    if let Some(open) =
                        p.model
                            .result_clicked(&r.provider_id, &r.resource_url, folders)
                    {
                        outs.push(Out::Open(open));
                    }
                }
            }
            ResultType::FetchMoreTrigger | ResultType::RetryFetchMoreTrigger => {
                ui.horizontal(|ui| {
                    if r.loading {
                        ui.spinner();
                    } else {
                        let text = if r.kind == ResultType::FetchMoreTrigger {
                            t!("search_load_more")
                        } else {
                            t!("search_retry")
                        };
                        if ui.button(text).clicked() {
                            outs.push(Out::Ops(p.model.load_more(&r.provider_id)));
                        }
                    }
                });
            }
        }
    }
}
