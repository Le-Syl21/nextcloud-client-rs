// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The share dialog's models against a real server, through a running
//! `ncsyncd` (`share-info` and `ocs` requests). Skipped unless
//! `NCRS_SHARE_E2E_SOCKET` names the daemon's control socket and
//! `NCRS_SHARE_E2E_DIR` the synced folder (see `tools/itest`); the folder
//! holds `share-me.txt` and the `share-dir` folder, and the server has a
//! user `bob`.

use std::path::{Path, PathBuf};

use nc_daemon::control::{Request, request};
use nc_daemon::share_info::ShareInfo;
use nc_gui::share::{
    ModelEvent, Op, PermissionMode, ShareModel, ShareeModel, perm, share_type as st,
};
use serde_json::Value;

fn env() -> Option<(PathBuf, PathBuf)> {
    Some((
        std::env::var_os("NCRS_SHARE_E2E_SOCKET")?.into(),
        std::env::var_os("NCRS_SHARE_E2E_DIR")?.into(),
    ))
}

fn ocs(socket: &Path, account: &str, op: &Op) -> Value {
    request(
        socket,
        &Request::Ocs {
            account: account.to_owned(),
            method: op.method.to_owned(),
            path: op.path.clone(),
            body: op.body.clone(),
        },
    )
    .unwrap()
}

fn run(socket: &Path, model: &mut ShareModel, mut ops: Vec<Op>) {
    while !ops.is_empty() {
        let op = ops.remove(0);
        let answer = ocs(socket, &model.info.account, &op);
        ops.extend(model.on_reply(op.tag, &answer));
    }
    let errors: Vec<_> = model
        .events
        .iter()
        .filter(|e| {
            matches!(
                e,
                ModelEvent::ServerError { .. } | ModelEvent::PasswordSetError { .. }
            )
        })
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

fn open(socket: &Path, path: &Path) -> ShareModel {
    let v = request(
        socket,
        &Request::ShareInfo {
            path: path.to_string_lossy().into_owned(),
        },
    )
    .unwrap();
    assert_eq!(v["ok"], true, "{v}");
    let info: ShareInfo = serde_json::from_value(v).unwrap();
    let (mut model, ops) = ShareModel::new(info, jiff::ZonedDateTime::now().date());
    run(socket, &mut model, ops);
    model
}

fn today() -> jiff::civil::Date {
    jiff::ZonedDateTime::now().date()
}

#[test]
fn share_dialog_against_a_server() {
    let Some((socket, dir)) = env() else {
        eprintln!("skipped: NCRS_SHARE_E2E_SOCKET / NCRS_SHARE_E2E_DIR not set");
        return;
    };
    // share-info
    let mut model = open(&socket, &dir.join("share-me.txt"));
    eprintln!("info: {:?}", model.info);
    assert_eq!(model.info.share_path, "/share-me.txt");
    assert!(model.can_share());
    assert!(!model.info.private_link_url.is_empty());
    assert!(
        model
            .info
            .private_link_url
            .ends_with(&format!("/index.php/f/{}", model.info.file_id))
    );
    let types: Vec<i32> = model.shares().iter().map(|s| s.share_type).collect();
    assert_eq!(types, [st::INTERNAL_LINK, st::PLACEHOLDER_LINK]);

    // a link share
    let ops = model.create_new_link_share();
    run(&socket, &mut model, ops);
    let link = model
        .shares()
        .iter()
        .find(|s| s.share_type == st::LINK)
        .unwrap()
        .clone();
    eprintln!("link: {}", link.url);
    assert!(link.url.contains("/s/"), "{}", link.url);
    assert!(
        !model
            .shares()
            .iter()
            .any(|s| s.share_type == st::PLACEHOLDER_LINK)
    );
    let ops = model.set_link_share_label(&link.id, "e2e label");
    run(&socket, &mut model, ops);
    let ops = model.set_share_note(&link.id, "e2e note");
    run(&socket, &mut model, ops);
    let date = today().checked_add(jiff::Span::new().days(3)).unwrap();
    let ops = model.set_share_expire_date(&link.id, Some(date));
    run(&socket, &mut model, ops);
    let ops = model.toggle_share_password_protect(&link.id, true);
    run(&socket, &mut model, ops);
    let ops = model.toggle_hide_download(&link.id, true);
    run(&socket, &mut model, ops);
    // What the server now says.
    let mut fresh = open(&socket, &dir.join("share-me.txt"));
    let l = fresh.share(&link.id).unwrap().clone();
    assert_eq!(l.label, "e2e label");
    assert_eq!(l.note, "e2e note");
    assert_eq!(l.expire_date, Some(date));
    assert!(l.password_set);
    assert!(l.hide_download);
    assert_eq!(fresh.display_string(&l), "Share link (e2e label)");
    // and back
    let ops = fresh.toggle_share_password_protect(&link.id, false);
    run(&socket, &mut fresh, ops);
    let ops = fresh.toggle_share_expiration_date(&link.id, false);
    run(&socket, &mut fresh, ops);
    let ops = fresh.toggle_hide_download(&link.id, false);
    run(&socket, &mut fresh, ops);
    let fresh2 = open(&socket, &dir.join("share-me.txt"));
    let l = fresh2.share(&link.id).unwrap();
    assert!(!l.password_set);
    assert_eq!(l.expire_date, None);
    assert!(!l.hide_download);

    // the sharee search, then a user share
    let mut sharees = ShareeModel::default();
    sharees.set_sharee_blocklist(model.sharees());
    sharees.set_search_string("bo");
    let op = sharees.fetch().unwrap();
    let answer = ocs(&socket, &model.info.account, &op);
    assert_eq!(sharees.on_reply(&answer), None);
    eprintln!("sharees: {:?}", sharees.sharees());
    let bob = sharees
        .sharees()
        .iter()
        .find(|s| s.share_with == "bob" && s.kind == st::USER)
        .expect("bob is found")
        .clone();
    assert_eq!(
        sharees.sharees().last().unwrap().kind,
        st::LOOKUP_SERVER_SEARCH
    );
    let ops = model.create_new_user_group_share(&bob);
    run(&socket, &mut model, ops);
    let user = model
        .shares()
        .iter()
        .find(|s| s.share_type == st::USER)
        .unwrap()
        .clone();
    assert_eq!(user.share_with.as_ref().unwrap().share_with, "bob");
    assert!(ShareModel::editing_allowed(&user));
    let ops = model.toggle_share_allow_editing(&user.id, false);
    run(&socket, &mut model, ops);
    assert!(!ShareModel::editing_allowed(model.share(&user.id).unwrap()));
    // bob is now left out of the search
    sharees.set_sharee_blocklist(model.sharees());
    assert!(!sharees.sharees().iter().any(|s| s.share_with == "bob"));

    // a folder: the permission modes
    let mut folder = open(&socket, &dir.join("share-dir"));
    assert!(folder.is_folder());
    let ops = folder.create_new_link_share();
    run(&socket, &mut folder, ops);
    let flink = folder
        .shares()
        .iter()
        .find(|s| s.share_type == st::LINK)
        .unwrap()
        .id
        .clone();
    for (mode, p) in [
        (PermissionMode::FileDropOnly, perm::CREATE),
        (
            PermissionMode::UploadAndEditing,
            perm::READ | perm::CREATE | perm::UPDATE | perm::DELETE,
        ),
        (PermissionMode::ViewOnly, perm::READ),
    ] {
        let ops = folder.change_permission_mode(&flink, mode);
        run(&socket, &mut folder, ops);
        let check = open(&socket, &dir.join("share-dir"));
        let s = check.share(&flink).unwrap();
        // The server may add the share permission to its answer.
        assert_eq!(s.permissions & !perm::SHARE, p, "{mode:?}");
        assert_eq!(ShareModel::permission_mode(s), mode);
    }

    // a password the server refuses (too short for the password policy)
    let ops = folder.set_share_password(&flink, "a");
    let answer = ocs(&socket, &folder.info.account, &ops[0]);
    folder.on_reply(ops[0].tag.clone(), &answer);
    eprintln!("short password: {:?}", folder.events);
    assert!(
        folder.events.iter().any(
            |e| matches!(e, ModelEvent::PasswordSetError { message, .. } if !message.is_empty())
        )
    );
    folder.events.clear();

    // delete everything
    for m in [&mut model, &mut folder] {
        let ids: Vec<String> = m
            .shares()
            .iter()
            .filter(|s| s.share_type >= 0)
            .map(|s| s.id.clone())
            .collect();
        for id in ids {
            let ops = m.delete_share(&id);
            run(&socket, m, ops);
        }
    }
    let end = open(&socket, &dir.join("share-me.txt"));
    let types: Vec<i32> = end.shares().iter().map(|s| s.share_type).collect();
    assert_eq!(types, [st::INTERNAL_LINK, st::PLACEHOLDER_LINK]);
}
