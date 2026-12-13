// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The unified search models against a real server, through a running
//! `ncsyncd` (`status` and `ocs` requests). Skipped unless
//! `NCRS_SEARCH_E2E_SOCKET` names the daemon's control socket (see
//! `tools/itest`); the synced folder holds `Notes/searchable-notes.md` and
//! the server has a user `bob`.

use std::path::Path;
use std::time::{Duration, Instant};

use nc_daemon::control::{Request, request};
use nc_daemon::ui_event::Snapshot;
use nc_gui::search::{Op, Open, PeopleModel, ResultType, SearchAccount, SearchModel, SearchState};
use serde_json::Value;

fn ocs(socket: &Path, account: &str, op: &Op) -> Value {
    request(
        socket,
        &Request::Ocs {
            account: account.to_owned(),
            method: "GET".to_owned(),
            path: op.path.clone(),
            body: None,
        },
    )
    .unwrap()
}

/// Answers every request and fires the timers on a virtual clock.
fn settle(socket: &Path, account: &str, m: &mut SearchModel, now: &mut Instant, mut ops: Vec<Op>) {
    loop {
        while !ops.is_empty() {
            let op = ops.remove(0);
            let answer = ocs(socket, account, &op);
            ops.extend(m.on_reply(op.id, &answer, *now));
        }
        match m.next_deadline() {
            Some(t) => {
                *now = (*now).max(t);
                ops = m.tick(*now);
            }
            None => break,
        }
    }
}

#[test]
fn unified_search_against_a_server() {
    let Some(socket) = std::env::var_os("NCRS_SEARCH_E2E_SOCKET") else {
        eprintln!("NCRS_SEARCH_E2E_SOCKET not set: skipped");
        return;
    };
    let socket = Path::new(&socket);
    let snapshot = Snapshot::from_response(&request(socket, &Request::Status).unwrap()).unwrap();
    let a = &snapshot.accounts[0];
    let account = SearchAccount {
        id: a.id.clone(),
        url: a.url.clone(),
        dav_user: a.user.clone(),
        display_name: String::new(),
        apps: Vec::new(),
    };
    let mut now = Instant::now();
    let (mut m, ops) = SearchModel::new(Some(account.clone()), a.connected);
    settle(socket, &a.id, &mut m, &mut now, ops);
    assert!(m.providers_ready(), "{:?}", m.error());
    let providers: Vec<String> = m.providers().iter().map(|p| p.id.clone()).collect();
    eprintln!("providers: {providers:?}");
    assert!(providers.iter().any(|p| p == "files"));

    // A file synced from the folder, found by name.
    m.set_search_term("searchable", now);
    assert_eq!(m.search_state(), SearchState::Skeleton);
    settle(socket, &a.id, &mut m, &mut now, Vec::new());
    for r in m.results() {
        eprintln!(
            "{:?} {} | {} | {}",
            r.kind, r.title, r.subline, r.resource_url
        );
    }
    assert_eq!(m.search_state(), SearchState::Results);
    let hit = m
        .results()
        .iter()
        .find(|r| r.kind == ResultType::Default && r.title == "searchable-notes.md")
        .expect("the file is found")
        .clone();
    assert_eq!(hit.provider_id, "files");
    assert!(hit.resource_url.starts_with(&a.url), "{}", hit.resource_url);
    let open = m
        .result_clicked(&hit.provider_id, &hit.resource_url, &snapshot.folders)
        .unwrap();
    eprintln!("opens {open:?}");
    if hit.resource_url.contains("scrollto=") {
        let local = Path::new(&snapshot.folders[0].local_path).join("Notes");
        assert_eq!(open, Open::Local(local));
    } else {
        assert_eq!(open, Open::Url(hit.resource_url.clone()));
    }

    // Files filtered to today, then to last year.
    let today = jiff::ZonedDateTime::now().date();
    m.toggle_provider_filter("files", now);
    m.set_date_preset("today", today, now);
    settle(socket, &a.id, &mut m, &mut now, Vec::new());
    assert!(
        m.results().iter().any(|r| r.title == "searchable-notes.md"),
        "{:?}",
        m.results()
    );
    assert!(m.results().iter().all(|r| r.provider_id == "files"));
    m.set_date_preset("lastyear", today, now);
    settle(socket, &a.id, &mut m, &mut now, Vec::new());
    assert_eq!(
        m.search_state(),
        SearchState::NothingFound,
        "{:?}",
        m.results()
    );
    m.clear_date_filter(now);
    m.clear_type_filters(now);

    // Nothing found.
    m.set_search_term("no-such-thing-anywhere-42", now);
    settle(socket, &a.id, &mut m, &mut now, Vec::new());
    assert_eq!(m.search_state(), SearchState::NothingFound);

    // The person filter's people.
    let mut people = PeopleModel::new(Duration::ZERO);
    people.set_account(Some(account), true, now);
    assert!(people.tick(now).is_none());
    assert_eq!(people.people()[0].id, a.user);
    people.set_search_term("bo", now);
    let op = people.tick(now).expect("a sharees request");
    people.on_reply(op.id, &ocs(socket, &a.id, &op));
    eprintln!("people: {:?}", people.people());
    assert!(
        people.people().iter().any(|p| p.id == "bob"),
        "{:?}",
        people.error()
    );
}
