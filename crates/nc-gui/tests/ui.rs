// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The window, driven without a display (egui_kittest). One test: the
//! interface language is process-wide.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use nc_daemon::account_state::State;
use nc_daemon::sync_result::SyncStatus;
use nc_daemon::ui_event::{AccountSnapshot, FolderSnapshot, Snapshot, UiEvent};
use nc_gui::app::{App, Page};
use nc_gui::theme::Theme;

fn snapshot() -> Snapshot {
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
        }],
        folders: vec![FolderSnapshot {
            alias: "1".into(),
            account: "0".into(),
            local_path: "/home/alice/Nextcloud/".into(),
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
        }],
    }
}

#[test]
fn window_pages_dialogs_theme_and_language() {
    let mut h = Harness::builder()
        .with_size(egui::vec2(640.0, 720.0))
        .build_ui_state(|ui, app: &mut App| app.draw(ui), App::for_test(snapshot()));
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
