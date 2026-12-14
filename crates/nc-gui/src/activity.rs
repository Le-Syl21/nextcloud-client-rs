// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The Activities list (`ActivityListModel`, plan §3.3): the local sync
//! problems (errors, conflicts, invalid and clashing names) from the
//! engine's events, and per account the server notifications (OCS
//! `apps/notifications/api/v2/notifications`) and the server activity (OCS
//! `apps/activity/api/v2/activity`), fetched through the engine's `ocs`
//! request. Also the navigation apps of the tray menu and the quota.

use std::collections::{BTreeSet, HashMap, VecDeque};

use nc_daemon::ui_event::CompletedItem;
use serde_json::Value;

/// How many local items are kept (upstream: `MaxActivitiesDays`-bound;
/// a fixed count here).
pub const MAX_LOCAL: usize = 200;

/// The OCS paths.
pub const NOTIFICATIONS: &str = "ocs/v2.php/apps/notifications/api/v2/notifications";
pub const ACTIVITY: &str = "ocs/v2.php/apps/activity/api/v2/activity?limit=50";
pub const APPS: &str = "ocs/v2.php/core/navigation/apps?absolute=true";
pub const USER: &str = "ocs/v1.php/cloud/user";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    SyncError,
    /// An item left out with a reason (`FileIgnored` with an error string,
    /// `SoftError`, `FileLocked`, `Restoration`): listed, no notification.
    NotSynced,
    Conflict,
    /// A name this system refuses (`FileNameInvalid`).
    InvalidName,
    /// A name the server refuses (`FileNameInvalidOnServer`).
    InvalidNameOnServer,
    CaseClash,
    Notification,
    Activity,
}

/// A server-defined action of a notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    pub label: String,
    pub link: String,
    /// GET (open in the browser), POST, DELETE, PUT (OCS call).
    pub verb: String,
    pub primary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub kind: Kind,
    pub account: String,
    /// The folder alias of a local item.
    pub folder: String,
    pub subject: String,
    pub message: String,
    /// Seconds since the epoch.
    pub time: i64,
    /// A link to open (server items).
    pub link: String,
    /// The file, relative to the folder (local items).
    pub file: String,
    pub actions: Vec<Action>,
    /// The notification id (to dismiss it).
    pub id: i64,
    /// The server asked not to show a desktop notification.
    pub quiet: bool,
    /// The activity's `object_type` (`files` for a file).
    pub object_type: String,
    /// The activity's `type` (`file_deleted`, …).
    pub file_action: String,
    /// A Talk notification's conversation (`chat`, `call`, `room`).
    pub talk: Option<crate::talk::TalkData>,
}

impl Item {
    fn local(kind: Kind, account: &str, folder: &str, file: &str, message: String) -> Self {
        Self {
            kind,
            account: account.to_owned(),
            folder: folder.to_owned(),
            subject: file.to_owned(),
            message,
            time: now(),
            link: String::new(),
            file: file.to_owned(),
            actions: Vec::new(),
            id: 0,
            quiet: false,
            object_type: String::new(),
            file_action: String::new(),
            talk: None,
        }
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// An ISO 8601 date of the OCS answers (`2026-12-09T22:10:03+00:00`) to
/// seconds since the epoch.
pub fn parse_time(s: &str) -> i64 {
    s.parse::<jiff::Timestamp>()
        .map(|t| t.as_second())
        .unwrap_or_else(|_| now())
}

/// "5 minutes ago" (`Utility::timeAgoInWords`), in the current language.
pub fn time_ago(time: i64, now: i64) -> String {
    let secs = (now - time).max(0);
    let (n, one, many) = if secs < 60 {
        return rust_i18n::t!("time_now").into_owned();
    } else if secs < 3600 {
        (secs / 60, "time_minute", "time_minutes")
    } else if secs < 86_400 {
        (secs / 3600, "time_hour", "time_hours")
    } else {
        (secs / 86_400, "time_day", "time_days")
    };
    if n == 1 {
        rust_i18n::t!(one).into_owned()
    } else {
        rust_i18n::t!(many, n = n).into_owned()
    }
}

/// The local item of a finished sync item, for the problems only
/// (`ActivityListModel::addErrorToActivityList`).
pub fn from_completed(account: &str, folder: &str, item: &CompletedItem) -> Option<Item> {
    let kind = match item.status.as_str() {
        "Conflict" => Kind::Conflict,
        "FileNameInvalid" => Kind::InvalidName,
        "FileNameInvalidOnServer" => Kind::InvalidNameOnServer,
        "FileNameClash" => Kind::CaseClash,
        "FatalError" | "NormalError" | "DetailError" | "BlacklistedError" => Kind::SyncError,
        // User::slotItemCompleted: every other status but NoStatus and
        // Success goes to the activity list, an ignored item only with its
        // reason ("Symbolic links are not supported in syncing.", "File is
        // listed on the ignore list.", ...).
        "SoftError" | "FileLocked" | "Restoration" => Kind::NotSynced,
        "FileIgnored" if !item.error_string.is_empty() => Kind::NotSynced,
        _ => return None,
    };
    let message = if item.error_string.is_empty() {
        item.status.clone()
    } else {
        item.error_string.clone()
    };
    Some(Item::local(kind, account, folder, &item.file, message))
}

/// `FolderMan::findFileInLocalFolders(relPath, account)`: the local copies
/// of a server path (from the user's root) in the folders of an account.
pub fn find_file_in_local_folders(
    folders: &[nc_daemon::ui_event::FolderSnapshot],
    account: &str,
    rel_path: &str,
) -> Vec<std::path::PathBuf> {
    // We'll be comparing against Folder::remotePath which always starts with /
    let server_path = if rel_path.starts_with('/') {
        rel_path.to_owned()
    } else {
        format!("/{rel_path}")
    };
    folders
        .iter()
        .filter(|f| f.account == account)
        .filter_map(|f| {
            let remote = if f.remote_path.ends_with('/') {
                f.remote_path.clone()
            } else {
                format!("{}/", f.remote_path)
            };
            let rest = server_path.strip_prefix(&remote)?;
            let path = std::path::Path::new(f.local_path.trim_end_matches(['/', '\\'])).join(rest);
            path.exists().then_some(path)
        })
        .collect()
}

/// `ShowFileDetailsRole`: the local file of a server activity the share
/// dialog can open.
pub fn file_details_path(
    item: &Item,
    folders: &[nc_daemon::ui_event::FolderSnapshot],
) -> Option<std::path::PathBuf> {
    if item.kind != Kind::Activity
        || item.object_type != "files"
        || item.file_action == "file_deleted"
        || item.file.is_empty()
    {
        return None;
    }
    find_file_in_local_folders(folders, &item.account, &item.file)
        .into_iter()
        .next()
}

/// The `data` array of an OCS answer (`{"ocs":{"data":[…]}}`).
fn ocs_data(v: &Value) -> &[Value] {
    v["data"]["ocs"]["data"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn text(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_owned()
}

/// The notifications of an `ocs` answer.
pub fn parse_notifications(account: &str, v: &Value) -> Vec<Item> {
    ocs_data(v)
        .iter()
        .map(|n| {
            let mut item = notification(account, n);
            let object_type = item.object_type.clone();
            if let Some(talk) = crate::talk::talk_data(&object_type, &text(n, "object_id")) {
                let has_user = n["subjectRichParameters"].get("user").is_some();
                let primary = crate::talk::reply_is_primary(&object_type, has_user);
                let reply = Action {
                    label: rust_i18n::t!("talk_reply").into_owned(),
                    link: String::new(),
                    verb: "REPLY".to_owned(),
                    primary,
                };
                let at = if primary { 0 } else { item.actions.len() };
                item.actions.insert(at, reply);
                item.talk = Some(talk);
            }
            item
        })
        .collect()
}

fn notification(account: &str, n: &Value) -> Item {
    Item {
        kind: Kind::Notification,
        account: account.to_owned(),
        folder: String::new(),
        subject: text(n, "subject"),
        message: text(n, "message"),
        time: parse_time(&text(n, "datetime")),
        link: text(n, "link"),
        file: String::new(),
        actions: n["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| Action {
                label: text(a, "label"),
                link: text(a, "link"),
                verb: a["type"].as_str().unwrap_or("GET").to_owned(),
                primary: a["primary"] == true,
            })
            .collect(),
        id: n["notification_id"].as_i64().unwrap_or_default(),
        quiet: n["shouldNotify"] == false,
        object_type: text(n, "object_type"),
        file_action: String::new(),
        talk: None,
    }
}

/// The activities of an `ocs` answer.
pub fn parse_activities(account: &str, v: &Value) -> Vec<Item> {
    ocs_data(v)
        .iter()
        .map(|a| Item {
            kind: Kind::Activity,
            account: account.to_owned(),
            folder: String::new(),
            subject: text(a, "subject"),
            message: text(a, "message"),
            time: parse_time(&text(a, "datetime")),
            link: text(a, "link"),
            file: text(a, "object_name"),
            actions: Vec::new(),
            id: a["activity_id"].as_i64().unwrap_or_default(),
            quiet: true,
            object_type: text(a, "object_type"),
            file_action: text(a, "type"),
            talk: None,
        })
        .collect()
}

/// A navigation app of the tray's "Apps" submenu: (name, link).
pub fn parse_apps(v: &Value) -> Vec<(String, String)> {
    ocs_data(v)
        .iter()
        .filter_map(|a| {
            let name = a["name"].as_str()?;
            let href = a["href"].as_str()?;
            Some((name.to_owned(), href.to_owned()))
        })
        .collect()
}

/// The quota of `cloud/user`: (used, total) bytes, when the server has a
/// limit.
pub fn parse_quota(v: &Value) -> Option<(i64, i64)> {
    let q = &v["data"]["ocs"]["data"]["quota"];
    let used = q["used"].as_f64()? as i64;
    let total = q["total"].as_f64()? as i64;
    (total > 0 && q["quota"].as_f64().is_some_and(|l| l >= 0.0)).then_some((used, total))
}

/// The quota warning thresholds (`QuotaInfo`'s 80/90/95 %).
pub fn quota_threshold(used: i64, total: i64) -> Option<u8> {
    if total <= 0 {
        return None;
    }
    let pct = used as f64 * 100.0 / total as f64;
    [95u8, 90, 80].into_iter().find(|t| pct >= f64::from(*t))
}

/// An absolute OCS link of a notification action, relative to the account
/// URL (what the engine's `ocs` request takes); `None` for another server.
pub fn relative_ocs_link(account_url: &str, link: &str) -> Option<String> {
    let base = account_url.trim_end_matches('/');
    let rest = link.strip_prefix(base)?.trim_start_matches('/');
    rest.starts_with("ocs/").then(|| rest.to_owned())
}

/// Everything the Activities window and the tray show.
#[derive(Debug, Default)]
pub struct Activities {
    pub local: VecDeque<Item>,
    pub notifications: HashMap<String, Vec<Item>>,
    pub activities: HashMap<String, Vec<Item>>,
    pub apps: HashMap<String, Vec<(String, String)>>,
    /// The navigation apps with their id and icon (unified search).
    pub nav_apps: HashMap<String, Vec<crate::search::NavApp>>,
    /// The user status of each account (`user_status` capability).
    pub user_status: HashMap<String, crate::userstatus::UserStatus>,
    pub quota: HashMap<String, (i64, i64)>,
    /// Notification ids already shown on the desktop, per account.
    shown: HashMap<String, BTreeSet<i64>>,
    /// Quota thresholds already warned about, per account.
    warned: HashMap<String, u8>,
    /// Accounts without the notifications app (OCS 404): not asked again.
    pub no_notifications: BTreeSet<String>,
}

impl Activities {
    pub fn push_local(&mut self, item: Item) {
        // one row per file and kind: the newest
        self.local
            .retain(|i| !(i.folder == item.folder && i.file == item.file && i.kind == item.kind));
        self.local.push_front(item);
        self.local.truncate(MAX_LOCAL);
    }

    /// Forgets the local items of a file once it synced fine.
    pub fn resolved(&mut self, folder: &str, file: &str) {
        self.local
            .retain(|i| !(i.folder == folder && i.file == file && i.kind != Kind::Conflict));
    }

    /// Takes new notifications; returns those to show on the desktop
    /// (new, not quiet), like `ServerNotificationHandler` and
    /// `User::slotBuildNotificationDisplay`.
    pub fn set_notifications(&mut self, account: &str, items: Vec<Item>) -> Vec<Item> {
        let first = !self.shown.contains_key(account);
        let shown = self.shown.entry(account.to_owned()).or_default();
        let fresh: Vec<Item> = items
            .iter()
            .filter(|n| !n.quiet && !shown.contains(&n.id))
            .cloned()
            .collect();
        shown.extend(items.iter().map(|n| n.id));
        self.notifications.insert(account.to_owned(), items);
        // the notifications already there at startup are not shown again
        if first { Vec::new() } else { fresh }
    }

    pub fn dismiss(&mut self, account: &str, id: i64) {
        if let Some(list) = self.notifications.get_mut(account) {
            list.retain(|n| n.id != id);
        }
    }

    /// Records the quota; returns the threshold to warn about, once per
    /// threshold reached.
    pub fn set_quota(&mut self, account: &str, used: i64, total: i64) -> Option<u8> {
        self.quota.insert(account.to_owned(), (used, total));
        let t = quota_threshold(used, total);
        let last = self.warned.get(account).copied();
        match t {
            Some(t) if last.is_none_or(|l| t > l) => {
                self.warned.insert(account.to_owned(), t);
                Some(t)
            }
            None => {
                self.warned.remove(account);
                None
            }
            _ => None,
        }
    }

    /// The tray's recent activity of an account: up to five server
    /// activities, newest first.
    pub fn recent(&self, account: &str) -> Vec<&Item> {
        self.activities
            .get(account)
            .map(|v| v.iter().take(5).collect())
            .unwrap_or_default()
    }

    /// All the rows of the Activities window, newest first.
    pub fn rows(&self) -> Vec<&Item> {
        let mut rows: Vec<&Item> = self
            .local
            .iter()
            .chain(self.notifications.values().flatten())
            .chain(self.activities.values().flatten())
            .collect();
        rows.sort_by_key(|i| std::cmp::Reverse(i.time));
        rows
    }

    /// The local problems (the sidebar's count).
    pub fn problem_count(&self) -> usize {
        self.local.len()
    }

    pub fn forget_account(&mut self, account: &str) {
        self.local.retain(|i| i.account != account);
        self.notifications.remove(account);
        self.activities.remove(account);
        self.apps.remove(account);
        self.nav_apps.remove(account);
        self.user_status.remove(account);
        self.quota.remove(account);
        self.shown.remove(account);
        self.warned.remove(account);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wrap(data: Value) -> Value {
        json!({"ok": true, "http_status": 200, "data": {"ocs": {"meta": {}, "data": data}}})
    }

    #[test]
    fn notifications_and_desktop_gating() {
        let v = wrap(json!([
            {"notification_id": 7, "subject": "Hello", "message": "m", "link": "",
             "datetime": "2026-12-09T10:00:00+00:00", "shouldNotify": true,
             "actions": [{"label": "Accept", "link": "https://c/ocs/v2.php/x", "type": "POST", "primary": true}]},
            {"notification_id": 8, "subject": "Quiet", "datetime": "2026-12-09T10:00:00+00:00",
             "shouldNotify": false, "actions": []}
        ]));
        let items = parse_notifications("0", &v);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].actions[0].verb, "POST");
        assert_eq!(items[0].time, 1_796_810_400);
        let mut a = Activities::default();
        // already there at startup: not shown
        assert!(a.set_notifications("0", items.clone()).is_empty());
        let mut more = items.clone();
        more.push(Item {
            id: 9,
            quiet: false,
            ..items[0].clone()
        });
        let fresh = a.set_notifications("0", more);
        assert_eq!(fresh.iter().map(|i| i.id).collect::<Vec<_>>(), vec![9]);
        a.dismiss("0", 9);
        assert_eq!(a.notifications["0"].len(), 2);
    }

    #[test]
    fn local_copies_of_server_files() {
        let dir = std::env::temp_dir().join(format!("ncgui-find-{}", std::process::id()));
        let docs = dir.join("docs");
        std::fs::create_dir_all(docs.join("sub")).unwrap();
        std::fs::write(docs.join("sub/a.txt"), b"x").unwrap();
        let folder = |alias: &str, account: &str, local: &std::path::Path, remote: &str| {
            nc_daemon::ui_event::FolderSnapshot {
                alias: alias.into(),
                account: account.into(),
                local_path: format!("{}/", local.display()),
                remote_path: remote.into(),
                paused: false,
                syncing: false,
                scheduled: false,
                current: false,
                status: nc_daemon::sync_result::SyncStatus::Success,
                status_string: String::new(),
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
        };
        let folders = vec![
            folder("1", "0", &docs, "/Documents"),
            folder("2", "1", &docs, "/Documents/"),
            folder("3", "0", &dir, "/"),
        ];
        let found = find_file_in_local_folders(&folders, "0", "Documents/sub/a.txt");
        assert_eq!(found, vec![docs.join("sub/a.txt")]);
        assert!(find_file_in_local_folders(&folders, "0", "/Documents/missing").is_empty());
        let mut item = Item::local(
            Kind::Activity,
            "0",
            "",
            "/Documents/sub/a.txt",
            String::new(),
        );
        item.object_type = "files".into();
        assert_eq!(
            file_details_path(&item, &folders),
            Some(docs.join("sub/a.txt"))
        );
        item.file_action = "file_deleted".into();
        assert_eq!(file_details_path(&item, &folders), None);
        item.file_action = "file_changed".into();
        item.object_type = "calendar".into();
        assert_eq!(file_details_path(&item, &folders), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn local_items() {
        let item = |status: &str, file: &str| CompletedItem {
            file: file.into(),
            rename_target: String::new(),
            instruction: "CSYNC_INSTRUCTION_NEW".into(),
            direction: "Down".into(),
            status: status.into(),
            error_string: String::new(),
            size: 1,
            category: "NoError".into(),
        };
        assert!(from_completed("0", "1", &item("Success", "a")).is_none());
        let c = from_completed("0", "1", &item("Conflict", "a.txt")).unwrap();
        assert_eq!(c.kind, Kind::Conflict);
        let mut a = Activities::default();
        a.push_local(c.clone());
        a.push_local(c);
        a.push_local(from_completed("0", "1", &item("NormalError", "b")).unwrap());
        assert!(from_completed("0", "1", &item("FileIgnored", "c")).is_none());
        let mut ignored = item("FileIgnored", "link");
        ignored.error_string = "Symbolic links are not supported in syncing.".into();
        let i = from_completed("0", "1", &ignored).unwrap();
        assert_eq!(i.kind, Kind::NotSynced);
        assert_eq!(i.message, ignored.error_string);
        assert_eq!(
            from_completed("0", "1", &item("FileLocked", "d"))
                .unwrap()
                .kind,
            Kind::NotSynced
        );
        assert_eq!(a.local.len(), 2);
        a.resolved("1", "b");
        assert_eq!(a.local.len(), 1);
    }

    #[test]
    fn quota_apps_links() {
        let v = wrap(
            json!({"quota": {"used": 85.0, "total": 100.0, "quota": 100.0, "relative": 85.0}}),
        );
        assert_eq!(parse_quota(&v), Some((85, 100)));
        let unlimited = wrap(json!({"quota": {"used": 5, "total": 100, "quota": -3}}));
        assert_eq!(parse_quota(&unlimited), None);
        let mut a = Activities::default();
        assert_eq!(a.set_quota("0", 85, 100), Some(80));
        assert_eq!(a.set_quota("0", 86, 100), None);
        assert_eq!(a.set_quota("0", 96, 100), Some(95));
        assert_eq!(a.set_quota("0", 10, 100), None);
        assert_eq!(a.set_quota("0", 81, 100), Some(80));
        let apps = wrap(json!([{"name": "Files", "href": "https://c/apps/files/"}]));
        assert_eq!(
            parse_apps(&apps),
            vec![("Files".into(), "https://c/apps/files/".into())]
        );
        assert_eq!(
            relative_ocs_link("https://c/nc/", "https://c/nc/ocs/v2.php/apps/x/1").as_deref(),
            Some("ocs/v2.php/apps/x/1")
        );
        assert!(relative_ocs_link("https://c", "https://evil/ocs/v2.php").is_none());
    }

    #[test]
    fn ages() {
        crate::i18n::apply(Some("en"));
        assert_eq!(time_ago(100, 130), "now");
        assert_eq!(time_ago(0, 600), "10 minutes ago");
        assert_eq!(time_ago(0, 7200), "2 hours ago");
        assert_eq!(time_ago(0, 90), "1 minute ago");
    }
}
