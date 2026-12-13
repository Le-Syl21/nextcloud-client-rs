// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

/// A GitHub answer: newest first, a draft, a pre-release and releases.
const RELEASES: &str = r#"[
  {"tag_name": "v0.3.0", "draft": true, "prerelease": false, "html_url": "https://x/draft"},
  {"tag_name": "v0.2.0-beta.1", "draft": false, "prerelease": true, "html_url": "https://x/b1"},
  {"tag_name": "v0.1.1", "draft": false, "prerelease": false, "html_url": "https://x/011"},
  {"tag_name": "v0.1.0", "draft": false, "prerelease": false, "html_url": "https://x/010"},
  {"tag_name": "v0.1.0-beta.6", "draft": false, "prerelease": true, "html_url": "https://x/b6"},
  {"tag_name": "not-a-version", "draft": false, "prerelease": false, "html_url": "https://x/no"}
]"#;

#[test]
fn update_check_allowed_as_upstream() {
    // testupdater.cpp testUpdateCheckGating: (userInitiated, skip, auto)
    let rows = [
        ("skip blocks a user check", true, true, true, false),
        ("skip blocks a background check", false, true, true, false),
        ("user check allowed with auto off", true, false, false, true),
        ("user check allowed with auto on", true, false, true, true),
        ("background allowed with auto on", false, false, true, true),
        (
            "background blocked with auto off",
            false,
            false,
            false,
            false,
        ),
    ];
    for (name, user, skip, auto, allowed) in rows {
        assert_eq!(update_check_allowed(user, skip, auto), allowed, "{name}");
    }
}

#[test]
fn newer_release_by_channel() {
    let info = |v: &str, w: &str| {
        Some(UpdateInfo {
            version: v.to_owned(),
            web: w.to_owned(),
        })
    };
    assert_eq!(
        newer_release(RELEASES, "stable", "0.1.0-beta.6").unwrap(),
        info("0.1.1", "https://x/011")
    );
    assert_eq!(
        newer_release(RELEASES, "beta", "0.1.0-beta.6").unwrap(),
        info("0.2.0-beta.1", "https://x/b1")
    );
    assert_eq!(newer_release(RELEASES, "stable", "0.1.1").unwrap(), None);
    assert_eq!(newer_release(RELEASES, "beta", "0.2.0").unwrap(), None);
    // A pre-release is older than its release.
    assert_eq!(
        newer_release(RELEASES, "beta", "0.1.0").unwrap(),
        info("0.2.0-beta.1", "https://x/b1")
    );
    assert!(newer_release("<html>", "stable", "0.1.0").is_err());
    assert_eq!(newer_release("[]", "stable", "0.1.0").unwrap(), None);
}

#[test]
fn scheduler_checks_at_start_then_every_interval() {
    rust_i18n::set_locale("en");
    let t0 = Instant::now();
    let s = UpdaterSettings {
        update_check_interval: Duration::from_secs(600),
        ..Default::default()
    };
    let mut u = Updater::new(t0, "0.1.0");
    assert_eq!(u.state(), DownloadState::Unknown);
    assert_eq!(
        u.status_string(),
        "Update status is unknown: Did not check for new updates."
    );
    assert!(!u.tick(t0 + Duration::from_secs(2), &s));
    assert!(u.tick(t0 + Duration::from_secs(3), &s));
    assert_eq!(u.state(), DownloadState::CheckingServer);
    assert_eq!(u.status_string(), "Checking update server …");
    assert_eq!(u.next_deadline(), t0 + Duration::from_secs(603));
    assert_eq!(
        u.on_reply(Ok(RELEASES.replace("v0.1.1", "v0.0.9")), "stable"),
        None
    );
    assert_eq!(u.state(), DownloadState::UpToDate);
    assert_eq!(
        u.status_string(),
        "No updates available. Your installation is the latest version."
    );

    // The next one finds an update: announced once.
    assert!(!u.tick(t0 + Duration::from_secs(602), &s));
    assert!(u.tick(t0 + Duration::from_secs(603), &s));
    let a = u.on_reply(Ok(RELEASES.to_owned()), "stable").unwrap();
    assert_eq!(a.title, "Update Check");
    assert_eq!(a.url, "https://x/011");
    assert_eq!(
        a.message,
        "New 0.1.1 is available. Please open https://x/011 to download the update."
    );
    assert_eq!(u.state(), DownloadState::UpdateOnlyAvailableThroughSystem);
    // No more background checks once known; by hand, the check goes
    // through CheckingServer, so the update is announced again (upstream).
    assert!(!u.tick(t0 + Duration::from_secs(1203), &s));
    assert!(u.check_now(&s));
    assert!(u.on_reply(Ok(RELEASES.to_owned()), "stable").is_some());

    // Errors: "Could not check for new updates."
    assert!(u.check_now(&s));
    assert!(!u.check_now(&s), "one check at a time");
    assert_eq!(u.on_reply(Err("timeout".to_owned()), "stable"), None);
    assert_eq!(u.state(), DownloadState::DownloadTimedOut);
    assert_eq!(u.status_string(), "Could not check for new updates.");
}

#[test]
fn settings_stop_the_checks() {
    let t0 = Instant::now();
    let mut u = Updater::new(t0, "0.1.0");
    let no_auto = UpdaterSettings {
        auto_update_check: false,
        ..Default::default()
    };
    assert!(!u.tick(t0 + Duration::from_secs(3), &no_auto));
    // the timer goes on
    assert_eq!(u.next_deadline(), t0 + Duration::from_secs(3 + 36_000));
    assert!(u.check_now(&no_auto), "by hand it is allowed");
    let skip = UpdaterSettings {
        skip_update_check: true,
        ..Default::default()
    };
    let mut u = Updater::new(t0, "0.1.0");
    assert!(!u.tick(t0 + Duration::from_secs(3), &skip));
    assert!(!u.check_now(&skip));
    let v = serde_json::json!({"skipUpdateCheck": true, "autoUpdateCheck": false,
        "updateCheckInterval": 300_000, "updateChannel": "beta"});
    assert_eq!(
        UpdaterSettings::from_settings(&v),
        UpdaterSettings {
            skip_update_check: true,
            auto_update_check: false,
            update_check_interval: Duration::from_secs(300),
            channel: "beta".to_owned(),
        }
    );
}

/// The real GitHub answer (`NCRS_UPDATER_LIVE=1`): it parses, and the
/// newest pre-release of the beta channel is at least the running one.
#[test]
fn live_github_releases() {
    if std::env::var_os("NCRS_UPDATER_LIVE").is_none() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    fetch(move |r| tx.send(r).unwrap());
    let body = rx.recv_timeout(Duration::from_secs(40)).unwrap().unwrap();
    let older = newer_release(&body, "beta", "0.0.1-alpha")
        .unwrap()
        .unwrap();
    eprintln!("newest for 0.0.1-alpha on beta: {older:?}");
    assert!(
        older
            .web
            .starts_with("https://github.com/Le-Syl21/nextcloud-client-rs/releases/tag/")
    );
    let current = newer_release(&body, "beta", env!("CARGO_PKG_VERSION")).unwrap();
    eprintln!("newer than {}: {current:?}", env!("CARGO_PKG_VERSION"));
}
