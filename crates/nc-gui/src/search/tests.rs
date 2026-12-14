// SPDX-FileCopyrightText: 2021 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! test/testunifiedsearchlistmodel.cpp and testunifiedsearchpeoplemodel.cpp,
//! against the same fake server (`FakeSearchResultsStorage`), with a
//! virtual clock in place of the timers.

use std::collections::BTreeMap;

use percent_encoding::percent_decode_str;
use serde_json::{Value, json};

use super::*;

/// `fakeProvidersInitInfo`: id, name, order, results.
const FAKE_PROVIDERS: &[(&str, &str, i64, usize)] = &[
    ("settings_apps", "Apps", -50, 10),
    ("talk-message", "Messages", -2, 17),
    ("files", "Files", 5, 3),
    ("deck", "Deck", 10, 5),
    ("comments", "Comments", 10, 2),
    ("mail", "Mails", 10, 15),
    ("calendar", "Events", 30, 11),
];
const PAGE_SIZE: usize = 5;

fn ok(data: Value) -> Value {
    json!({"ok": true, "http_status": 200, "ocs_status": 200,
        "data": {"ocs": {"meta": {"status": "ok", "statuscode": 200, "message": "OK"}, "data": data}}})
}

fn failure(code: i64, message: &str) -> Value {
    json!({"ok": false, "http_status": code, "ocs_status": code, "message": message,
        "data": {"ocs": {"meta": {"status": "failure", "statuscode": code, "message": message}, "data": []}}})
}

/// `FakeSearchResultsStorage`.
struct Storage {
    providers_response: Value,
    results: BTreeMap<String, (String, bool, usize)>,
}

impl Storage {
    fn new() -> Self {
        let mut s = Self {
            providers_response: Value::Null,
            results: BTreeMap::new(),
        };
        s.init_providers_response("", "", "");
        for (id, name, _, n) in FAKE_PROVIDERS {
            s.results
                .insert(id.to_string(), (name.to_string(), *n > PAGE_SIZE, *n));
        }
        s
    }

    fn init_providers_response(&mut self, excluded: &str, without_person: &str, external: &str) {
        let list: Vec<Value> = FAKE_PROVIDERS
            .iter()
            .filter(|(id, ..)| *id != excluded)
            .map(|(id, name, order, _)| {
                let mut filters = json!({"term": {}, "since": {}, "until": {}, "person": {}});
                if *id == without_person {
                    filters.as_object_mut().unwrap().remove("person");
                }
                json!({"id": id, "appId": id, "name": name, "order": order,
                    "filters": filters, "isExternalProvider": *id == external})
            })
            .collect();
        self.providers_response = ok(Value::Array(list));
    }

    fn entry(name: &str) -> Value {
        json!({
            "thumbnailUrl": "http://example.de/avatar/john/64",
            "title": format!("John Doe in {name}"),
            "subline": format!("We a discussion about {name} already. But, let's have a follow up tomorrow afternoon."),
            "resourceUrl": "http://example.de/call/abcde12345#message_12345",
            "icon": "icon-talk",
            "rounded": true
        })
    }

    /// `resultsForProvider`: an empty page once fewer than a page is left.
    fn results_for_provider(&self, id: &str, cursor: usize) -> Vec<Value> {
        let Some((name, _, n)) = self.results.get(id) else {
            return Vec::new();
        };
        if cursor > *n {
            return Vec::new();
        }
        let end = if cursor + PAGE_SIZE > *n {
            0
        } else {
            cursor + PAGE_SIZE
        };
        (cursor..end).map(|_| Self::entry(name)).collect()
    }

    fn query_provider(&self, id: &str, term: &str, cursor: usize) -> Value {
        let Some((name, paginated, _)) = self.results.get(id) else {
            return failure(404, "Invalid query");
        };
        match term {
            "[HTTP500]" => failure(500, "Internal Server Error."),
            "[empty]" => {
                ok(json!({"name": name, "isPaginated": false, "cursor": 0, "entries": []}))
            }
            "[app-icons]" => {
                let entries: Vec<Value> = if id == "settings_apps" {
                    ["Dashboard", "Talk", "Activity", "Unknown app"]
                        .iter()
                        .map(|t| {
                            json!({"thumbnailUrl": "", "title": t, "subline": "",
                                "resourceUrl": "http://example.de/index.php/apps/dashboard/",
                                "icon": "icon-arrow-right", "rounded": false})
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                ok(json!({"name": name, "isPaginated": false, "cursor": null, "entries": entries}))
            }
            "[small-page]" => {
                let mut entries = self.results_for_provider(id, 0);
                entries.truncate(2);
                let next = cursor + entries.len();
                ok(json!({"name": name, "isPaginated": true, "cursor": next, "entries": entries}))
            }
            "[oversized-page]" => {
                let available = self.results_for_provider(id, 0);
                let entries: Vec<Value> = match available.first() {
                    Some(e) => (0..25).map(|_| e.clone()).collect(),
                    None => Vec::new(),
                };
                ok(json!({"name": name, "isPaginated": false, "cursor": null, "entries": entries}))
            }
            _ => ok(
                json!({"name": name, "isPaginated": paginated, "cursor": cursor + PAGE_SIZE,
                "entries": self.results_for_provider(id, cursor)}),
            ),
        }
    }
}

fn param(path: &str, key: &str) -> Option<String> {
    let (_, q) = path.split_once('?')?;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| percent_decode_str(v).decode_utf8_lossy().into_owned())
    })
}

/// The account, the model and the fake server; `now` is the virtual
/// clock.
struct Harness {
    model: SearchModel,
    storage: Storage,
    now: Instant,
    queued: Vec<Op>,
    requested: Vec<String>,
}

fn account() -> SearchAccount {
    SearchAccount {
        id: "admin@example.de".into(),
        url: "http://example.de".into(),
        dav_user: "admin".into(),
        display_name: "Admin".into(),
        apps: Vec::new(),
    }
}

impl Harness {
    /// `initTestCase`: the model with its providers discovered.
    fn new() -> Self {
        let mut h = Self::undiscovered();
        h.settle();
        assert!(h.model.providers_ready());
        h
    }

    fn undiscovered() -> Self {
        let (mut model, queued) = SearchModel::new(Some(account()), true);
        model.set_time_zone(TimeZone::UTC);
        Self {
            model,
            storage: Storage::new(),
            now: Instant::now(),
            queued,
            requested: Vec::new(),
        }
    }

    fn serve(&self, path: &str) -> Value {
        let rest = path.strip_prefix(PROVIDERS).expect("search path");
        let term = param(path, "term").unwrap_or_default();
        if rest.is_empty() || term.is_empty() {
            return self.storage.providers_response.clone();
        }
        let id = rest
            .trim_start_matches('/')
            .split('/')
            .next()
            .unwrap_or_default();
        let id = percent_decode_str(id).decode_utf8_lossy();
        let cursor = param(path, "cursor")
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        self.storage.query_provider(&id, &term, cursor)
    }

    /// Answers every queued request, and those they lead to.
    fn answer_all(&mut self) {
        while !self.queued.is_empty() {
            for op in std::mem::take(&mut self.queued) {
                self.requested.push(op.path.clone());
                let answer = self.serve(&op.path);
                let more = self.model.on_reply(op.id, &answer, self.now);
                self.queued.extend(more);
            }
        }
    }

    /// Lets time pass to the next timer and fires it.
    fn advance(&mut self) -> bool {
        match self.model.next_deadline() {
            Some(t) => {
                self.now = self.now.max(t);
                let ops = self.model.tick(self.now);
                self.queued.extend(ops);
                true
            }
            None => false,
        }
    }

    /// `QTRY_VERIFY(!waitingForSearchTermEditEnd() && !isSearchInProgress())`.
    fn settle(&mut self) {
        loop {
            self.answer_all();
            if !self.advance() {
                break;
            }
        }
    }

    fn ops(&mut self, ops: Vec<Op>) {
        self.queued.extend(ops);
    }

    fn set_search_term(&mut self, term: &str) {
        self.model.set_search_term(term, self.now);
    }

    fn reset(&mut self) {
        self.set_search_term("");
        self.model.close_provider_detail();
        self.model.clear_type_filters(self.now);
        self.model.clear_date_filter(self.now);
        self.model.clear_person_filter(self.now);
    }

    /// Disconnects and reconnects the account (`isConnectedChanged`).
    fn reconnect(&mut self) {
        let ops = self.model.set_connected(false);
        self.ops(ops);
        let ops = self.model.set_connected(true);
        self.ops(ops);
        self.settle();
    }

    fn rows(&self) -> &[SearchResult] {
        self.model.results()
    }

    fn header_with_overflow(&self) -> Option<String> {
        self.rows()
            .iter()
            .find(|r| r.kind == ResultType::ProviderHeader && r.has_overflow)
            .map(|r| r.provider_id.clone())
    }
}

#[test]
fn set_search_term_start_stop_search() {
    let mut h = Harness::new();
    h.set_search_term("");
    assert_eq!(h.model.row_count(), 0);
    h.set_search_term("dis");
    assert_eq!(h.model.search_term(), "dis");
    let term = format!("{}cuss", h.model.search_term());
    h.set_search_term(&term);
    assert_eq!(h.model.search_term(), "discuss");
    assert!(!h.model.is_search_in_progress());
    // The edit timer fires: the search starts.
    assert!(h.advance());
    assert!(h.model.is_search_in_progress());
    // An empty term stops it.
    h.set_search_term("");
    assert!(!h.model.is_search_in_progress());
    // The answers of the stopped search are ignored.
    h.answer_all();
    assert_eq!(h.model.row_count(), 0);
}

#[test]
fn search_term_notifies_progress_during_provider_discovery() {
    let mut h = Harness::undiscovered();
    assert!(!h.model.providers_ready());
    h.set_search_term("query");
    assert!(h.model.is_search_in_progress());
    h.set_search_term("");
    assert!(!h.model.is_search_in_progress());
}

#[test]
fn search_waits_for_provider_discovery() {
    // A term typed before the providers are known is searched once they
    // are (`_pendingSearch`).
    let mut h = Harness::undiscovered();
    h.set_search_term("discuss");
    assert!(h.advance());
    assert!(h.queued.len() == 1, "only the discovery is asked");
    h.settle();
    assert!(h.model.row_count() > 0);
}

#[test]
fn set_search_term_results_found() {
    let mut h = Harness::new();
    h.set_search_term("discuss");
    h.settle();
    assert!(!h.model.waiting_for_search_term_edit_end());
    assert!(!h.model.is_search_in_progress());
    assert!(h.model.row_count() > 0);
}

#[test]
fn set_search_term_results_not_found() {
    let mut h = Harness::new();
    h.set_search_term("[empty]");
    h.settle();
    assert!(!h.model.is_search_in_progress());
    assert_eq!(h.model.row_count(), 0);
}

#[test]
fn fetch_more_clicked() {
    let mut h = Harness::new();
    h.set_search_term("whatever");
    assert!(h.advance());
    assert!(h.model.is_search_in_progress());
    h.settle();
    assert!(!h.model.is_search_in_progress());
    let provider = h.header_with_overflow().expect("a provider with more");
    h.model.open_provider_detail(&provider);
    assert_eq!(h.model.view_mode(), ViewMode::ProviderDetail);
    let rows_before = h.model.row_count();
    let keys: Vec<String> = h.rows()[..rows_before - 1]
        .iter()
        .map(|r| r.stable_key.clone())
        .collect();
    let trigger = h
        .rows()
        .iter()
        .find(|r| r.kind == ResultType::FetchMoreTrigger)
        .map(|r| r.provider_id.clone())
        .expect("a fetch-more row");
    let ops = h.model.fetch_more_trigger_clicked(&trigger);
    assert_eq!(ops.len(), 1);
    assert_eq!(
        h.model.current_fetch_more_in_progress_provider_id(),
        trigger
    );
    assert!(h.rows().last().unwrap().loading);
    h.ops(ops);
    h.settle();
    assert!(
        h.model
            .current_fetch_more_in_progress_provider_id()
            .is_empty()
    );
    assert!(h.model.row_count() > rows_before);
    for (row, key) in keys.iter().enumerate() {
        assert_eq!(&h.rows()[row].stable_key, key);
    }
    // The trigger goes away once there is nothing more.
    for _ in 0..10 {
        let ops = h.model.fetch_more_trigger_clicked(&provider);
        h.ops(ops);
        h.settle();
        assert!(
            h.model
                .current_fetch_more_in_progress_provider_id()
                .is_empty()
        );
    }
    assert!(
        !h.rows()
            .iter()
            .any(|r| r.kind == ResultType::FetchMoreTrigger && r.provider_id == provider)
    );
}

#[test]
fn small_paginated_first_page_can_open_and_load_more() {
    let mut h = Harness::new();
    h.set_search_term("[small-page]");
    h.settle();
    assert!(h.model.row_count() > 0);
    let provider = h.header_with_overflow().expect("a paginated provider");
    h.model.open_provider_detail(&provider);
    assert_eq!(h.model.view_mode(), ViewMode::ProviderDetail);
    let before = h.model.row_count();
    assert!(before <= 3);
    let ops = h.model.load_more(&provider);
    h.ops(ops);
    h.settle();
    assert!(
        h.model
            .current_fetch_more_in_progress_provider_id()
            .is_empty()
    );
    assert!(h.model.row_count() > before);
}

#[test]
fn non_conforming_provider_page_is_capped() {
    let mut h = Harness::new();
    h.set_search_term("[oversized-page]");
    h.settle();
    let provider = h
        .rows()
        .iter()
        .find(|r| r.kind == ResultType::ProviderHeader)
        .map(|r| r.provider_id.clone())
        .expect("a header");
    h.model.open_provider_detail(&provider);
    assert_eq!(h.model.view_mode(), ViewMode::ProviderDetail);
    assert_eq!(h.model.row_count(), 10);
}

#[test]
fn aggregate_projection_and_keyboard_selection() {
    let mut h = Harness::new();
    h.set_search_term("projection");
    h.settle();
    assert!(h.model.row_count() > 0);
    let mut by_provider: BTreeMap<String, usize> = BTreeMap::new();
    for r in h.rows() {
        assert_ne!(r.kind, ResultType::FetchMoreTrigger);
        if r.kind == ResultType::Default {
            *by_provider.entry(r.provider_id.clone()).or_default() += 1;
        }
    }
    assert!(by_provider.values().all(|n| *n <= 3));
    let first = h.model.selected_row().expect("a selected row");
    h.model.move_selection(SelectionDirection::Next);
    assert!(h.model.selected_row().unwrap() >= first);
    h.model.move_selection(SelectionDirection::Last);
    let last = h.model.selected_row();
    h.model.move_selection(SelectionDirection::Next);
    assert_eq!(h.model.selected_row(), last);
    // Providers show in their discovery order: Apps (-50) first.
    let headers: Vec<&str> = h
        .rows()
        .iter()
        .filter(|r| r.kind == ResultType::ProviderHeader)
        .map(|r| r.provider_id.as_str())
        .collect();
    assert_eq!(
        headers,
        // Files (3) and Comments (2) hold less than a page: the fake
        // server answers them nothing.
        ["settings_apps", "talk-message", "deck", "mail", "calendar"]
    );
}

#[test]
fn apps_provider_uses_navigation_app_icons() {
    let mut h = Harness::new();
    h.model.set_apps(vec![
        NavApp {
            id: "dashboard".into(),
            name: "Dashboard".into(),
            icon: "http://example.de/apps/dashboard/img/app.svg".into(),
        },
        NavApp {
            id: "spreed".into(),
            name: "Talk".into(),
            icon: "http://example.de/apps/spreed/img/app.svg".into(),
        },
        NavApp {
            id: "activity".into(),
            name: "Activity".into(),
            icon: "http://example.de/apps/activity/img/app.svg".into(),
        },
    ]);
    h.reset();
    h.set_search_term("[app-icons]");
    h.settle();
    assert!(h.model.row_count() > 0);
    h.model.open_provider_detail("settings_apps");
    assert_eq!(h.model.row_count(), 4);
    for r in h.rows() {
        match r.title.as_str() {
            "Dashboard" | "Talk" | "Activity" => {
                let app = if r.title == "Talk" {
                    "spreed".to_owned()
                } else {
                    r.title.to_lowercase()
                };
                let icon = format!("http://example.de/apps/{app}/img/app.svg");
                assert_eq!(r.dark_icons, format!("{icon}/white"));
                assert_eq!(r.light_icons, format!("{icon}/black"));
            }
            "Unknown app" => {
                assert!(r.dark_icons.ends_with("change.svg"), "{}", r.dark_icons);
                assert!(r.light_icons.ends_with("change.svg"));
            }
            t => panic!("unexpected row {t}"),
        }
    }
}

#[test]
fn filters_and_request_parameters() {
    let mut h = Harness::new();
    h.reset();
    h.requested.clear();
    h.model.toggle_provider_filter("files", h.now);
    h.model
        .set_date_preset("last7days", Date::new(2026, 12, 13).unwrap(), h.now);
    h.model.set_person_filter("ada", "Ada Lovelace", h.now);
    h.set_search_term("filtered");
    h.settle();
    let searches: Vec<&String> = h
        .requested
        .iter()
        .filter(|p| p.split('?').next().unwrap().ends_with("/search"))
        .collect();
    assert_eq!(searches.len(), 1);
    let s = searches[0];
    assert!(s.contains("/files/search"));
    assert_eq!(param(s, "term").as_deref(), Some("filtered"));
    assert_eq!(param(s, "limit").as_deref(), Some("10"));
    assert_eq!(param(s, "person").as_deref(), Some("ada"));
    assert_eq!(
        param(s, "since").as_deref(),
        Some("2026-12-07T00:00:00.000Z")
    );
    assert_eq!(
        param(s, "until").as_deref(),
        Some("2026-12-13T23:59:59.999Z")
    );
    assert!(param(s, "from").is_none());
    assert_eq!(
        h.model.active_filters(),
        [
            ActiveFilter::Provider {
                id: "files".into(),
                label: "Files".into()
            },
            ActiveFilter::Date(DateFilter::Last7Days),
            ActiveFilter::Person {
                id: "ada".into(),
                label: "Ada Lovelace".into()
            },
        ]
    );
}

#[test]
fn date_presets_and_custom_range() {
    let mut h = Harness::new();
    let today = Date::new(2026, 12, 13).unwrap();
    h.model.set_date_preset("lastyear", today, h.now);
    h.set_search_term("x");
    h.settle();
    let s = h.requested.last().unwrap().clone();
    assert_eq!(
        param(&s, "since").as_deref(),
        Some("2025-01-01T00:00:00.000Z")
    );
    assert_eq!(
        param(&s, "until").as_deref(),
        Some("2025-12-31T23:59:59.999Z")
    );
    assert!(
        !h.model
            .set_custom_date_range("2026-12-10", "2026-12-01", h.now)
    );
    assert!(
        h.model
            .set_custom_date_range("2026-12-01", "2026-12-10", h.now)
    );
    assert!(
        h.model
            .active_filters()
            .contains(&ActiveFilter::Date(DateFilter::Custom(
                Date::new(2026, 12, 1).unwrap(),
                Date::new(2026, 12, 10).unwrap()
            )))
    );
    h.model.remove_filter("date", "date", h.now);
    assert!(h.model.active_filters().is_empty());
}

#[test]
fn connected_services_action_is_hidden_with_provider_filter() {
    let mut h = Harness::new();
    h.reset();
    h.storage.init_providers_response("", "", "mail");
    h.reconnect();
    assert!(h.model.providers_ready());
    h.set_search_term("connected services");
    h.settle();
    assert!(h.model.show_connected_services_action());
    // The external provider is not searched until enabled.
    assert!(!h.rows().iter().any(|r| r.provider_id == "mail"));
    h.model.toggle_provider_filter("files", h.now);
    assert!(!h.model.show_connected_services_action());
    h.model.clear_type_filters(h.now);
    h.model.set_external_providers_enabled(true, h.now);
    h.settle();
    assert!(h.rows().iter().any(|r| r.provider_id == "mail"));
}

#[test]
fn search_result_clicked() {
    let mut h = Harness::new();
    h.set_search_term("discuss");
    h.settle();
    let r = h
        .rows()
        .iter()
        .find(|r| r.kind == ResultType::Default && !r.resource_url.is_empty())
        .unwrap()
        .clone();
    assert_eq!(
        h.model.result_clicked(&r.provider_id, &r.resource_url, &[]),
        Some(Open::Url(r.resource_url.clone()))
    );
    assert_eq!(
        r.resource_url,
        "http://example.de/call/abcde12345#message_12345"
    );
}

#[test]
fn file_result_opens_its_local_folder() {
    let dir = std::env::temp_dir().join(format!("ncrs-search-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("Documents")).unwrap();
    let folder = nc_daemon::ui_event::FolderSnapshot {
        alias: "1".into(),
        account: "admin@example.de".into(),
        local_path: dir.to_string_lossy().into_owned(),
        remote_path: "/".into(),
        paused: false,
        syncing: false,
        scheduled: false,
        current: false,
        status: nc_daemon::sync_result::SyncStatus::Success,
        status_string: String::new(),
        last_status_time: None,
        errors: vec![],
        consecutive_failing_syncs: 0,
        seconds_since_last_sync: 0,
        last_sync_duration_ms: 0,
        unresolved_conflicts: false,
        watcher: true,
        progress: None,
        virtual_files: false,
        vfs_switch_pending: false,
        availability: None,
        virtual_files_mode: String::new(),
    };
    let h = Harness::new();
    let url = "http://example.de/index.php/apps/files/?dir=/Documents&scrollto=a%20b.txt";
    assert_eq!(
        h.model
            .result_clicked("files", url, std::slice::from_ref(&folder)),
        Some(Open::Local(dir.join("Documents")))
    );
    // Not synced: the browser.
    let other = "http://example.de/index.php/apps/files/?dir=/Other&scrollto=x";
    assert_eq!(
        h.model.result_clicked("files", other, &[folder]),
        Some(Open::Url(other.into()))
    );
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn set_search_term_results_error() {
    let mut h = Harness::new();
    h.set_search_term("[HTTP500]");
    assert!(h.advance());
    assert!(h.model.is_search_in_progress());
    h.settle();
    assert!(!h.model.is_search_in_progress());
    assert_eq!(h.model.row_count(), 0);
    assert_eq!(h.model.error(), Some(SearchError::AllFailed));
}

#[test]
fn search_state_placeholder_when_no_search_term() {
    let mut h = Harness::new();
    h.set_search_term("");
    assert_eq!(h.model.row_count(), 0);
    assert!(!h.model.has_search_term());
    assert!(!h.model.has_search_error());
    assert_eq!(h.model.search_state(), SearchState::Placeholder);
}

#[test]
fn search_state_skeleton_while_searching() {
    let mut h = Harness::new();
    h.set_search_term("dis");
    assert!(h.model.waiting_for_search_term_edit_end());
    assert!(!h.model.is_search_in_progress());
    assert!(h.model.has_search_term());
    assert_eq!(h.model.search_state(), SearchState::Skeleton);
    assert!(h.advance());
    assert!(h.model.is_search_in_progress());
    assert_eq!(h.model.row_count(), 0);
    assert_eq!(h.model.search_state(), SearchState::Skeleton);
}

#[test]
fn search_state_results_when_results_found() {
    let mut h = Harness::new();
    h.set_search_term("discuss");
    assert!(h.advance());
    assert!(h.model.is_search_in_progress());
    h.settle();
    assert!(h.model.row_count() > 0);
    assert!(!h.model.has_search_error());
    assert!(!h.model.is_fetch_more_in_progress());
    assert_eq!(h.model.search_state(), SearchState::Results);
    assert_eq!(h.model.accessibility_status(), &Status::Results(15));
}

#[test]
fn search_state_nothing_found_when_no_results() {
    let mut h = Harness::new();
    h.set_search_term("[empty]");
    h.settle();
    assert_eq!(h.model.row_count(), 0);
    assert!(h.model.has_search_term());
    assert!(!h.model.has_search_error());
    assert_eq!(h.model.search_state(), SearchState::NothingFound);
}

#[test]
fn search_state_search_error_when_search_fails() {
    let mut h = Harness::new();
    h.set_search_term("[HTTP500]");
    h.settle();
    assert_eq!(h.model.row_count(), 0);
    assert!(h.model.has_search_error());
    assert_eq!(h.model.search_state(), SearchState::SearchError);
    // Retrying the failed providers asks them all again.
    let ops = h.model.retry_failed_providers();
    assert_eq!(ops.len(), FAKE_PROVIDERS.len());
}

#[test]
fn provider_detail_preserves_partial_match_state() {
    let mut h = Harness::new();
    h.reset();
    h.storage.init_providers_response("", "mail", "");
    h.reconnect();
    assert!(h.model.providers_ready());
    h.storage.init_providers_response("", "", "");
    h.model.set_person_filter("ada", "Ada Lovelace", h.now);
    h.set_search_term("partial detail");
    h.settle();
    // Mail cannot filter by person: its rows come under "Partial matches",
    // but the other providers return the same URL, so they are hidden.
    assert!(
        !h.rows()
            .iter()
            .any(|r| r.kind == ResultType::PartialMatchesHeader)
    );
    h.model.open_provider_detail("mail");
    assert_eq!(h.model.view_mode(), ViewMode::ProviderDetail);
    let defaults: Vec<&SearchResult> = h
        .rows()
        .iter()
        .filter(|r| r.kind == ResultType::Default)
        .collect();
    assert!(!defaults.is_empty());
    assert!(defaults.iter().all(|r| r.partial_match));
    let before = h.model.row_count();
    let ops = h.model.load_more("mail");
    h.ops(ops);
    h.settle();
    assert!(
        h.model
            .current_fetch_more_in_progress_provider_id()
            .is_empty()
    );
    assert!(h.model.row_count() > before);
    assert!(
        h.rows()
            .iter()
            .filter(|r| r.kind == ResultType::Default)
            .all(|r| r.partial_match)
    );
}

#[test]
fn partial_matches_header_shows_distinct_results() {
    let mut h = Harness::new();
    h.storage.init_providers_response("", "mail", "");
    h.reconnect();
    h.model.set_person_filter("ada", "Ada", h.now);
    h.set_search_term("[app-icons]");
    h.settle();
    // Only Apps answers, and only Mail is partial: nothing to show under
    // "Partial matches" (no Mail rows), the Apps rows are full matches.
    assert!(!h.rows().iter().any(|r| r.partial_match));
}

#[test]
fn disconnect_and_rediscovery_reset_provider_state() {
    let mut h = Harness::new();
    h.reset();
    assert!(h.model.providers_ready());
    h.model.toggle_provider_filter("files", h.now);
    assert_eq!(h.model.active_filters().len(), 1);
    let ops = h.model.set_connected(false);
    assert!(ops.is_empty());
    assert!(!h.model.providers_ready());
    assert_eq!(h.model.error(), Some(SearchError::Offline));
    h.storage.init_providers_response("files", "", "");
    let ops = h.model.set_connected(true);
    h.ops(ops);
    h.settle();
    assert!(h.model.providers_ready());
    assert_eq!(h.model.active_filters().len(), 0);
    assert!(h.model.providers().iter().all(|p| p.id != "files"));
}

#[test]
fn default_constructed_model_has_no_account() {
    let (m, ops) = SearchModel::new(None, false);
    assert!(ops.is_empty());
    assert!(m.account().is_none());
    assert!(!m.is_account_connected());
    assert!(!m.can_edit_search());
    assert!(m.error().is_none());
    assert_eq!(m.search_state(), SearchState::Placeholder);
}

#[test]
fn set_account_for_unknown_user() {
    // `setAccountId` of an id without a user: no account, no error.
    let (mut m, _) = SearchModel::new(None, false);
    assert!(m.set_account(None, true).is_empty());
    assert!(!m.is_account_connected());
    assert!(!m.can_edit_search());
    // An offline account says so.
    assert!(m.set_account(Some(account()), false).is_empty());
    assert_eq!(m.error(), Some(SearchError::Offline));
    // Connected: the providers are discovered.
    assert_eq!(m.set_account(Some(account()), true).len(), 1);
    assert!(m.error().is_none());
}

#[test]
fn reveal_window_holds_back_fast_providers() {
    // A provider that answers before those placed above it waits for them
    // until the reveal window closes.
    let mut h = Harness::new();
    h.set_search_term("discuss");
    assert!(h.advance());
    let ops = std::mem::take(&mut h.queued);
    let deck = ops.iter().find(|o| o.path.contains("/deck/")).unwrap();
    let answer = h.serve(&deck.path);
    h.model.on_reply(deck.id, &answer, h.now);
    assert_eq!(
        h.model.row_count(),
        0,
        "Apps and Messages are still loading"
    );
    // The window closes: Deck shows alone.
    assert!(h.advance());
    assert!(h.rows().iter().any(|r| r.provider_id == "deck"));
    assert!(!h.rows().iter().any(|r| r.provider_id == "settings_apps"));
}

#[test]
fn icons_of_results() {
    assert_eq!(
        absolute_server_resource("/index.php/x?a=1", "https://h.example/nc"),
        "https://h.example/index.php/x?a=1"
    );
    assert_eq!(
        absolute_server_resource("https://o.example/a.png", "https://h.example/"),
        "https://o.example/a.png"
    );
    assert_eq!(
        openable_resource_url("index.php/f/3", "https://h.example/nc/"),
        "https://h.example/nc/index.php/f/3"
    );
    assert_eq!(
        icon_url_for_default_icon_name("icon-folder", true),
        ":/client/theme/white/folder.svg"
    );
    assert_eq!(
        icon_url_for_default_icon_name("icon-share", false),
        ":/client/theme/share.svg"
    );
    assert_eq!(
        icon_url_for_default_icon_name("icon-mail-x", false),
        ":/client/theme/black/email.svg"
    );
    assert_eq!(
        image_placeholder_url_for_provider_id("talk-message", false),
        ":/client/theme/black/wizard-talk.svg"
    );
}

// --- testunifiedsearchpeoplemodel.cpp ---

fn people_response() -> Value {
    ok(json!({
        "exact": {"users": [{"label": "Ada Lovelace", "value": {"shareWith": "ada"}}]},
        "users": [
            {"label": "Ada again", "value": {"shareWith": "ada"}},
            {"label": "Alan Turing", "value": {"shareWith": "alan"}}
        ]
    }))
}

fn people_account(url: &str, user: &str) -> SearchAccount {
    SearchAccount {
        id: "a".into(),
        url: url.into(),
        dav_user: user.into(),
        display_name: String::new(),
        apps: Vec::new(),
    }
}

#[test]
fn empty_query_shows_signed_in_user_without_request() {
    let now = Instant::now();
    let mut m = PeopleModel::new(Duration::ZERO);
    m.set_account(
        Some(people_account(
            "https://cloud.example.test/nextcloud",
            "current-user",
        )),
        true,
        now,
    );
    assert!(m.tick(now).is_none());
    assert_eq!(m.people().len(), 1);
    assert_eq!(m.people()[0].id, "current-user");
    assert_eq!(
        m.people()[0].avatar_url,
        "https://cloud.example.test/nextcloud/index.php/avatar/current-user/64"
    );
    assert!(m.error().is_none());
}

#[test]
fn parses_users_and_uses_documented_parameters() {
    let now = Instant::now();
    let mut m = PeopleModel::new(Duration::ZERO);
    m.set_account(
        Some(people_account("https://cloud.example.test/", "me")),
        true,
        now,
    );
    m.set_search_term("a", now);
    let op = m.tick(now).expect("a request");
    assert!(m.busy());
    let (path, _) = op.path.split_once('?').unwrap();
    assert_eq!(path, SHAREES);
    assert_eq!(param(&op.path, "itemType").as_deref(), Some("file"));
    assert_eq!(param(&op.path, "shareType").as_deref(), Some("0"));
    assert_eq!(param(&op.path, "lookup").as_deref(), Some("false"));
    assert_eq!(param(&op.path, "page").as_deref(), Some("1"));
    assert_eq!(param(&op.path, "perPage").as_deref(), Some("50"));
    m.on_reply(op.id, &people_response());
    assert!(!m.busy());
    let ids: Vec<&str> = m.people().iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["ada", "alan"]);
    assert_eq!(
        m.people()[0].avatar_url,
        "https://cloud.example.test/index.php/avatar/ada/64"
    );
}

#[test]
fn injects_matching_signed_in_user() {
    let now = Instant::now();
    let mut m = PeopleModel::new(Duration::ZERO);
    m.set_account(
        Some(people_account(
            "https://cloud.example.test/",
            "current-user",
        )),
        true,
        now,
    );
    m.set_search_term("current", now);
    let op = m.tick(now).unwrap();
    m.on_reply(op.id, &ok(json!({"exact": {"users": []}, "users": []})));
    assert_eq!(m.people().len(), 1);
    assert_eq!(m.people()[0].id, "current-user");
}

#[test]
fn query_replacement_and_failure_clear_old_people() {
    let now = Instant::now();
    let mut m = PeopleModel::new(Duration::ZERO);
    m.set_account(
        Some(people_account("https://cloud.example.test/", "me")),
        true,
        now,
    );
    m.set_search_term("a", now);
    let op = m.tick(now).unwrap();
    m.on_reply(op.id, &people_response());
    assert_eq!(m.people().len(), 2);
    m.set_search_term("broken", now);
    assert_eq!(m.people().len(), 0);
    let op2 = m.tick(now).unwrap();
    // A late answer of the replaced query is ignored.
    m.on_reply(op.id, &people_response());
    assert_eq!(m.people().len(), 0);
    m.on_reply(op2.id, &failure(500, "boom"));
    assert!(!m.busy());
    assert_eq!(m.error(), Some(PeopleError::LoadFailed));
    assert_eq!(m.people().len(), 0);
}

#[test]
fn account_destruction_clears_people() {
    let now = Instant::now();
    let mut m = PeopleModel::new(Duration::ZERO);
    m.set_account(
        Some(people_account(
            "https://cloud.example.test/",
            "current-user",
        )),
        true,
        now,
    );
    m.tick(now);
    assert_eq!(m.people().len(), 1);
    m.set_connected(false, now);
    assert_eq!(m.people().len(), 0);
    assert_eq!(m.error(), Some(PeopleError::Unavailable));
    m.set_account(None, false, now);
    assert_eq!(m.people().len(), 0);
    assert_eq!(m.error(), Some(PeopleError::Unavailable));
}

#[test]
fn caps_non_conforming_responses() {
    let now = Instant::now();
    let mut m = PeopleModel::new(Duration::ZERO);
    m.set_account(
        Some(people_account("https://cloud.example.test/", "")),
        true,
        now,
    );
    m.set_search_term("user", now);
    let op = m.tick(now).unwrap();
    let users: Vec<Value> = (0..75)
        .map(|i| json!({"label": format!("User {i}"), "value": {"shareWith": format!("user-{i}")}}))
        .collect();
    m.on_reply(op.id, &ok(json!({"exact": {"users": []}, "users": users})));
    assert_eq!(m.people().len(), 50);
}
