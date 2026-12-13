// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Talk against a real server with the spreed app, through a running
//! `ncsyncd` (`status` and `ocs` requests). Skipped unless
//! `NCRS_TALK_E2E_SOCKET` names the daemon's control socket. The script
//! has `bob` post a chat message to the account's user and start a call
//! in the one-to-one conversation whose token is `NCRS_TALK_E2E_TOKEN`;
//! `NCRS_TALK_E2E_JOIN` is a command that makes this user join the call.

use std::path::Path;

use nc_daemon::control::{Request, request};
use nc_daemon::ui_event::Snapshot;
use nc_gui::activity::{NOTIFICATIONS, parse_notifications};
use nc_gui::talk;

fn ocs(
    socket: &Path,
    account: &str,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> serde_json::Value {
    request(
        socket,
        &Request::Ocs {
            account: account.to_owned(),
            method: method.to_owned(),
            path: path.to_owned(),
            body,
        },
    )
    .unwrap()
}

#[test]
fn talk_against_a_server() {
    let Some(socket) = std::env::var_os("NCRS_TALK_E2E_SOCKET") else {
        eprintln!("NCRS_TALK_E2E_SOCKET not set: skipped");
        return;
    };
    let socket = Path::new(&socket);
    let token = std::env::var("NCRS_TALK_E2E_TOKEN").unwrap();
    let snapshot = Snapshot::from_response(&request(socket, &Request::Status).unwrap()).unwrap();
    let a = &snapshot.accounts[0];
    let major = talk::server_major(&a.server_version);
    rust_i18n::set_locale("en");

    let v = ocs(socket, &a.id, "GET", NOTIFICATIONS, None);
    assert_eq!(v["ok"], true, "{v}");
    let items = parse_notifications(&a.id, &v);
    for i in &items {
        eprintln!(
            "{} {} {:?} {:?} {:?}",
            i.id, i.object_type, i.subject, i.talk, i.actions
        );
    }
    // The chat message: token and message id, a Reply action.
    let chat = items
        .iter()
        .find(|i| i.object_type == "chat")
        .expect("a chat notification");
    let data = chat.talk.clone().unwrap();
    assert_eq!(data.token, token);
    assert!(
        !data.message_id.is_empty(),
        "server >= 24 gives the message id"
    );
    assert_eq!(chat.actions[0].verb, "REPLY");

    // The reply, as an answer to that message.
    let (path, body) = talk::reply_request(&data.token, "on my way", &data.message_id);
    let v = ocs(socket, &a.id, "POST", &path, Some(body));
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(talk::reply_sent(&v).as_deref(), Some("on my way"));
    let parent = &v["data"]["ocs"]["data"]["parent"];
    assert_eq!(parent["id"].to_string(), data.message_id, "replyTo: {v}");

    // The call: recent, wanted, rings until this user joins.
    let calls = talk::incoming_calls(&items, nc_gui::activity::now());
    assert_eq!(calls.len(), 1, "one incoming call");
    let dialog = talk::CallDialog::new(calls[0], std::time::Instant::now()).unwrap();
    assert_eq!(dialog.token, token);
    assert!(
        dialog.answer_link.contains(&token),
        "{}",
        dialog.answer_link
    );
    let path = talk::call_state_path(&token, major);
    let v = ocs(socket, &a.id, "GET", &path, None);
    eprintln!("call state: {v}");
    assert!(!talk::call_over(&v, &a.user, major), "bob only: it rings");
    let join = std::env::var("NCRS_TALK_E2E_JOIN").unwrap();
    let ok = std::process::Command::new("sh")
        .arg("-c")
        .arg(&join)
        .status()
        .unwrap();
    assert!(ok.success());
    let v = ocs(socket, &a.id, "GET", &path, None);
    eprintln!("call state after joining: {v}");
    assert!(
        talk::call_over(&v, &a.user, major),
        "joined: the dialog closes"
    );
}
