// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The window, driven without a display (egui_kittest). One test: the
//! interface language is process-wide.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use nc_daemon::account_state::State;
use nc_daemon::sync_result::SyncStatus;
use nc_daemon::ui_event::{AccountSnapshot, FolderSnapshot, Snapshot};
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
fn window_pages_theme_and_language() {
    let mut h = Harness::builder()
        .with_size(egui::vec2(560.0, 640.0))
        .build_ui_state(|ui, app: &mut App| app.draw(ui), App::for_test(snapshot()));
    h.run();

    // the status page lists the account and its folder
    h.get_by_label("alice@cloud.example.org");
    h.get_by_label("Last sync was successful.");
    h.get_by_label("Pause");
    assert!(!h.state().has_tray());

    // settings page, dark theme
    h.get_by_label("Settings").click();
    h.run();
    assert_eq!(h.state().page, Page::Settings);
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
    h.get_by_label("Paramètres");
    h.get_by_label("État").click();
    h.run();
    h.get_by_label("Pause");
    h.get_by_label("Synchroniser");
}
