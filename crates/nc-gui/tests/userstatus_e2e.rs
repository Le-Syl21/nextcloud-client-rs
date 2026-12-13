// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The user status models against a real server, through a running
//! `ncsyncd` (`status` and `ocs` requests). Skipped unless
//! `NCRS_STATUS_E2E_SOCKET` names the daemon's control socket (see
//! `tools/itest`).

use std::path::Path;

use nc_daemon::control::{Request, request};
use nc_daemon::ui_event::Snapshot;
use nc_gui::userstatus::{
    ClearAt, ClearStageType, Connector, OcsConnector, OnlineStatus, SelectorModel,
};

/// Sends the connector's requests and gives the answers back, until there
/// are none.
fn settle(socket: &Path, account: &str, m: &mut SelectorModel<OcsConnector>) {
    loop {
        let ops = m.connector_mut().unwrap().take_ops();
        if ops.is_empty() {
            break;
        }
        for op in ops {
            let answer = request(
                socket,
                &Request::Ocs {
                    account: account.to_owned(),
                    method: op.method.to_owned(),
                    path: op.path.clone(),
                    body: op.body.clone(),
                },
            )
            .unwrap();
            m.connector_mut().unwrap().on_reply(op.id, &answer);
            m.process();
        }
    }
    assert!(m.error().is_none(), "{:?}", m.error());
}

#[test]
fn user_status_against_a_server() {
    let Some(socket) = std::env::var_os("NCRS_STATUS_E2E_SOCKET") else {
        eprintln!("NCRS_STATUS_E2E_SOCKET not set: skipped");
        return;
    };
    let socket = Path::new(&socket);
    let snapshot = Snapshot::from_response(&request(socket, &Request::Status).unwrap()).unwrap();
    let a = &snapshot.accounts[0];
    eprintln!("capabilities: {:?}", a.user_status);
    assert!(a.user_status.enabled);
    let open = || {
        let mut m = SelectorModel::new(Some(OcsConnector::new(a.user_status)));
        m.set_finish_on_online_status_set(false);
        m
    };
    let mut m = open();
    settle(socket, &a.id, &mut m);
    assert!(m.user_status_loaded());
    eprintln!("status: {:?}", m.user_status());
    let predefined = m.predefined_statuses().to_vec();
    eprintln!("predefined: {predefined:?}");
    assert!(predefined.iter().any(|p| p.id == "meeting"));

    // Away, then a custom message cleared in 30 minutes.
    m.set_online_status(OnlineStatus::Away);
    settle(socket, &a.id, &mut m);
    assert_eq!(m.finished, 0, "the window stays open");
    m.set_user_status_emoji("🎧");
    m.set_user_status_message("Writing docs");
    m.set_clear_at(ClearStageType::HalfHour);
    m.set_user_status();
    settle(socket, &a.id, &mut m);
    assert_eq!(m.finished, 1);
    let mut m = open();
    settle(socket, &a.id, &mut m);
    let s = m.user_status().clone();
    eprintln!("after the custom message: {s:?}");
    assert_eq!(s.state, OnlineStatus::Away);
    assert_eq!(s.message, "Writing docs");
    assert_eq!(s.icon, "🎧");
    assert!(!s.message_predefined);
    let in_30 = jiff::Timestamp::now().as_second() + 30 * 60;
    match s.clear_at {
        Some(ClearAt::Timestamp(t)) => assert!((t - in_30).abs() < 120, "{t} vs {in_30}"),
        c => panic!("{c:?}"),
    }

    // A predefined message, then do not disturb.
    let meeting = predefined.iter().find(|p| p.id == "meeting").unwrap();
    m.set_predefined_status(meeting);
    m.set_user_status();
    settle(socket, &a.id, &mut m);
    m.set_online_status(OnlineStatus::DoNotDisturb);
    settle(socket, &a.id, &mut m);
    let mut m = open();
    settle(socket, &a.id, &mut m);
    let s = m.user_status().clone();
    eprintln!("after the predefined message: {s:?}");
    assert_eq!(s.state, OnlineStatus::DoNotDisturb);
    assert_eq!(s.id, "meeting");
    assert!(s.message_predefined);

    // Cleared, and online again.
    m.clear_user_status();
    settle(socket, &a.id, &mut m);
    assert_eq!(m.finished, 1);
    let mut m = open();
    settle(socket, &a.id, &mut m);
    m.set_online_status(OnlineStatus::Online);
    settle(socket, &a.id, &mut m);
    let mut m = open();
    settle(socket, &a.id, &mut m);
    let s = m.connector().unwrap().user_status();
    eprintln!("cleared: {s:?}");
    assert_eq!(s.state, OnlineStatus::Online);
    assert_eq!(s.message, "");
    assert_eq!(s.icon, "");
}
