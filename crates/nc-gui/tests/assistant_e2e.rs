// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The Assistant controller against a real server with the assistant app,
//! through a running `ncsyncd` (`status` and `ocs`). Skipped unless
//! `NCRS_ASSISTANT_E2E_SOCKET` names the daemon's control socket (see
//! `tools/itest/run-assistant.sh`). The server has no task processing
//! provider: the task types are what it offers (maybe none), the chat
//! sessions and messages are stored, and the generation is refused or
//! stays pending.

use std::path::Path;

use nc_daemon::control::{Request, request};
use nc_daemon::ui_event::Snapshot;
use nc_gui::assistant::{Controller, answer_status};

/// Sends the controller's requests and gives the answers back, until there
/// are none.
fn settle(socket: &Path, account: &str, c: &mut Controller) {
    loop {
        let ops = c.take_ops();
        if ops.is_empty() {
            break;
        }
        for op in ops {
            let v = request(
                socket,
                &Request::Ocs {
                    account: account.to_owned(),
                    method: op.method.to_owned(),
                    path: op.path.clone(),
                    body: op.body.clone(),
                },
            )
            .unwrap();
            eprintln!(
                "{} {} -> {} {}",
                op.method,
                op.path,
                answer_status(&v),
                v["data"]
            );
            c.on_reply(op.kind, op.generation, &v["data"], answer_status(&v));
        }
    }
}

#[test]
fn assistant_against_a_server() {
    let Some(socket) = std::env::var_os("NCRS_ASSISTANT_E2E_SOCKET") else {
        eprintln!("NCRS_ASSISTANT_E2E_SOCKET not set: skipped");
        return;
    };
    rust_i18n::set_locale("en");
    let socket = Path::new(&socket);
    let snapshot = Snapshot::from_response(&request(socket, &Request::Status).unwrap()).unwrap();
    let a = &snapshot.accounts[0];
    assert!(a.assistant, "ncAssistantEnabled");

    // the task types the server offers
    let mut c = Controller::new(true);
    c.load_data();
    settle(socket, &a.id, &mut c);
    eprintln!("types: {:?}; error: {:?}", c.task_types, c.error);
    if c.task_types.is_empty() {
        assert_eq!(c.error, "No supported assistant task types were returned.");
    }

    // a new chat: the session and the first message are stored
    let mut c = Controller::new(true);
    c.submit_question("Hello from nc-client");
    settle(socket, &a.id, &mut c);
    let id = c.selected_conversation_id();
    assert!(id > 0, "a session was created: {:?}", c.error);
    assert_eq!(c.messages.len(), 1);
    assert_eq!(c.messages[0].role, "user");
    assert_eq!(c.messages[0].text, "Hello from nc-client");
    eprintln!(
        "after generate: thinking {} error {:?} retry {}",
        c.thinking, c.error, c.show_retry_response_generation
    );

    // reopened: listed, with its message
    let mut list = Controller::new(true);
    list.select_task_type(nc_gui::assistant::CHAT_TASK_TYPE);
    settle(socket, &a.id, &mut list);
    assert!(
        list.conversations.iter().any(|conv| conv.id == id),
        "{:?}",
        list.conversations
    );
    list.select_chat_conversation(id);
    settle(socket, &a.id, &mut list);
    assert_eq!(list.messages.len(), 1, "{:?}", list.error);
    assert_eq!(list.selected_conversation_title(), "Hello from nc-client");
    assert!(list.error.is_empty(), "{}", list.error);
}
