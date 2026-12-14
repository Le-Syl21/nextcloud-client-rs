// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

use nc_daemon::account_state::State;
use nc_daemon::sync_result::SyncStatus;
use nc_daemon::ui_event::{
    AccountSnapshot, CompletedItem, FolderSnapshot, ProgressSummary, Snapshot,
};

use super::*;

fn item(file: &str, instruction: &str, direction: &str, status: &str) -> CompletedItem {
    CompletedItem {
        file: file.to_owned(),
        rename_target: "new.txt".to_owned(),
        instruction: instruction.to_owned(),
        direction: direction.to_owned(),
        status: status.to_owned(),
        error_string: String::new(),
        size: 0,
        category: "NoError".to_owned(),
    }
}

fn folder(alias: &str, path: &str) -> FolderSnapshot {
    FolderSnapshot {
        alias: alias.to_owned(),
        account: "0".to_owned(),
        local_path: path.to_owned(),
        remote_path: "/".to_owned(),
        paused: false,
        syncing: false,
        scheduled: false,
        current: false,
        status: SyncStatus::Success,
        status_string: "Success".to_owned(),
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
    }
}

pub(super) fn model(folders: Vec<FolderSnapshot>) -> Model {
    Model::new(Snapshot {
        accounts: vec![AccountSnapshot {
            id: "0".to_owned(),
            url: "https://cloud.example.com".to_owned(),
            user: "u".to_owned(),
            display_name: "u@cloud.example.com".to_owned(),
            state: State::Connected,
            state_string: "Connected".to_owned(),
            connected: true,
            signed_out: false,
            connection_status: "Connected".to_owned(),
            errors: Vec::new(),
            server_version: "34.0.0.0".to_owned(),
            forbidden_names: Default::default(),
            user_status: Default::default(),
            assistant: false,
        }],
        folders,
    })
}

#[test]
fn result_strings_as_upstream() {
    rust_i18n::set_locale("en");
    let r = |i: &str, d: &str| result_string(&item("a", i, d, "Success"));
    assert_eq!(r("New", "Down"), "Downloaded");
    assert_eq!(r("Sync", "Up"), "Uploaded");
    assert_eq!(r("TypeChange", "None"), "Downloaded");
    assert_eq!(r("Remove", "Down"), "Deleted");
    assert_eq!(r("Rename", "Up"), "Moved to new.txt");
    assert_eq!(r("UpdateMetadata", "None"), "Updated local metadata");
    assert_eq!(r("Eval", "None"), "Unknown");
    assert!(shows_in_recents(&item("a", "New", "Down", "Success")));
    assert!(!shows_in_recents(&item("a", "New", "Down", "FileIgnored")));
    assert!(!shows_in_recents(&item("a", "None", "None", "Success")));
    assert!(!shows_in_recents(&item("a", "Eval", "None", "Success")));
}

#[test]
fn progress_messages() {
    rust_i18n::set_locale("en");
    let p = ProgressSummary {
        current_file: 3,
        total_files: 2,
        ..Default::default()
    };
    // qMax(totalFiles, currentFile)
    assert_eq!(progress_message(&p), "Syncing 3 of 3");
    let p = ProgressSummary {
        total_size: 5 * 1024 * 1024,
        ..Default::default()
    };
    assert_eq!(progress_message(&p), "Syncing 5 MB");
}

#[test]
fn views_number_folders_and_follow_their_state() {
    rust_i18n::set_locale("en");
    let mut cp = CloudProviders::default();
    let mut m = model(vec![
        folder("1", "/home/u/Nextcloud/"),
        folder("2", "/data/Work"),
    ]);
    let v = cp.views(&m, "/home/u");
    assert_eq!(v[0].object, "Folder0");
    assert_eq!(v[1].object, "Folder1");
    assert_eq!(v[0].name, "Nextcloud");
    assert_eq!(v[0].path, "/home/u/Nextcloud");
    assert_eq!(
        v[1].name,
        nc_platform::paths::to_native_separators("/data/Work")
    );
    assert_eq!(v[0].status, status::IDLE);
    assert_eq!(v[0].status_details, "Connected - Success");
    assert_eq!(v[0].url, "https://cloud.example.com");

    // Paused, syncing with progress, failed, not yet synced.
    m.snapshot.folders[0].paused = true;
    m.snapshot.folders[1].syncing = true;
    m.snapshot.folders[1].progress = Some(ProgressSummary {
        current_file: 1,
        total_files: 4,
        ..Default::default()
    });
    let v = cp.views(&m, "/home/u");
    assert_eq!(
        (v[0].status, v[0].status_details.as_str(), v[0].paused),
        (status::ERROR, "Connected - Sync paused", true)
    );
    assert_eq!(
        (v[1].status, v[1].status_details.as_str()),
        (status::SYNCING, "Connected - Syncing 1 of 4")
    );
    m.snapshot.folders[0].paused = false;
    m.snapshot.folders[0].status = SyncStatus::Error;
    m.snapshot.folders[0].status_string = "Error".to_owned();
    m.snapshot.folders[1] = folder("2", "/data/Work");
    m.snapshot.folders[1].status = SyncStatus::NotYetStarted;
    let v = cp.views(&m, "/home/u");
    assert_eq!(v[0].status, status::ERROR);
    assert_eq!(
        (v[1].status, v[1].status_details.as_str()),
        (status::SYNCING, "Connected - Syncing")
    );

    // A folder that goes keeps its number from being reused.
    m.snapshot.folders.remove(0);
    m.snapshot.folders.push(folder("3", "/data/Other"));
    let v = cp.views(&m, "/home/u");
    assert_eq!(v[0].object, "Folder1");
    assert_eq!(v[1].object, "Folder2");
}

#[test]
fn recently_changed_files() {
    rust_i18n::set_locale("en");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().into_owned();
    std::fs::write(dir.path().join("a.txt"), "x").unwrap();
    let mut cp = CloudProviders::default();
    let m = model(vec![folder("1", &root)]);
    cp.item_completed(
        "1",
        &root,
        &item("a.txt", "New", "Down", "Success"),
        "10:05",
    );
    cp.item_completed(
        "1",
        &root,
        &item("gone.txt", "Remove", "Down", "Success"),
        "10:06",
    );
    cp.item_completed(
        "1",
        &root,
        &item("x", "New", "Down", "FileIgnored"),
        "10:07",
    );
    let v = cp.views(&m, "/home/u");
    assert_eq!(
        v[0].recent,
        vec![
            (
                "a.txt (Downloaded, 10:05)".to_owned(),
                format!("{root}/a.txt")
            ),
            ("gone.txt (Deleted, 10:06)".to_owned(), String::new()),
        ]
    );
    for i in 0..10 {
        cp.item_completed(
            "1",
            &root,
            &item("a.txt", "Sync", "Up", "Success"),
            &format!("11:{i:02}"),
        );
    }
    let v = cp.views(&m, "/home/u");
    assert_eq!(v[0].recent.len(), 6);
    assert_eq!(v[0].recent[5].0, "a.txt (Uploaded, 11:09)");

    // The menu lists them with the showfile action.
    let menu = menus(&v[0].recent);
    assert_eq!(menu.len(), 7);
    assert_eq!(menu[RECENT_MENU as usize].len(), 6);
    assert_eq!(
        menu[RECENT_MENU as usize][0],
        MenuItem::Item {
            label: "a.txt (Uploaded, 11:04)".to_owned(),
            action: Some("cloudprovider.showfile".to_owned()),
            target: Some(format!("{root}/a.txt")),
        }
    );
    let empty = menus(&[]);
    assert_eq!(
        empty[RECENT_MENU as usize],
        vec![MenuItem::Item {
            label: "No recently changed files".to_owned(),
            action: None,
            target: None
        }]
    );
    assert_eq!(
        empty[3],
        vec![MenuItem::Submenu(
            "Recently changed".to_owned(),
            RECENT_MENU
        )]
    );
    assert_eq!(empty[1].len(), 1);
    assert_eq!(empty[6].len(), 4);
}

#[test]
fn actions_ask_the_application() {
    let mut cp = CloudProviders::default();
    let v = cp
        .views(&model(vec![folder("1", "/home/u/Nextcloud")]), "/home/u")
        .remove(0);
    assert_eq!(action_for("openmaindialog", None, &v), Some(Action::Open));
    assert_eq!(action_for("opensettings", None, &v), Some(Action::Settings));
    assert_eq!(
        action_for("openwebsite", None, &v),
        Some(Action::OpenLink("https://cloud.example.com".to_owned()))
    );
    assert_eq!(
        action_for("openfolder", None, &v),
        Some(Action::OpenFolder("1".to_owned()))
    );
    assert_eq!(
        action_for("showfile", Some("/home/u/Nextcloud/a.txt"), &v),
        Some(Action::ShowFile("/home/u/Nextcloud/a.txt".to_owned()))
    );
    // A gone file has no path: nothing to show.
    assert_eq!(action_for("showfile", Some(""), &v), None);
    assert_eq!(
        action_for("logout", None, &v),
        Some(Action::LogOut("0".to_owned()))
    );
    assert_eq!(action_for("quit", None, &v), Some(Action::Quit));
    assert_eq!(
        action_for("pause", None, &v),
        Some(Action::SetFolderPaused("1".to_owned(), true))
    );
    assert_eq!(action_for("nope", None, &v), None);
    for (name, _) in ACTIONS {
        if *name != "showfile" {
            assert!(action_for(name, None, &v).is_some(), "{name}");
        }
    }
}
