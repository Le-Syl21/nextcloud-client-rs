// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The window, driven without a display (egui_kittest). One test: the
//! interface language is process-wide.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use nc_daemon::account_state::State;
use nc_daemon::control::Request;
use nc_daemon::sync_result::SyncStatus;
use nc_daemon::ui_event::{AccountSnapshot, FolderSnapshot, Snapshot, UiEvent};
use nc_gui::app::{App, Page};
use nc_gui::calls::Call;
use nc_gui::theme::Theme;

fn snapshot(local: &str) -> Snapshot {
    Snapshot {
        accounts: vec![AccountSnapshot {
            id: "0".into(),
            url: "https://cloud.example.org".into(),
            user: "alice".into(),
            display_name: "alice@cloud.example.org".into(),
            state: State::Connected,
            state_string: "Connected".into(),
            connected: true,
            signed_out: false,
            connection_status: "Connected".into(),
            errors: vec![],
            server_version: "34.0.5".into(),
            forbidden_names: Default::default(),
            user_status: nc_daemon::ui_event::UserStatusCaps {
                enabled: true,
                emoji: true,
                busy: true,
            },
            assistant: true,
        }],
        folders: vec![FolderSnapshot {
            alias: "1".into(),
            account: "0".into(),
            local_path: local.into(),
            remote_path: "/".into(),
            paused: false,
            syncing: false,
            scheduled: false,
            current: false,
            status: SyncStatus::Success,
            status_string: "Success".into(),
            last_status_time: None,
            errors: vec![],
            consecutive_failing_syncs: 0,
            seconds_since_last_sync: 3,
            last_sync_duration_ms: 120,
            unresolved_conflicts: false,
            watcher: true,
            progress: None,
            virtual_files: false,
            vfs_switch_pending: false,
            availability: None,
            virtual_files_mode: String::new(),
        }],
    }
}

#[test]
fn window_pages_dialogs_theme_and_language() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.txt"), "server").unwrap();
    let copy = "a (conflicted copy 2026-12-09 101500).txt";
    std::fs::write(root.join(copy), "local").unwrap();
    let local = format!("{}/", root.display());
    let mut h = Harness::builder()
        .with_size(egui::vec2(640.0, 720.0))
        .build_ui_state(
            |ui, app: &mut App| app.draw(ui),
            App::for_test(snapshot(&local)),
        );
    h.run();

    // the status page lists the account (elided in the sidebar) and its folder
    h.get_by_label("alice@cloud…xample.org");
    h.get_by_label("Last sync was successful.");
    h.get_by_label("Pause");
    assert!(!h.state().has_tray());

    // the account page: connection label, folder, actions
    h.get_by_label("alice@cloud.example.org").click();
    h.run();
    assert_eq!(h.state().page, Page::Account("0".into()));
    h.get_by_label("Connected to https://cloud.example.org as alice.");
    h.get_by_label("Add Folder Sync Connection");
    h.get_by_label("Remove account").click();
    h.run();
    h.get_by_label("Confirm Account Removal");
    h.get_by_label("Cancel").click();
    h.run();
    assert!(h.state().confirm.is_none());

    // a big folder waits for a decision
    let ctx = h.ctx.clone();
    h.state_mut().apply_event(
        &ctx,
        UiEvent::NewBigFolder {
            folder: "1".into(),
            path: "Videos/".into(),
            external: false,
        },
    );
    h.run();
    h.get_by_label("Do not synchronize").click();
    h.run();
    assert!(h.state().big_folders.is_empty());

    // the folder wizard opens on the local page
    h.get_by_label("Add Folder Sync Connection").click();
    h.run();
    h.get_by_label("Pick a local folder on your computer to sync.");
    h.get_by_label("Cancel").click();
    h.run();
    assert!(h.state().dialog.is_none());

    // the account wizard
    h.get_by_label("Add account").click();
    h.run();
    h.get_by_label("Log in to your Nextcloud");
    h.get_by_label("Log in with a password");
    h.get_by_label("Cancel").click();
    h.run();
    assert!(h.state().dialog.is_none());
    account_wizard_virtual_files(&mut h);

    // re-authentication: the account asks for new credentials
    h.state_mut().apply_event(
        &ctx,
        UiEvent::CredentialsNeeded {
            account: "0".into(),
        },
    );
    // the browser page spins while it waits
    h.run_steps(3);
    h.get_by_label("Log in again");
    h.get_by_label("Cancel").click();
    h.run();
    assert!(h.state().dialog.is_none());

    // advanced settings show the engine's values
    h.state_mut().settings = Some(serde_json::json!({
        "ok": true, "useNewBigFolderSizeLimit": true, "newBigFolderSizeLimit": 500,
        "moveToTrash": false, "remotePollInterval": 30000, "confirmExternalStorage": true,
        "notifyExistingFoldersOverLimit": false, "stopSyncingExistingFoldersOverLimit": false,
        "monoIcons": false, "optionalServerNotifications": true,
    }));
    h.get_by_label("Advanced").click();
    h.run();
    h.get_by_label("Move removed files to trash").click();
    h.run();
    assert_eq!(h.state().settings.as_ref().unwrap()["moveToTrash"], true);
    h.get_by_label("Info").click();
    h.run();
    h.get_by_label("Legal notice");
    // the updater group: check by hand, then the newer release
    h.state_mut().settings.as_mut().unwrap()["updateChannel"] = "stable".into();
    h.state_mut().settings.as_mut().unwrap()["autoUpdateCheck"] = true.into();
    h.run();
    h.get_by_label("Update status is unknown: Did not check for new updates.");
    h.get_by_label("Check for updates now").click();
    h.run_steps(3);
    assert_eq!(h.state().update_fetches, 1);
    h.get_by_label("Checking update server …");
    h.state_mut().answer_update_for_test(Ok(r#"[
        {"tag_name": "v99.0.0", "draft": false, "prerelease": false,
         "html_url": "https://github.com/Le-Syl21/nextcloud-client-rs/releases/tag/v99.0.0"}
    ]"#
    .to_owned()));
    h.run();
    h.get_by_label("Open the download page");
    h.get_by_label_contains("New 99.0.0 is available.");
    h.get_by_label("Automatically check for updates").click();
    h.run();
    assert_eq!(
        h.state().settings.as_ref().unwrap()["autoUpdateCheck"],
        false
    );
    assert!(h.state().sent.iter().any(|r| matches!(r,
        Request::SetSettings { values } if values.get("autoUpdateCheck") == Some(&serde_json::json!(false)))));

    // a conflict reported by the sync shows on the Activity page
    let mut item = nc_daemon::ui_event::CompletedItem {
        file: "a.txt".into(),
        rename_target: String::new(),
        instruction: "CSYNC_INSTRUCTION_CONFLICT".into(),
        direction: "Down".into(),
        status: "Conflict".into(),
        error_string: String::new(),
        size: 6,
        category: "NoError".into(),
    };
    h.state_mut().apply_event(
        &ctx,
        UiEvent::ItemCompleted {
            folder: "1".into(),
            item: item.clone(),
        },
    );
    h.run();
    h.get_by_label("Activity (1)").click();
    h.run();
    assert_eq!(h.state().page, Page::Activity);
    h.get_by_label("Resolve").click();
    h.run();
    h.get_by_label("1 file conflicts");
    h.get_by_label("Local version").click();
    h.run();
    h.get_by_label("Resolve").click();
    h.run();
    assert!(h.state().dialog.is_none());
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "local"
    );
    assert!(!root.join(copy).exists());
    h.get_by_label("No activity yet.");

    // a name the server refuses: rename it from its row (a name every
    // system can store locally, so the test runs on Windows too)
    std::fs::write(root.join("refused name.txt"), "x").unwrap();
    item.file = "refused name.txt".into();
    item.status = "FileNameInvalidOnServer".into();
    item.instruction = "CSYNC_INSTRUCTION_ERROR".into();
    item.error_string = "invalid character".into();
    h.state_mut().apply_event(
        &ctx,
        UiEvent::ItemCompleted {
            folder: "1".into(),
            item,
        },
    );
    h.run();
    h.get_by_label("Rename").click();
    h.run();
    h.state_mut().rename_to("a:b.txt");
    h.run();
    h.get_by_label("The name cannot contain \":\".");
    h.state_mut().rename_to("good name.txt");
    h.run();
    std::mem::take(&mut h.state_mut().sent);
    h.get_by_label("Rename file").click();
    h.run_steps(3);
    // InvalidFilenameDialog::accept: the daemon renames it (on the server
    // when the server has it, else locally)
    let rename = Request::RenameInvalid {
        folder: "1".into(),
        file: "refused name.txt".into(),
        new_name: "good name.txt".into(),
    };
    assert!(h.state().sent.contains(&rename), "{:?}", h.state().sent);
    h.state_mut().answer_for_test(
        Call::RenameInvalid("1".into(), "refused name.txt".into()),
        serde_json::json!({"ok": false, "reason": "exists", "error": "exists"}),
    );
    h.run_steps(3);
    h.get_by_label(
        "Cannot rename file because a file with the same name does already exist on the server. Please pick another name.",
    );
    h.state_mut().answer_for_test(
        Call::RenameInvalid("1".into(), "refused name.txt".into()),
        serde_json::json!({"ok": true, "path": "good name.txt"}),
    );
    h.run();
    assert!(h.state().dialog.is_none());
    assert!(h.state().sent.contains(&Request::SyncNow {
        folder: Some("1".into())
    }));

    case_clash_dialog(&mut h, &ctx, root);
    shell_window_actions(&mut h, &ctx, root);

    share_dialog(&mut h, root);
    search_page(&mut h);
    user_status(&mut h);
    talk(&mut h);
    assistant(&mut h);

    // a file manager's "Share Options" opens the file's details
    let shared = root.join("a.txt").to_string_lossy().into_owned();
    h.state_mut().apply_event(
        &ctx,
        UiEvent::ShellAction {
            action: "share".into(),
            path: shared.clone(),
            link: None,
            target: None,
        },
    );
    h.run_steps(3);
    assert!(matches!(
        h.state().dialog,
        Some(nc_gui::app::Dialog::Share(_))
    ));
    assert_eq!(
        h.state().sent.last(),
        Some(&Request::ShareInfo { path: shared })
    );
    h.state_mut().dialog = None;
    h.run_steps(3);

    // general page, dark theme
    h.get_by_label("General").click();
    h.run();
    assert_eq!(h.state().page, Page::General);
    h.get_by_label("Dark").click();
    h.run();
    assert_eq!(h.state().prefs.theme, Theme::Dark);
    assert_eq!(
        h.ctx.options(|o| o.theme_preference),
        egui::ThemePreference::Dark
    );

    // virtual files (behind showExperimentalOptions for suffix mode)
    vfs_entries(&mut h, &local);

    // French
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Language")
        .click();
    h.run();
    h.get_by_label("Français").click();
    h.run();
    assert_eq!(h.state().prefs.language.as_deref(), Some("fr"));
    h.get_by_label("À propos");
    h.get_by_label("Avancé");
    h.get_by_label("État").click();
    h.run();
    h.get_by_label("Pause");
    h.get_by_label("Synchroniser");
}

/// The Assistant page: the chat workflow through the account's `ocs`
/// requests (testassistantcontroller.cpp's new-chat workflow, on screen).
fn assistant(h: &mut Harness<'_, App>) {
    use nc_gui::assistant::OpKind;
    use serde_json::json;
    let answer = |data: serde_json::Value| json!({"ok": true, "http_status": 200, "ocs_status": 200, "data": {"ocs": {"meta": {}, "data": data}}});
    let deliver = |h: &mut Harness<'_, App>, kind: OpKind, data: serde_json::Value| {
        let g = h.state().assistants["0"].controller.generation();
        h.state_mut()
            .answer_for_test(Call::Assistant("0".into(), kind, g), answer(data));
        h.run_steps(3);
    };
    h.state_mut().page = Page::Account("0".into());
    h.run_steps(3);
    std::mem::take(&mut h.state_mut().sent);
    h.get_by_label("Assistant").click();
    h.run_steps(3);
    let ocs = |method: &str, path: &str, body: Option<serde_json::Value>| Request::Ocs {
        account: "0".into(),
        method: method.into(),
        path: path.into(),
        body,
    };
    assert_eq!(
        h.state().sent.last(),
        Some(&ocs("GET", "ocs/v2.php/taskprocessing/tasktypes", None))
    );
    deliver(
        h,
        OpKind::TaskTypes,
        json!({"types": {
            "core:text2text:chat": {"name": "Chat with AI", "description": "A conversation"},
            "core:text2text:summary": {"name": "Summarize", "inputShape": {"input": {"type": "Text"}},
                "outputShape": {"output": {"type": "Text"}}},
        }}),
    );
    h.get_by_label("A conversation");
    assert!(
        h.state()
            .sent
            .contains(&ocs("GET", "ocs/v2.php/apps/assistant/chat/sessions", None))
    );
    deliver(h, OpKind::ChatConversations, json!([]));
    h.get_by_label("No conversations yet.");
    h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Ask Assistant…")
        .click();
    h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Ask Assistant…")
        .type_text("Hello");
    h.run_steps(3);
    h.get_by_label("Send").click();
    h.run_steps(3);
    let last = h.state().sent.last().cloned().unwrap();
    assert!(
        matches!(&last, Request::Ocs { method, path, body: Some(b), .. }
            if method == "PUT" && path == "ocs/v2.php/apps/assistant/chat/new_session" && b["title"] == "Hello"),
        "{last:?}"
    );
    deliver(
        h,
        OpKind::CreateConversation,
        json!({"session": {"id": 5, "title": "Hello", "timestamp": 1}}),
    );
    deliver(
        h,
        OpKind::CreateMessage,
        json!({"id": 1, "sessionId": 5, "role": "human", "content": "Hello", "timestamp": 1}),
    );
    assert!(h.state().sent.contains(&ocs(
        "GET",
        "ocs/v2.php/apps/assistant/chat/generate?sessionId=5",
        None
    )));
    deliver(h, OpKind::Generate, json!({"taskId": 77}));
    h.get_by_label("Thinking…");
    deliver(
        h,
        OpKind::CheckGeneration,
        json!({"id": 2, "sessionId": 5, "role": "assistant", "content": "Hi! How can I help?", "timestamp": 2}),
    );
    h.get_by_label("Hi! How can I help?");
    assert!(h.query_by_label("Thinking…").is_none());
    // a refused request shows its status
    h.get_by_label("New conversation").click();
    h.run_steps(3);
    let g = h.state().assistants["0"].controller.generation();
    h.state_mut().answer_for_test(
        Call::Assistant("0".into(), OpKind::ChatConversations, g),
        json!({"ok": false, "http_status": 0, "ocs_status": 0, "data": null}),
    );
    h.run_steps(3);
    h.get_by_label("Assistant request failed (0).");
}

/// Talk: the reply field of a chat notification (testtalkreply.cpp's
/// answer) and the incoming call dialog, closed by Decline and by the
/// `CallStateChecker` once this user joined.
fn talk(h: &mut Harness<'_, App>) {
    use serde_json::json;
    let now = jiff::Timestamp::now().to_string();
    let user = json!({"user": {"type": "user", "id": "bob", "name": "Bob"}});
    let notifications = |calls: &[(i64, &str)]| {
        let mut list = vec![json!({"notification_id": 30, "object_type": "chat",
            "object_id": "abc123/11", "subject": "Bob mentioned you", "message": "lunch?",
            "datetime": now, "subjectRichParameters": user, "actions": []})];
        for (id, token) in calls {
            list.push(json!({"notification_id": id, "object_type": "call", "object_id": token,
                "subject": "Bob would like to talk with you", "datetime": now,
                "subjectRichParameters": user,
                "actions": [{"label": "Answer call", "link": format!("https://cloud.example.org/call/{token}"),
                    "type": "WEB", "primary": true}]}));
        }
        json!({"ok": true, "data": {"ocs": {"data": list}}})
    };
    h.state_mut().answer_for_test(
        Call::Notifications("0".into()),
        notifications(&[(31, "def456")]),
    );
    h.get_by_label("Activity").click();
    h.run();
    h.get_by_label("Bob mentioned you");
    // the call dialog
    assert_eq!(h.state().call_dialogs.len(), 1);
    // in the list and in the dialog
    assert_eq!(
        h.query_all_by_label("Bob would like to talk with you")
            .count(),
        2
    );
    h.get_by_label("Decline").click();
    h.run();
    assert!(h.state().call_dialogs.is_empty());
    // the same call is not offered again
    h.state_mut().answer_for_test(
        Call::Notifications("0".into()),
        notifications(&[(31, "def456")]),
    );
    h.run();
    assert!(h.state().call_dialogs.is_empty());

    // reply (the call gone from the list: one Reply button)
    h.state_mut()
        .answer_for_test(Call::Notifications("0".into()), notifications(&[]));
    h.run();
    h.get_by_label("Reply").click();
    h.run();
    h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Reply to …")
        .click();
    h.run();
    h.get_by_role_and_label(egui::accesskit::Role::TextInput, "Reply to …")
        .type_text("on my way");
    h.run();
    std::mem::take(&mut h.state_mut().sent);
    h.get_by_label("Send reply to chat message").click();
    h.run_steps(3);
    let post = Request::Ocs {
        account: "0".into(),
        method: "POST".into(),
        path: "ocs/v2.php/apps/spreed/api/v1/chat/abc123".into(),
        body: Some(json!({"message": "on my way", "replyTo": 11})),
    };
    assert!(h.state().sent.contains(&post), "{:?}", h.state().sent);
    h.state_mut().answer_for_test(
        Call::TalkReply("0".into(), 30),
        json!({"ok": true, "data": {"ocs": {"data": {"id": 12, "message": "on my way"}}}}),
    );
    h.run();
    h.get_by_label("You: on my way");
    assert!(h.query_by_label("Reply").is_none());

    // a new call, joined elsewhere: CallStateChecker closes it
    h.state_mut().answer_for_test(
        Call::Notifications("0".into()),
        notifications(&[(31, "def456"), (32, "ghi789")]),
    );
    h.run();
    assert_eq!(h.state().call_dialogs.len(), 1);
    h.state_mut().answer_for_test(
        Call::CallState("0".into(), 32),
        json!({"ok": true, "data": {"ocs": {"data": [{"actorId": "bob"}]}}}),
    );
    h.run();
    assert_eq!(h.state().call_dialogs.len(), 1, "others only: it rings on");
    h.state_mut().answer_for_test(
        Call::CallState("0".into(), 32),
        json!({"ok": true, "data": {"ocs": {"data": [{"actorId": "bob"}, {"actorId": "alice"}]}}}),
    );
    h.run();
    assert!(h.state().call_dialogs.is_empty());
}

/// The virtual files entries: the folder menu ("Enable virtual file
/// support", "Availability", "Disable virtual file support"), the
/// subfolder tree and the folder wizard's checkbox.
/// SyncOptionsPage.qml: "Virtual files" is offered first, selected by
/// default, and the folder is added with virtual files.
fn account_wizard_virtual_files(h: &mut Harness<'_, App>) {
    use nc_gui::app::Dialog;

    let home = tempfile::tempdir().unwrap();
    h.state_mut().settings = Some(serde_json::json!({
        "ok": true, "showVirtualFilesOption": true, "bestAvailableVfsMode": "suffix",
    }));
    h.get_by_label("Add account").click();
    h.run();
    if let Some(Dialog::Wizard(w)) = &mut h.state_mut().dialog {
        w.vfs_offer = true;
        w.on_login_started(&serde_json::json!({"ok": true, "login": 9, "login_url": "u"}));
        w.on_login_finished(9, Some("0"), None, home.path());
        assert!(w.virtual_files);
    } else {
        panic!("no account wizard");
    }
    h.run();
    h.get_by_label("Virtual files — Download files on-demand");
    h.get_by_label("Synchronize everything from server");
    std::mem::take(&mut h.state_mut().sent);
    h.get_by_label("Done").click();
    // the wizard spins while the folder is added
    h.run_steps(3);
    let sent = std::mem::take(&mut h.state_mut().sent);
    assert!(
        sent.iter().any(|r| matches!(
            r,
            Request::AddFolder {
                virtual_files: true,
                ..
            }
        )),
        "{sent:?}"
    );
    h.state_mut().dialog = None;
    h.state_mut().settings = None;
    h.run_steps(3);
}

fn vfs_entries(h: &mut Harness<'_, App>, local: &str) {
    use nc_daemon::control::{PinStateArg, Request};
    use nc_gui::app::Dialog;

    let ctx = h.ctx.clone();
    let sent = |h: &mut Harness<'_, App>| std::mem::take(&mut h.state_mut().sent);
    h.get_by_label("alice@cloud…xample.org").click();
    h.run();
    // without the option, no entry
    h.state_mut().settings = Some(serde_json::json!({
        "ok": true, "showVirtualFilesOption": false, "bestAvailableVfsMode": "suffix",
    }));
    h.get_by_label("…").click();
    h.run();
    h.get_by_label("Choose what to sync");
    assert!(h.query_by_label_contains("virtual file support").is_none());
    h.key_press(egui::Key::Escape);
    h.run();

    h.state_mut().settings = Some(serde_json::json!({
        "ok": true, "showVirtualFilesOption": true, "bestAvailableVfsMode": "suffix",
    }));
    h.get_by_label("…").click();
    h.run();
    h.get_by_label("Enable virtual file support (experimental) …")
        .click();
    h.run();
    h.get_by_label("Enable experimental feature?");
    h.get_by_label("Stay safe").click();
    h.run();
    assert!(h.state().confirm.is_none());
    sent(h);
    h.get_by_label("…").click();
    h.run();
    h.get_by_label("Enable virtual file support (experimental) …")
        .click();
    h.run();
    h.get_by_label("Enable experimental placeholder mode")
        .click();
    h.run();
    assert!(sent(h).contains(&Request::SetVirtualFiles {
        folder: "1".into(),
        enabled: true
    }));

    // the folder uses virtual files now
    let mut folder = snapshot(local).folders.remove(0);
    folder.virtual_files = true;
    folder.availability = Some(nc_daemon::ui_event::Availability::Mixed);
    h.state_mut()
        .apply_event(&ctx, UiEvent::FolderStateChanged { folder });
    h.run();
    h.get_by_label("…").click();
    h.run();
    assert!(h.query_by_label("Choose what to sync").is_none());
    h.get_by_label("Availability").click();
    h.run();
    h.get_by_label("Free up local space").click();
    h.run();
    assert!(sent(h).contains(&Request::SetPinState {
        path: local.to_owned(),
        state: PinStateArg::OnlineOnly
    }));
    h.get_by_label("…").click();
    h.run();
    h.get_by_label("Disable virtual file support …").click();
    h.run();
    h.get_by_label("Disable virtual file support?");
    h.get_by_label("Disable support").click();
    h.run();
    assert!(sent(h).contains(&Request::SetVirtualFiles {
        folder: "1".into(),
        enabled: false
    }));

    // the subfolders and their availability
    h.get_by_label("Subfolders").click();
    // the tree spins while it waits for the listing
    h.run_steps(3);
    assert!(sent(h).contains(&Request::ListRemote {
        account: "0".into(),
        path: String::new()
    }));
    h.state_mut().vfs_trees.get_mut("1").unwrap().loaded(
        "",
        &serde_json::json!({"ok": true, "entries": [{"path": "Photos", "size": 10}]}),
    );
    h.run();
    h.get_by_label("Availability").click();
    h.run();
    h.get_by_label("Make always available locally").click();
    h.run();
    assert!(sent(h).contains(&Request::SetPinState {
        path: format!("{}/Photos", local.trim_end_matches('/')),
        state: PinStateArg::AlwaysLocal
    }));

    // the folder wizard's checkbox and its question
    h.get_by_label("Add Folder Sync Connection").click();
    h.run();
    if let Some(Dialog::FolderWizard(w)) = &mut h.state_mut().dialog {
        w.local = format!("{local}new");
        w.page = nc_gui::folder_wizard::Page::Selective;
    }
    // the selective sync tree spins while it waits for the listing
    h.run_steps(3);
    h.get_by_label("Use virtual files instead of downloading content immediately (experimental)")
        .click();
    h.run_steps(3);
    h.get_by_label("Enable experimental feature?");
    h.get_by_label("Enable experimental placeholder mode")
        .click();
    h.run_steps(3);
    sent(h);
    h.get_by_label("Done").click();
    h.run_steps(3);
    let added = sent(h);
    assert!(
        added.iter().any(|r| matches!(
            r,
            Request::AddFolder {
                virtual_files: true,
                ..
            }
        )),
        "{added:?}"
    );
    h.state_mut().dialog = None;
    h.run();
    h.get_by_label("General").click();
    h.run();
}

/// The share dialog, opened from a server activity about a synced file
/// (`ShowFileDetailsRole`): `share-info`, the share list, a new link.
fn share_dialog(h: &mut Harness<'_, App>, root: &std::path::Path) {
    use nc_gui::app::Dialog;
    use nc_gui::share::Tag;
    use serde_json::json;
    let activity = json!({"ok": true, "data": {"ocs": {"data": [{
        "activity_id": 5,
        "subject": "You changed a.txt",
        "object_type": "files",
        "object_name": "/a.txt",
        "type": "file_changed",
        "datetime": "2026-12-13T10:00:00+00:00",
    }]}}});
    h.state_mut()
        .answer_for_test(Call::Activity("0".into()), activity);
    h.run();
    std::mem::take(&mut h.state_mut().sent);
    h.get_by_label("Share…").click();
    h.run_steps(3);
    let path = root.join("a.txt").to_string_lossy().into_owned();
    assert!(
        h.state()
            .sent
            .contains(&Request::ShareInfo { path: path.clone() }),
        "{:?}",
        h.state().sent
    );
    let id = match &h.state().dialog {
        Some(Dialog::Share(d)) => d.id,
        _ => panic!("no share dialog"),
    };
    h.get_by_label("Fetching sharing information…");
    h.state_mut().answer_for_test(
        Call::ShareInfo(id),
        json!({
            "ok": true,
            "account": "0",
            "account_url": "https://cloud.example.org",
            "dav_user": "alice",
            "local_path": path,
            "share_path": "/a.txt",
            "max_sharing_permissions": 31,
            "shared_item_type": "file",
            "file_id": "42",
            "private_link_url": "https://cloud.example.org/index.php/f/42",
            "capabilities": {"valid": true, "api": true, "public_link": true, "default_permissions": 31},
        }),
    );
    h.run_steps(3);
    let ocs: Vec<(String, String)> = std::mem::take(&mut h.state_mut().sent)
        .into_iter()
        .filter_map(|r| match r {
            Request::Ocs { method, path, .. } => Some((method, path)),
            _ => None,
        })
        .collect();
    assert_eq!(
        ocs,
        [
            (
                "GET".to_owned(),
                "ocs/v2.php/apps/files_sharing/api/v1/shares?path=%2Fa.txt&reshares=true"
                    .to_owned()
            ),
            (
                "GET".to_owned(),
                "ocs/v2.php/apps/files_sharing/api/v1/shares?path=%2Fa.txt&shared_with_me=true"
                    .to_owned()
            ),
        ]
    );
    let empty = json!({"ok": true, "data": {"ocs": {"data": []}}});
    h.state_mut()
        .answer_for_test(Call::Share(id, Tag::Shares), empty.clone());
    h.state_mut()
        .answer_for_test(Call::Share(id, Tag::SharedWithMe), empty);
    h.run();
    h.get_by_label("Internal link");
    h.get_by_label("Link share");
    h.get_by_label("Create link").click();
    h.run();
    let created = std::mem::take(&mut h.state_mut().sent);
    assert!(
        created
            .iter()
            .any(|r| matches!(r, Request::Ocs { method, body: Some(b), .. }
            if method == "POST" && b["shareType"] == 3 && b["path"] == "/a.txt")),
        "{created:?}"
    );
    h.state_mut().answer_for_test(
        Call::Share(id, Tag::LinkCreated),
        json!({"ok": true, "data": {"ocs": {"data": {
            "id": "7", "share_type": 3, "uid_owner": "alice", "uid_file_owner": "alice",
            "path": "/a.txt", "permissions": 1, "token": "abc", "label": "",
            "url": "https://cloud.example.org/s/abc",
        }}}}),
    );
    h.run();
    h.get_by_label("Share link");
    assert!(h.query_by_label("Create link").is_none());
    h.get_by_label("Details").click();
    h.run();
    h.get_by_label("Allow editing");
    h.get_by_label("Delete link");
    h.get_by_label("Close").click();
    h.run();
    assert!(h.state().dialog.is_none());
}

/// The unified search page: providers, a debounced search, a provider's
/// detail view with its next page, and a type filter.
fn search_page(h: &mut Harness<'_, App>) {
    use serde_json::json;
    std::mem::take(&mut h.state_mut().sent);
    h.state_mut().open_search();
    h.run();
    let ocs_paths = |h: &mut Harness<'_, App>| -> Vec<String> {
        std::mem::take(&mut h.state_mut().sent)
            .into_iter()
            .filter_map(|r| match r {
                Request::Ocs { path, .. } => Some(path),
                _ => None,
            })
            .collect()
    };
    assert_eq!(ocs_paths(h), ["ocs/v2.php/search/providers"]);
    let generation = h.state().search.as_ref().unwrap().generation;
    let filters = json!({"term": {}, "since": {}, "until": {}, "person": {}});
    h.state_mut().answer_for_test(
        Call::Search(generation, 1),
        json!({"ok": true, "data": {"ocs": {"data": [
            {"id": "files", "name": "Files", "order": 5, "filters": filters},
            {"id": "talk-message", "name": "Messages", "order": -2, "filters": filters},
        ]}}}),
    );
    h.run();
    h.get_by_label("Start typing to search the server.");
    h.get_by_label("Search terms").click();
    h.run();
    h.get_by_label("Search terms").type_text("notes");
    h.run_steps(3);
    // The 300 ms edit debounce.
    std::thread::sleep(std::time::Duration::from_millis(350));
    h.run_steps(3);
    let searches = ocs_paths(h);
    assert_eq!(
        searches,
        [
            "ocs/v2.php/search/providers/talk-message/search?term=notes&limit=10",
            "ocs/v2.php/search/providers/files/search?term=notes&limit=10",
        ]
    );
    let entry = |i: usize| {
        json!({"title": format!("notes-{i}.md"), "subline": "/Documents",
            "resourceUrl": format!("/index.php/f/{i}"), "icon": "icon-folder"})
    };
    let files: Vec<_> = (0..4).map(entry).collect();
    h.state_mut().answer_for_test(
        Call::Search(generation, 3),
        json!({"ok": true, "data": {"ocs": {"data": {
            "name": "Files", "isPaginated": true, "cursor": 4, "entries": files}}}}),
    );
    h.state_mut().answer_for_test(
        Call::Search(generation, 2),
        json!({"ok": true, "data": {"ocs": {"data": {
            "name": "Messages", "isPaginated": false, "cursor": null, "entries": []}}}}),
    );
    h.run_steps(3);
    h.get_by_label("Files");
    h.get_by_label("notes-0.md");
    assert!(
        h.query_by_label("notes-3.md").is_none(),
        "three rows per provider"
    );
    h.get_by_label("3 results");
    h.get_by_label("Show more").click();
    h.run();
    h.get_by_label("notes-3.md");
    h.get_by_label("Load more results").click();
    h.run_steps(3);
    assert_eq!(
        ocs_paths(h),
        ["ocs/v2.php/search/providers/files/search?term=notes&limit=10&cursor=4"]
    );
    h.state_mut().answer_for_test(
        Call::Search(generation, 4),
        json!({"ok": true, "data": {"ocs": {"data": {
            "name": "Files", "isPaginated": true, "cursor": null, "entries": [entry(4)]}}}}),
    );
    h.run();
    h.get_by_label("notes-4.md");
    assert!(h.query_by_label("Load more results").is_none());
    h.get_by_label("All results").click();
    h.run();
    assert!(h.query_by_label("notes-3.md").is_none());
    // A type filter starts the search again, for Files only.
    h.get_by_label("Types").click();
    h.run();
    h.get_by_label("Messages").click();
    h.run_steps(3);
    h.get_by_label("Messages ×").click();
    h.run_steps(3);
    assert!(h.query_by_label("Messages ×").is_none());
    let row = &h.state().search.as_ref().unwrap().model.results();
    assert!(
        row.is_empty(),
        "the results are cleared until the new search"
    );
}

/// The account page's status and the user status window: the online
/// status is sent at once, a custom message with its clear time on
/// "Set status message", which closes the window.
fn user_status(h: &mut Harness<'_, App>) {
    use nc_gui::app::Dialog;
    use serde_json::json;
    std::mem::take(&mut h.state_mut().sent);
    h.state_mut().page = Page::Account("0".into());
    h.run();
    h.get_by_label("Online");
    h.get_by_label("Set status…").click();
    h.run_steps(3);
    let ocs = |h: &mut Harness<'_, App>| -> Vec<(String, String, Option<serde_json::Value>)> {
        std::mem::take(&mut h.state_mut().sent)
            .into_iter()
            .filter_map(|r| match r {
                Request::Ocs {
                    method, path, body, ..
                } => Some((method, path, body)),
                _ => None,
            })
            .collect()
    };
    let base = "ocs/v2.php/apps/user_status/api/v1";
    assert_eq!(
        ocs(h),
        [
            ("GET".into(), format!("{base}/user_status"), None),
            ("GET".into(), format!("{base}/predefined_statuses"), None),
        ]
    );
    h.state_mut().answer_for_test(
        Call::UserStatusOp("0".into(), 1),
        json!({"ok": true, "data": {"ocs": {"data": {"status": "online", "message": null}}}}),
    );
    h.state_mut().answer_for_test(
        Call::UserStatusOp("0".into(), 2),
        json!({"ok": true, "data": {"ocs": {"data": [
            {"id": "meeting", "icon": "", "message": "In a meeting", "clearAt": {"type": "period", "time": 3600}}
        ]}}}),
    );
    h.run();
    h.get_by_label("In a meeting — 1 hour(s)");
    h.get_by_label("Away").click();
    h.run();
    // As upstream, the whole status goes: the online status and the
    // (empty) message.
    let sent = ocs(h);
    assert_eq!(sent[0].1, format!("{base}/user_status/status"));
    assert_eq!(sent[0].2, Some(json!({"statusType": "away"})));
    assert_eq!(sent[1].1, format!("{base}/user_status/message/custom"));
    h.state_mut().answer_for_test(
        Call::UserStatusOp("0".into(), 3),
        json!({"ok": true, "data": {"ocs": {"data": {"status": "away"}}}}),
    );
    h.state_mut().answer_for_test(
        Call::UserStatusOp("0".into(), 4),
        json!({"ok": true, "data": {"ocs": {"data": {}}}}),
    );
    h.run();
    // The message is fetched again.
    assert_eq!(ocs(h)[0].1, format!("{base}/user_status"));
    h.state_mut().answer_for_test(
        Call::UserStatusOp("0".into(), 5),
        json!({"ok": true, "data": {"ocs": {"data": {"status": "away"}}}}),
    );
    h.run();
    assert!(matches!(h.state().dialog, Some(Dialog::UserStatus(_))));
    h.get_by_label("Message").click();
    h.run();
    h.get_by_label("Message").type_text("Writing docs");
    h.run();
    h.get_by_label("Clear status after").click();
    h.run();
    h.get_by_label("30 minutes").click();
    h.run();
    h.get_by_label("Set status message").click();
    h.run();
    let sent = ocs(h);
    // The custom message (the PUT of the online status ran before).
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].1, format!("{base}/user_status/message/custom"));
    let body = sent[0].2.clone().unwrap();
    assert_eq!(body["message"], "Writing docs");
    assert_eq!(body["statusIcon"], serde_json::Value::Null);
    assert!(body["clearAt"].as_i64().unwrap() > 1_700_000_000);
    h.state_mut().answer_for_test(
        Call::UserStatusOp("0".into(), 6),
        json!({"ok": true, "data": {"ocs": {"data": {}}}}),
    );
    h.run();
    assert!(h.state().dialog.is_none());
    h.get_by_label("Away — Writing docs");
}

/// The first-start import from the official client
/// (`restoreFromLegacySettings`): asked before the account wizard, one
/// `take-over` per selected folder, offered once.
#[test]
fn first_start_import_from_the_official_client() {
    use nc_gui::app::Dialog;
    use serde_json::json;
    let mut h = Harness::builder()
        .with_size(egui::vec2(640.0, 720.0))
        .build_ui_state(
            |ui, app: &mut App| app.draw(ui),
            App::for_test(Snapshot::default()),
        );
    h.run();
    std::mem::take(&mut h.state_mut().sent);
    h.state_mut().first_start_for_test();
    assert_eq!(h.state().sent, vec![Request::OfficialFolders]);
    assert!(h.state().dialog.is_none(), "no wizard while it asks");
    let folder = |alias: &str, local: &str, label: &str| {
        json!({"alias": alias, "local_path": local, "remote_path": "/", "virtual_files_mode": "off",
               "account_url": "https://cloud.example.com", "user": "alice", "account_label": label})
    };
    h.state_mut().answer_for_test(
        Call::OfficialFolders,
        json!({"ok": true, "running": [4242], "folders": [
            folder("1", "/home/alice/Nextcloud/", "Alice - https://cloud.example.com"),
            folder("2", "/home/alice/Work/", "Alice - https://cloud.example.com"),
            folder("3", "/home/alice/Other/", "Bob - https://other.example.org"),
        ]}),
    );
    h.run();
    h.get_by_label("Select the folders to import from the official client's configuration:");
    h.get_by_label("Alice - https://cloud.example.com");
    h.get_by_label("Bob - https://other.example.org");
    h.get_by_label_contains("The official Nextcloud client is running");
    // the official client still runs: no import
    {
        use egui_kittest::kittest::NodeT as _;
        assert!(h.get_by_label("Import").accesskit_node().is_disabled());
    }
    h.get_by_label("Check again").click();
    h.run();
    h.state_mut().answer_for_test(
        Call::OfficialFolders,
        json!({"ok": true, "running": [], "folders": []}),
    );
    h.run();
    assert!(h.query_by_label_contains("is running").is_none());
    h.get_by_label("/home/alice/Other (server folder /)")
        .click();
    h.run();
    std::mem::take(&mut h.state_mut().sent);
    h.get_by_label("Import").click();
    h.run();
    assert_eq!(
        h.state().sent,
        vec![
            Request::TakeOver { folder: "1".into() },
            Request::TakeOver { folder: "2".into() }
        ]
    );
    h.state_mut().answer_for_test(
        Call::TakeOver("1".into()),
        json!({"ok": true, "folder": "1", "account": "0", "credentials": "official-client"}),
    );
    h.run();
    assert!(
        matches!(h.state().dialog, Some(Dialog::LegacyImport(_))),
        "one still running"
    );
    h.state_mut().answer_for_test(
        Call::TakeOver("2".into()),
        json!({"ok": true, "folder": "2", "account": "0", "credentials": "missing"}),
    );
    h.run();
    assert!(h.state().dialog.is_none());
    assert!(h.state().prefs.legacy_import_asked);
    assert_eq!(
        h.state().info.as_deref(),
        Some(
            "2 folder(s) imported from the official client. Its app password was not found: log in again from the account page."
        )
    );
    // offered once: the next first start goes to the wizard
    std::mem::take(&mut h.state_mut().sent);
    h.state_mut().first_start_for_test();
    assert!(h.state().sent.is_empty());

    // a refused takeover stays in the dialog with its reason
    let mut h = Harness::builder()
        .with_size(egui::vec2(640.0, 720.0))
        .build_ui_state(
            |ui, app: &mut App| app.draw(ui),
            App::for_test(Snapshot::default()),
        );
    h.state_mut().answer_for_test(
        Call::OfficialFolders,
        json!({"ok": true, "running": [], "folders": [folder("1", "/home/alice/Nextcloud/", "Alice - https://cloud.example.com")]}),
    );
    h.run();
    h.get_by_label(
        "A folder was detected from the official Nextcloud desktop client.\nShould it be imported?",
    );
    h.get_by_label("Import").click();
    h.run();
    h.state_mut().answer_for_test(
        Call::TakeOver("1".into()),
        json!({"ok": false, "error": "our configuration already has a folder for /home/alice/Nextcloud/"}),
    );
    h.run();
    h.get_by_label("our configuration already has a folder for /home/alice/Nextcloud/");
    h.get_by_label("Skip").click();
    h.run();
    assert!(h.state().dialog.is_none());
}

/// `CaseClashFilenameDialog`: a case clash reported by the sync opens the
/// dialog from its row; the daemon's solver checks the permissions, then
/// renames the server's copy.
fn case_clash_dialog(h: &mut Harness<'_, App>, ctx: &egui::Context, root: &std::path::Path) {
    // the file the system kept and the case-clash copy of the other one
    std::fs::write(root.join("Clash.txt"), "kept").unwrap();
    let copy = "clash (case clash from 2026-12-14 101500).txt";
    std::fs::write(root.join(copy), "incoming").unwrap();
    h.state_mut().apply_event(
        ctx,
        UiEvent::ItemCompleted {
            folder: "1".into(),
            item: nc_daemon::ui_event::CompletedItem {
                file: "clash.txt".into(),
                rename_target: String::new(),
                instruction: "CSYNC_INSTRUCTION_CASE_CLASH_CONFLICT".into(),
                direction: "Down".into(),
                status: "FileNameClash".into(),
                error_string: "case clash".into(),
                size: 8,
                category: "NoError".into(),
            },
        },
    );
    h.run();
    std::mem::take(&mut h.state_mut().sent);
    h.get_by_label("Rename").click();
    h.run_steps(3);
    let check = Request::CaseClashCheck {
        folder: "1".into(),
        file: "clash.txt".into(),
    };
    assert!(h.state().sent.contains(&check), "{:?}", h.state().sent);
    h.get_by_label_contains("could not be synced because of a case clash conflict");
    h.state_mut().answer_for_test(
        Call::CaseClashCheck("1".into(), "clash.txt".into()),
        serde_json::json!({"ok": true, "conflict": copy, "allowed": true, "error": ""}),
    );
    h.run();
    // both file groups: the existing file and the clashing one, under its
    // incoming name
    h.get_by_label("Clash.txt");
    h.get_by_label("Open existing file");
    h.get_by_label("Open clashing file");
    h.state_mut().rename_to("clash2.txt");
    h.run();
    std::mem::take(&mut h.state_mut().sent);
    h.get_by_label("Rename file").click();
    h.run_steps(3);
    let solve = Request::SolveCaseClash {
        folder: "1".into(),
        file: "clash.txt".into(),
        new_name: "clash2.txt".into(),
    };
    assert!(h.state().sent.contains(&solve), "{:?}", h.state().sent);
    h.state_mut().answer_for_test(
        Call::SolveCaseClash("1".into(), "clash.txt".into()),
        serde_json::json!({"ok": false, "error": "Cannot rename file because a file with the same name already exists on the server. Please pick another name."}),
    );
    h.run_steps(3);
    h.get_by_label(
        "Cannot rename file because a file with the same name already exists on the server. Please pick another name.",
    );
    h.state_mut().answer_for_test(
        Call::SolveCaseClash("1".into(), "clash.txt".into()),
        serde_json::json!({"ok": true, "path": "clash2.txt"}),
    );
    h.run();
    assert!(h.state().dialog.is_none());
    assert!(h.state().sent.contains(&Request::SyncNow {
        folder: Some("1".into())
    }));
}

/// The file managers' menu entries that the window answers: the file
/// actions window and the deletion of local changes.
fn shell_window_actions(h: &mut Harness<'_, App>, ctx: &egui::Context, root: &std::path::Path) {
    let file = root.join("a.txt").to_string_lossy().into_owned();
    std::mem::take(&mut h.state_mut().sent);
    h.state_mut().apply_event(
        ctx,
        UiEvent::ShellAction {
            action: "file-actions".into(),
            path: file.clone(),
            link: None,
            target: None,
        },
    );
    h.run_steps(3);
    assert!(
        h.state()
            .sent
            .contains(&Request::FileActions { path: file.clone() }),
        "{:?}",
        h.state().sent
    );
    h.state_mut().answer_for_test(
        Call::FileActions(file.clone()),
        serde_json::json!({"ok": true, "account": "1", "remote_folder": "https://nc.example/",
            "actions": [{"name": "Convert to board", "url": "/ocs/v2.php/apps/deck/42",
                "method": "POST", "params": [["fileId", "42"]], "icon": ""}]}),
    );
    h.run();
    h.get_by_label("File actions for a.txt");
    std::mem::take(&mut h.state_mut().sent);
    h.get_by_label("Convert to board").click();
    h.run_steps(3);
    let request = Request::Ocs {
        account: "1".into(),
        method: "POST".into(),
        path: "ocs/v2.php/apps/deck/42?fileId=42".into(),
        body: None,
    };
    assert!(h.state().sent.contains(&request), "{:?}", h.state().sent);
    h.state_mut().answer_for_test(
        Call::FileAction(file.clone(), 0),
        serde_json::json!({"ok": true, "ocs_status": 200,
            "data": {"ocs": {"data": {"tooltip": "Board created"}}}}),
    );
    h.run();
    h.get_by_label("Board created");
    h.get_by_label("Close").click();
    h.run();
    assert!(h.state().dialog.is_none());

    // "Delete local changes": confirmed, then asked of the engine
    let local_only = root.join("local only.txt");
    std::fs::write(&local_only, "x").unwrap();
    let local_only = local_only.to_string_lossy().into_owned();
    h.state_mut().apply_event(
        ctx,
        UiEvent::ShellAction {
            action: "delete-item".into(),
            path: local_only.clone(),
            link: None,
            target: None,
        },
    );
    h.run();
    h.get_by_label_contains("Do you want to delete the file \"local only.txt\" permanently?");
    std::mem::take(&mut h.state_mut().sent);
    h.get_by_label("Delete").click();
    h.run_steps(3);
    assert!(
        h.state().sent.contains(&Request::DeleteLocal {
            path: local_only.clone()
        }),
        "{:?}",
        h.state().sent
    );
}
