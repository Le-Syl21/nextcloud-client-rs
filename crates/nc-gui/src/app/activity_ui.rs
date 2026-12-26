// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The P6 part of the window: the server polling (notifications, activity,
//! apps, quota), the desktop notifications, the Activities page, the
//! conflict and rename dialogs, and the log section of Advanced.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use nc_daemon::control::Request;
use nc_daemon::ui_event::{ProgressPhase, UiEvent};
use rust_i18n::t;
use serde_json::Value;

use super::{App, Dialog, Page};
use crate::activity::{self, Item, Kind};
use crate::calls::{Call, error_of};
use crate::conflict::{self, Choice, Conflict};
use crate::selective::human_size;

/// `notificationRefreshInterval` (60 s, also the minimum).
const NOTIFICATION_INTERVAL: Duration = Duration::from_secs(60);
/// The server activity: every minute while the page shows, else every 10.
const ACTIVITY_VISIBLE: Duration = Duration::from_secs(60);
const ACTIVITY_HIDDEN: Duration = Duration::from_secs(600);
/// The navigation apps change rarely.
const APPS_INTERVAL: Duration = Duration::from_secs(3600);

/// When each account was last asked for what.
#[derive(Default)]
pub struct Polls {
    notifications: HashMap<String, Instant>,
    activity: HashMap<String, Instant>,
    apps: HashMap<String, Instant>,
}

fn due(map: &mut HashMap<String, Instant>, account: &str, every: Duration) -> bool {
    let now = Instant::now();
    match map.get(account) {
        Some(t) if now.duration_since(*t) < every => false,
        _ => {
            map.insert(account.to_owned(), now);
            true
        }
    }
}

/// The conflicts of one folder (`ResolveConflictsDialog`; a single one is
/// upstream's `ConflictDialog`).
pub struct ConflictsDialog {
    pub folder: String,
    pub root: PathBuf,
    pub conflicts: Vec<(Conflict, Choice)>,
    pub error: Option<String>,
}

/// A file with an invalid or clashing name (`InvalidFilenameDialog`,
/// `CaseClashFilenameDialog`).
pub struct RenameDialog {
    pub folder: String,
    pub root: PathBuf,
    pub file: String,
    pub new_name: String,
    pub case_clash: bool,
    /// `InvalidMode::ServerInvalid`: a new local file the server refuses
    /// (`FileLocation::NewLocalFile`, so no permission check).
    pub server_invalid: bool,
    /// `explanationLabel`: what the system or the server refuses.
    pub explanation: String,
    /// Waiting for the permission check or the rename.
    pub busy: bool,
    /// The server does not let the user rename the file: only Cancel is
    /// left.
    pub refused: bool,
    pub error: Option<String>,
    /// The case-clash copy (relative to the folder) the journal recorded,
    /// once the daemon answered.
    pub case_clash_copy: Option<String>,
}

/// `QSysInfo::prettyProductName()`, as far as the case-clash explanation
/// needs it.
fn os_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    }
}

/// `CaseClashFilenameDialog`'s two file groups: the existing local file
/// (`caseClashConflictFile`, the name that differs only in case) and the
/// clashing one (the case-clash copy, shown under its incoming name), each
/// with its size, modification time and an "open" link.
fn case_clash_cards(ui: &mut egui::Ui, d: &RenameDialog) {
    let incoming = d.root.join(&d.file);
    let existing = conflict::case_clash_conflict_file(&incoming);
    let clashing = d.case_clash_copy.as_ref().map(|c| d.root.join(c));
    let name_of = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    ui.columns(2, |cols| {
        let groups = [
            (existing, t!("case_clash_open_existing"), None),
            (
                clashing,
                t!("case_clash_open_clashing"),
                Some(name_of(&incoming)),
            ),
        ];
        for (col, (path, link, shown)) in cols.iter_mut().zip(groups) {
            egui::Frame::group(col.style()).show(col, |ui| {
                ui.set_width(ui.available_width());
                let Some(path) = path else {
                    ui.weak("—");
                    return;
                };
                let v = conflict::version(&path);
                ui.strong(shown.unwrap_or_else(|| name_of(&path)));
                ui.weak(format!(
                    "{} · {}",
                    human_size(v.size as i64),
                    format_time(v.modified)
                ));
                if ui.link(link).clicked() {
                    App::open_path(&path.to_string_lossy());
                }
            });
        }
    });
}

/// `explanationLabel` of `InvalidMode::ServerInvalid`: the server's
/// `forbidden_filename*` capabilities, one line per non-empty list.
pub fn server_explanation(f: &nc_daemon::ui_event::ForbiddenNames) -> String {
    let mut lines = Vec::new();
    if !f.characters.is_empty() {
        lines.push(t!("rename_forbidden_characters", list = f.characters.join(" ")).into_owned());
    }
    if !f.basenames.is_empty() {
        lines.push(t!("rename_forbidden_basenames", list = f.basenames.join(" ")).into_owned());
    }
    if !f.filenames.is_empty() {
        lines.push(t!("rename_forbidden_filenames", list = f.filenames.join(" ")).into_owned());
    }
    if !f.extensions.is_empty() {
        lines.push(t!("rename_forbidden_extensions", list = f.extensions.join(" ")).into_owned());
    }
    lines.join("\n")
}

/// `processLeadingOrTrailingSpacesError(fileName)`: the warning, if any.
pub fn spaces_warning(name: &str) -> Option<String> {
    match (name.starts_with(' '), name.ends_with(' ')) {
        (true, true) => Some(t!("rename_leading_trailing_spaces").into_owned()),
        (true, false) => Some(t!("rename_leading_spaces").into_owned()),
        (false, true) => Some(t!("rename_trailing_spaces").into_owned()),
        (false, false) => None,
    }
}

fn format_time(t: Option<std::time::SystemTime>) -> String {
    t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| jiff::Timestamp::from_second(d.as_secs() as i64).ok())
        .map(|ts| {
            ts.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

impl App {
    fn account_of_folder(&self, folder: &str) -> Option<String> {
        self.model
            .snapshot
            .folders
            .iter()
            .find(|f| f.alias == folder)
            .map(|f| f.account.clone())
    }

    fn folder_root(&self, folder: &str) -> Option<PathBuf> {
        self.model
            .snapshot
            .folders
            .iter()
            .find(|f| f.alias == folder)
            .map(|f| PathBuf::from(&f.local_path))
    }

    pub(super) fn setting(&self, key: &str, default: bool) -> bool {
        self.settings
            .as_ref()
            .and_then(|s| s[key].as_bool())
            .unwrap_or(default)
    }

    /// Several accounts: notifications name theirs.
    fn titled(&self, account: &str, title: String) -> String {
        if self.model.snapshot.accounts.len() > 1
            && let Some(a) = self.model.account(account)
        {
            return format!("{} ({})", title, a.display_name);
        }
        title
    }

    /// The engine's events for the Activities list and the desktop
    /// notifications (`Folder::createGuiLog`, `Systray::showMessage`).
    pub(super) fn activity_event(&mut self, e: &UiEvent) {
        match e {
            UiEvent::ItemCompleted { folder, item } => {
                let account = self.account_of_folder(folder).unwrap_or_default();
                match activity::from_completed(&account, folder, item) {
                    // listed only: no "Sync Activity" notification
                    Some(i) if i.kind == Kind::NotSynced => self.activities.push_local(i),
                    Some(i) => {
                        let p = self.problems.entry(folder.clone()).or_default();
                        if i.kind == Kind::Conflict {
                            p.1 += 1;
                        } else {
                            p.0 += 1;
                        }
                        if p.2.is_empty() {
                            p.2 = i.file.clone();
                        }
                        self.activities.push_local(i);
                    }
                    None if item.status == "Success" => {
                        self.activities.resolved(folder, &item.file);
                    }
                    None => {}
                }
            }
            UiEvent::SyncError {
                folder,
                message,
                category: _,
            } => {
                let account = self.account_of_folder(folder).unwrap_or_default();
                let mut i = Item {
                    kind: Kind::SyncError,
                    account,
                    folder: folder.clone(),
                    subject: self
                        .folder_root(folder)
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    message: message.clone(),
                    time: activity::now(),
                    link: String::new(),
                    file: String::new(),
                    actions: Vec::new(),
                    id: 0,
                    quiet: false,
                    object_type: String::new(),
                    file_action: String::new(),
                    talk: None,
                };
                i.subject = t!("activity_folder_error", folder = i.subject).into_owned();
                self.activities.push_local(i);
            }
            UiEvent::Progress { folder, progress } if progress.status == ProgressPhase::Done => {
                if let Some((errors, conflicts, first)) = self.problems.remove(folder) {
                    let body = if conflicts > 0 && errors == 0 {
                        if conflicts == 1 {
                            t!("notify_conflict", file = first).into_owned()
                        } else {
                            t!("notify_conflicts", n = conflicts).into_owned()
                        }
                    } else if errors + conflicts == 1 {
                        t!("notify_error", file = first).into_owned()
                    } else {
                        t!("notify_errors", file = first, n = errors + conflicts - 1).into_owned()
                    };
                    crate::notify::show(&t!("notify_sync_activity"), &body);
                }
            }
            UiEvent::NewBigFolder { path, external, .. } => {
                let body = if *external {
                    t!("big_folder_external", path = path)
                } else {
                    t!("big_folder_new", path = path)
                };
                crate::notify::show(&t!("notify_big_folder"), &body);
            }
            UiEvent::ExistingFolderNowBig { path, .. } => {
                crate::notify::show(
                    &t!("notify_big_folder"),
                    &t!("big_folder_existing", path = path),
                );
            }
            UiEvent::AccountRemoved { account } => {
                self.activities.forget_account(account);
            }
            // Asked for at the next `poll_servers`, without waiting.
            UiEvent::NotificationsChanged { account } => {
                self.polls.notifications.remove(account);
            }
            UiEvent::ActivitiesChanged { account } => {
                self.polls.activity.remove(account);
            }
            _ => {}
        }
    }

    pub(super) fn ocs(&mut self, call: Call, account: &str, method: &str, path: &str) {
        self.call(
            call,
            Request::Ocs {
                account: account.to_owned(),
                method: method.to_owned(),
                path: path.to_owned(),
                body: None,
            },
        );
    }

    /// Asks the servers for what is due; true when something changed.
    pub(super) fn poll_servers(&mut self, ctx: &egui::Context) -> bool {
        let accounts: Vec<String> = self
            .model
            .snapshot
            .accounts
            .iter()
            .filter(|a| a.connected)
            .map(|a| a.id.clone())
            .collect();
        if accounts.is_empty() {
            return false;
        }
        let visible = self.page == Page::Activity;
        for a in &accounts {
            if due(&mut self.polls.notifications, a, NOTIFICATION_INTERVAL) {
                if !self.activities.no_notifications.contains(a) {
                    self.ocs(
                        Call::Notifications(a.clone()),
                        a,
                        "GET",
                        activity::NOTIFICATIONS,
                    );
                }
                self.ocs(Call::User(a.clone()), a, "GET", activity::USER);
                if self
                    .model
                    .account(a)
                    .is_some_and(|acc| acc.user_status.enabled)
                {
                    let path = format!("{}/user_status", crate::userstatus::BASE);
                    self.ocs(Call::UserStatus(a.clone()), a, "GET", &path);
                }
            }
            let every = if visible {
                ACTIVITY_VISIBLE
            } else {
                ACTIVITY_HIDDEN
            };
            if due(&mut self.polls.activity, a, every) {
                self.ocs(Call::Activity(a.clone()), a, "GET", activity::ACTIVITY);
            }
            if due(&mut self.polls.apps, a, APPS_INTERVAL) {
                self.ocs(Call::Apps(a.clone()), a, "GET", activity::APPS);
            }
        }
        ctx.request_repaint_after(Duration::from_secs(15));
        let mut changed = false;
        if let Some(rx) = &self.archive {
            match rx.try_recv() {
                Ok(r) => {
                    self.archive = None;
                    match r {
                        Ok(p) => {
                            self.info = Some(
                                t!("debug_archive_saved", path = p.display().to_string())
                                    .into_owned(),
                            )
                        }
                        Err(e) if e.is_empty() => {}
                        Err(e) => self.banner = Some(e),
                    }
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(200));
                }
                Err(mpsc::TryRecvError::Disconnected) => self.archive = None,
            }
        }
        changed
    }

    /// The answers of the OCS requests.
    pub(super) fn activity_answer(&mut self, call: Call, v: Value) -> bool {
        match call {
            Call::Notifications(a) => {
                if v["http_status"] == 404 {
                    // no notifications app on the server
                    self.activities.no_notifications.insert(a);
                    return false;
                }
                if v["ok"] != true {
                    return false;
                }
                let items = activity::parse_notifications(&a, &v);
                let fresh = self.activities.set_notifications(&a, items);
                if self.setting("optionalServerNotifications", true) {
                    match fresh.as_slice() {
                        [] => {}
                        // showDesktopTalkNotification: Talk's own setting
                        [one]
                            if one.object_type == "chat"
                                && !self.setting("showChatNotifications", true) => {}
                        [one] => {
                            crate::notify::show(&self.titled(&a, one.subject.clone()), &one.message)
                        }
                        many => crate::notify::show(
                            &self.titled(
                                &a,
                                t!("notify_notifications", n = many.len()).into_owned(),
                            ),
                            "",
                        ),
                    }
                }
                self.incoming_calls(&a);
                true
            }
            Call::Activity(a) => {
                if v["ok"] == true {
                    let items = activity::parse_activities(&a, &v);
                    self.activities.activities.insert(a, items);
                    return true;
                }
                false
            }
            Call::Apps(a) => {
                if v["ok"] == true {
                    self.activities
                        .nav_apps
                        .insert(a.clone(), crate::search::parse_nav_apps(&v));
                    self.activities.apps.insert(a, activity::parse_apps(&v));
                    return true;
                }
                false
            }
            Call::User(a) => {
                if let Some((used, total)) = activity::parse_quota(&v) {
                    self.quotas.insert(a.clone(), (used, total - used));
                    if let Some(pct) = self.activities.set_quota(&a, used, total)
                        && self.setting("showQuotaWarningNotifications", true)
                    {
                        crate::notify::show(
                            &self.titled(&a, t!("notify_quota_title").into_owned()),
                            &t!(
                                "notify_quota",
                                pct = pct,
                                used = human_size(used),
                                total = human_size(total)
                            ),
                        );
                    }
                }
                false
            }
            Call::NotificationAction(a) => {
                if let Some(e) = error_of(&v) {
                    self.banner = Some(e);
                }
                // the notification list changed on the server
                self.polls.notifications.remove(&a);
                false
            }
            _ => false,
        }
    }

    fn run_action(&mut self, item: &Item, action: &activity::Action) {
        if action.verb.eq_ignore_ascii_case("WEB") || action.verb.eq_ignore_ascii_case("GET") {
            Self::open_url(&action.link);
            return;
        }
        let url = self
            .model
            .account(&item.account)
            .map(|a| a.url.clone())
            .unwrap_or_default();
        match activity::relative_ocs_link(&url, &action.link) {
            Some(path) => {
                let verb = action.verb.clone();
                self.ocs(
                    Call::NotificationAction(item.account.clone()),
                    &item.account,
                    &verb,
                    &path,
                );
                self.activities.dismiss(&item.account, item.id);
            }
            None => Self::open_url(&action.link),
        }
    }

    fn dismiss(&mut self, item: &Item) {
        let path = format!("{}/{}", activity::NOTIFICATIONS, item.id);
        self.ocs(
            Call::NotificationAction(item.account.clone()),
            &item.account,
            "DELETE",
            &path,
        );
        self.activities.dismiss(&item.account, item.id);
    }

    pub(super) fn open_conflicts(&mut self, folder: &str, base: Option<&str>) {
        let Some(root) = self.folder_root(folder) else {
            return;
        };
        let found = match base {
            Some(b) => conflict::copies_of(&root, b),
            None => conflict::find(&root, 500),
        };
        self.dialog = Some(Dialog::Conflicts(Box::new(ConflictsDialog {
            folder: folder.to_owned(),
            root,
            conflicts: found.into_iter().map(|c| (c, Choice::KeepBoth)).collect(),
            error: None,
        })));
    }

    /// The default action of a row (`ActivityListModel::triggerDefaultAction`).
    fn default_action(&mut self, item: &Item) {
        match item.kind {
            Kind::Conflict => self.open_conflicts(&item.folder, Some(&item.file)),
            Kind::InvalidName | Kind::InvalidNameOnServer | Kind::CaseClash => {
                if let Some(root) = self.folder_root(&item.folder) {
                    let name = Path::new(&item.file)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let case_clash = item.kind == Kind::CaseClash;
                    let server_invalid = item.kind == Kind::InvalidNameOnServer;
                    let explanation = if case_clash {
                        t!("rename_case_clash_explanation", os = os_name()).into_owned()
                    } else if server_invalid {
                        self.model
                            .snapshot
                            .accounts
                            .iter()
                            .find(|a| a.id == item.account)
                            .map(|a| server_explanation(&a.forbidden_names))
                            .unwrap_or_default()
                    } else {
                        t!("rename_system_characters").into_owned()
                    };
                    // `checkIfAllowedToRename`, unless it is a new local file
                    // (the case-clash dialog always asks its solver)
                    let check = !server_invalid;
                    self.dialog = Some(Dialog::Rename(Box::new(RenameDialog {
                        folder: item.folder.clone(),
                        root,
                        file: item.file.clone(),
                        new_name: name,
                        case_clash,
                        server_invalid,
                        explanation,
                        busy: check,
                        refused: false,
                        error: None,
                        case_clash_copy: None,
                    })));
                    if case_clash {
                        self.call(
                            Call::CaseClashCheck(item.folder.clone(), item.file.clone()),
                            Request::CaseClashCheck {
                                folder: item.folder.clone(),
                                file: item.file.clone(),
                            },
                        );
                    } else if check {
                        self.call(
                            Call::CheckRename(item.folder.clone(), item.file.clone()),
                            Request::CheckRename {
                                folder: item.folder.clone(),
                                file: item.file.clone(),
                            },
                        );
                    }
                }
            }
            _ if !item.link.is_empty() => Self::open_url(&item.link),
            _ => {
                if let Some(root) = self.folder_root(&item.folder) {
                    let p = root.join(&item.file);
                    if p.exists() {
                        if let Err(e) = opener::reveal(&p) {
                            log::warn!(target: "nextcloud.gui", "cannot reveal {}: {e}", p.display());
                        }
                    } else {
                        Self::open_path(&root.to_string_lossy());
                    }
                }
            }
        }
    }

    /// The Activities page: the sync status of each account, then the rows.
    pub(super) fn activity_page(&mut self, ui: &mut egui::Ui) {
        ui.heading(t!("page_activity"));
        let folders = self.model.snapshot.folders.clone();
        let conflicted: Vec<_> = folders.iter().filter(|f| f.unresolved_conflicts).collect();
        for f in &conflicted {
            // wrapped: a long local path must not widen the page (the
            // rows below would be cut at the window's edge)
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    t!("activity_conflicts_in", folder = f.local_path),
                );
                if ui.button(t!("activity_resolve_conflicts")).clicked() {
                    self.open_conflicts(&f.alias, None);
                }
            });
        }
        if !folders.is_empty() {
            let syncing = folders.iter().any(|f| f.syncing);
            ui.horizontal(|ui| {
                ui.label(if syncing {
                    t!("activity_syncing")
                } else {
                    t!("activity_all_synced")
                });
                if !syncing && ui.button(t!("folder_sync_now")).clicked() {
                    self.request(Request::SyncNow { folder: None });
                }
            });
        }
        ui.separator();
        let rows: Vec<Item> = self.activities.rows().into_iter().cloned().collect();
        if rows.is_empty() {
            ui.label(t!("activity_empty"));
            return;
        }
        let now = activity::now();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for item in &rows {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let tag = match item.kind {
                                Kind::SyncError => t!("activity_kind_error"),
                                Kind::NotSynced => t!("activity_kind_not_synced"),
                                Kind::Conflict => t!("activity_kind_conflict"),
                                Kind::InvalidName | Kind::InvalidNameOnServer => {
                                    t!("activity_kind_invalid")
                                }
                                Kind::CaseClash => t!("activity_kind_case_clash"),
                                Kind::Notification => t!("activity_kind_notification"),
                                Kind::Activity => t!("activity_kind_activity"),
                            };
                            let color = match item.kind {
                                Kind::SyncError => ui.visuals().error_fg_color,
                                Kind::Conflict
                                | Kind::NotSynced
                                | Kind::InvalidName
                                | Kind::InvalidNameOnServer
                                | Kind::CaseClash => ui.visuals().warn_fg_color,
                                _ => ui.visuals().weak_text_color(),
                            };
                            ui.colored_label(color, tag);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.weak(activity::time_ago(item.time, now));
                                },
                            );
                        });
                        ui.add(
                            egui::Label::new(egui::RichText::new(&item.subject).strong()).wrap(),
                        );
                        if !item.message.is_empty() {
                            ui.add(egui::Label::new(&item.message).wrap());
                        }
                        if !item.folder.is_empty()
                            && let Some(root) = self.folder_root(&item.folder)
                        {
                            ui.weak(t!(
                                "activity_in_folder",
                                folder = nc_platform::paths::to_native_separators(
                                    &root.display().to_string()
                                )
                            ));
                        } else if let Some(a) = self.model.account(&item.account) {
                            ui.weak(a.display_name.clone());
                        }
                        ui.horizontal(|ui| {
                            let default = match item.kind {
                                Kind::Conflict => Some(t!("activity_resolve")),
                                Kind::InvalidName | Kind::InvalidNameOnServer | Kind::CaseClash => {
                                    Some(t!("activity_rename"))
                                }
                                Kind::Notification | Kind::Activity if item.link.is_empty() => None,
                                _ => Some(t!("activity_open")),
                            };
                            if let Some(label) = default
                                && ui.button(label).clicked()
                            {
                                self.default_action(item);
                            }
                            for a in &item.actions {
                                let reply = a.verb == "REPLY";
                                if reply && !self.talk_reply_visible(item) {
                                    continue;
                                }
                                let b = egui::Button::new(&a.label);
                                let b = if a.primary { b.selected(true) } else { b };
                                if ui.add(b).clicked() {
                                    if reply {
                                        self.open_talk_reply(item);
                                    } else {
                                        self.run_action(item, a);
                                    }
                                }
                            }
                            if let Some(path) =
                                activity::file_details_path(item, &self.model.snapshot.folders)
                                && ui.button(t!("activity_share")).clicked()
                            {
                                self.open_share_dialog(&path.to_string_lossy());
                            }
                            if item.kind == Kind::Notification && ui.button(t!("dismiss")).clicked()
                            {
                                self.dismiss(item);
                            }
                        });
                        self.talk_reply_ui(ui, item);
                    });
                }
            });
    }

    pub(super) fn conflicts_ui(&mut self, ui: &mut egui::Ui) {
        let Some(Dialog::Conflicts(d)) = &mut self.dialog else {
            return;
        };
        let mut close = false;
        let mut resolved = false;
        if d.conflicts.is_empty() {
            ui.heading(t!("conflicts_title"));
            ui.label(t!("conflicts_none"));
        } else {
            ui.heading(t!("conflicts_count", n = d.conflicts.len()));
            ui.horizontal(|ui| {
                if ui.button(t!("conflicts_all_local")).clicked() {
                    d.conflicts.iter_mut().for_each(|c| c.1 = Choice::KeepLocal);
                }
                if ui.button(t!("conflicts_all_server")).clicked() {
                    d.conflicts
                        .iter_mut()
                        .for_each(|c| c.1 = Choice::KeepServer);
                }
            });
            for (i, (c, choice)) in d.conflicts.iter_mut().enumerate() {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.strong(&c.base);
                    let local = conflict::version(&d.root.join(&c.copy));
                    let server = conflict::version(&d.root.join(&c.base));
                    ui.columns(2, |cols| {
                        cols[0].radio_value(choice, Choice::KeepLocal, t!("conflicts_local"));
                        cols[0].weak(format!(
                            "{} · {}",
                            human_size(local.size as i64),
                            format_time(local.modified)
                        ));
                        if cols[0].link(t!("activity_open")).clicked() {
                            App::open_path(&d.root.join(&c.copy).to_string_lossy());
                        }
                        cols[1].radio_value(choice, Choice::KeepServer, t!("conflicts_server"));
                        cols[1].weak(format!(
                            "{} · {}",
                            human_size(server.size as i64),
                            format_time(server.modified)
                        ));
                        if cols[1].link(t!("activity_open")).clicked() {
                            App::open_path(&d.root.join(&c.base).to_string_lossy());
                        }
                    });
                    ui.push_id(i, |ui| {
                        ui.radio_value(choice, Choice::KeepBoth, t!("conflicts_both"));
                    });
                });
            }
        }
        if let Some(e) = &d.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.horizontal(|ui| {
            if ui.button(t!("wizard_cancel")).clicked() {
                close = true;
            }
            if !d.conflicts.is_empty() && ui.button(t!("conflicts_resolve")).clicked() {
                let mut errors = Vec::new();
                for (c, choice) in &d.conflicts {
                    if let Err(e) = conflict::solve(&d.root, c, *choice) {
                        errors.push(format!("{}: {e}", c.copy));
                    }
                }
                if errors.is_empty() {
                    close = true;
                    resolved = true;
                } else {
                    d.error = Some(errors.join("\n"));
                    resolved = true;
                }
            }
        });
        let folder = d.folder.clone();
        if resolved {
            self.activities
                .local
                .retain(|i| !(i.folder == folder && i.kind == Kind::Conflict));
            self.request(Request::SyncNow {
                folder: Some(folder),
            });
        }
        if close {
            self.dialog = None;
        }
    }

    /// Sets the new name of the open rename dialog (for tests).
    #[doc(hidden)]
    pub fn rename_to(&mut self, name: &str) {
        if let Some(Dialog::Rename(d)) = &mut self.dialog {
            d.new_name = name.to_owned();
        }
    }

    pub(super) fn rename_ui(&mut self, ui: &mut egui::Ui) {
        let Some(Dialog::Rename(d)) = &mut self.dialog else {
            return;
        };
        let mut close = false;
        let mut send = None;
        let mut accept_invalid = false;
        ui.heading(if d.case_clash {
            t!("rename_case_clash_title")
        } else {
            t!("rename_title")
        });
        ui.label(if d.case_clash {
            t!("rename_case_clash_text", file = d.file)
        } else if d.server_invalid {
            t!("rename_text_server", file = d.file)
        } else {
            t!("rename_text_system", file = d.file)
        });
        if !d.explanation.is_empty() {
            ui.weak(&d.explanation);
        }
        if d.case_clash {
            case_clash_cards(ui, d);
        }
        let editable = !d.busy && !d.refused;
        ui.horizontal(|ui| {
            let l = ui.label(t!("rename_new_name"));
            ui.add_enabled(editable, egui::TextEdit::singleline(&mut d.new_name))
                .labelled_by(l.id);
        });
        let original = Path::new(&d.file)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let problem = conflict::invalid_name(&d.new_name);
        let spaces = spaces_warning(&d.new_name);
        if d.busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(t!("rename_checking"));
            });
        } else if let Some(p) = problem.as_ref().or(spaces.as_ref()) {
            ui.colored_label(ui.visuals().warn_fg_color, p);
        }
        if let Some(e) = &d.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        let valid = problem.is_none() && d.new_name.trim() != original;
        ui.horizontal(|ui| {
            if ui.button(t!("wizard_cancel")).clicked() {
                close = true;
            }
            // "Use invalid name": the other systems accept these spaces
            if !cfg!(windows)
                && !d.case_clash
                && spaces.is_some()
                && editable
                && ui.button(t!("rename_use_invalid")).clicked()
            {
                accept_invalid = true;
            }
            if ui
                .add_enabled(editable && valid, egui::Button::new(t!("rename_button")))
                .clicked()
            {
                d.error = None;
                d.busy = true;
                if d.case_clash {
                    // CaseClashFilenameDialog::accept: solveConflict
                    send = Some(Request::SolveCaseClash {
                        folder: d.folder.clone(),
                        file: d.file.clone(),
                        new_name: d.new_name.trim().to_owned(),
                    });
                } else {
                    send = Some(Request::RenameInvalid {
                        folder: d.folder.clone(),
                        file: d.file.clone(),
                        new_name: d.new_name.trim().to_owned(),
                    });
                }
            }
        });
        let (folder, file) = (d.folder.clone(), d.file.clone());
        if accept_invalid {
            self.request(Request::AcceptInvalidName {
                folder: folder.clone(),
                file: file.clone(),
            });
            self.forget_local_item(&folder, &file);
            close = true;
        }
        if let Some(request) = send {
            let call = if matches!(request, Request::SolveCaseClash { .. }) {
                Call::SolveCaseClash(folder, file)
            } else {
                Call::RenameInvalid(folder, file)
            };
            self.call(call, request);
        }
        if close {
            self.dialog = None;
        }
    }

    fn forget_local_item(&mut self, folder: &str, file: &str) {
        self.activities
            .local
            .retain(|i| !(i.folder == folder && i.file == file));
    }

    /// `InvalidFilenameDialog::accepted`: the row goes, the folder syncs.
    fn renamed(&mut self, folder: String, file: String) {
        self.forget_local_item(&folder, &file);
        self.request(Request::SyncNow {
            folder: Some(folder),
        });
    }

    /// The answers of the rename dialog's requests.
    pub(super) fn rename_answer(&mut self, call: Call, v: &Value) {
        let (Call::CheckRename(folder, file)
        | Call::RenameInvalid(folder, file)
        | Call::CaseClashCheck(folder, file)
        | Call::SolveCaseClash(folder, file)) = &call
        else {
            return;
        };
        let Some(Dialog::Rename(d)) = &mut self.dialog else {
            return;
        };
        if d.folder != *folder || d.file != *file {
            return;
        }
        d.busy = false;
        if matches!(call, Call::CaseClashCheck(..)) {
            // allowedToRenameChanged / errorStringChanged
            if let Some(e) = error_of(v) {
                d.refused = true;
                d.error = Some(e);
                return;
            }
            d.case_clash_copy = v["conflict"]
                .as_str()
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            if v["allowed"] == false {
                d.refused = true;
                let e = v["error"].as_str().unwrap_or_default();
                d.error = (!e.is_empty()).then(|| e.to_owned());
            }
            return;
        }
        if matches!(call, Call::SolveCaseClash(..)) {
            if v["ok"] == true {
                // successfulRename: the folder syncs
                let (folder, file) = (folder.clone(), file.clone());
                self.dialog = None;
                self.renamed(folder, file);
            } else {
                // failed() leaves Rename disabled until the name changes
                let e = v["error"].as_str().unwrap_or_default();
                d.error = Some(if e.is_empty() {
                    error_of(v).unwrap_or_else(|| t!("rename_move_failed").into_owned())
                } else {
                    e.to_owned()
                });
            }
            return;
        }
        if matches!(call, Call::CheckRename(..)) {
            // onCheckIfAllowedToRenameComplete
            if let Some(e) = error_of(v) {
                d.refused = true;
                d.error = Some(e);
            } else if v["allowed"] == false {
                d.refused = true;
                d.error = Some(if v["reason"] == "permission" {
                    t!("rename_no_permission").into_owned()
                } else {
                    t!(
                        "rename_check_failed",
                        status = v["status"].as_i64().unwrap_or_default()
                    )
                    .into_owned()
                });
            }
            return;
        }
        if v["ok"] == true {
            let (folder, file) = (folder.clone(), file.clone());
            self.dialog = None;
            self.renamed(folder, file);
            return;
        }
        d.error = Some(match v["reason"].as_str() {
            Some("exists") => t!("rename_exists_server").into_owned(),
            Some("move") => t!("rename_move_failed").into_owned(),
            Some("local") => t!(
                "rename_local_failed",
                error = v["error"].as_str().unwrap_or_default()
            )
            .into_owned(),
            _ => error_of(v).unwrap_or_default(),
        });
    }

    /// The log browser and the debug archive (Advanced).
    pub(super) fn logs_section(&mut self, ui: &mut egui::Ui) {
        ui.heading(t!("logs_title"));
        let on = self.setting("logToTemporaryLogDir", false);
        if self.setting_checkbox(ui, "logToTemporaryLogDir", t!("logs_enable").into_owned())
            && let Err(e) = crate::logging::set_file_logging(!on)
        {
            self.banner = Some(e.to_string());
        }
        ui.weak(t!(
            "logs_dir",
            dir = crate::logging::log_dir().display().to_string()
        ));
        ui.horizontal(|ui| {
            if ui.button(t!("logs_open_folder")).clicked() {
                let dir = crate::logging::log_dir();
                let _ = std::fs::create_dir_all(&dir);
                App::open_path(&dir.to_string_lossy());
            }
            let busy = self.archive.is_some();
            if ui
                .add_enabled(!busy, egui::Button::new(t!("debug_archive")))
                .clicked()
            {
                self.create_debug_archive();
            }
            if busy {
                ui.spinner();
            }
        });
    }

    fn create_debug_archive(&mut self) {
        let config = PathBuf::from(&self.config_file);
        let journals = nc_daemon::settings::Settings::load(&config)
            .map(|s| {
                nc_daemon::manage::list_folders(&s)
                    .into_iter()
                    .map(|f| {
                        nc_daemon::folder_definition::FolderDefinition {
                            local_path: f.local_path,
                            journal_path: f.journal_path,
                            ..Default::default()
                        }
                        .absolute_journal_path()
                        .into()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let stamp = jiff::ZonedDateTime::now()
            .strftime("%Y%m%d-%H%M%S")
            .to_string();
        let name = format!("nc-client-debug-{stamp}.zip");
        let start = PathBuf::from(&self.home);
        let (tx, rx) = mpsc::channel();
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let Some(target) = rfd::FileDialog::new()
                .set_directory(start)
                .set_file_name(name)
                .add_filter("zip", &["zip"])
                .save_file()
            else {
                // cancelled: nothing to say
                let _ = tx.send(Err(String::new()));
                waker.wake();
                return;
            };
            let input = crate::logging::ArchiveInput {
                config_file: &config,
                journals,
            };
            let r = crate::logging::create_debug_archive(&target, &input).map(|()| target);
            let _ = tx.send(r);
            waker.wake();
        });
        self.archive = Some(rx);
    }
}

#[cfg(test)]
mod rename_tests {
    use super::*;
    use nc_daemon::ui_event::ForbiddenNames;

    #[test]
    fn server_explanation_lists_the_capabilities() {
        rust_i18n::set_locale("en");
        assert_eq!(server_explanation(&ForbiddenNames::default()), "");
        let f = ForbiddenNames {
            characters: vec!["/".into(), "\\".into()],
            basenames: vec!["con".into(), "prn".into()],
            filenames: vec![".htaccess".into()],
            extensions: vec![".part".into()],
        };
        assert_eq!(
            server_explanation(&f),
            "The following characters are not allowed: / \\\n\
             The following basenames are not allowed: con prn\n\
             The following filenames are not allowed: .htaccess\n\
             The following file extensions are not allowed: .part"
        );
        let only = ForbiddenNames {
            extensions: vec![".filepart".into()],
            ..Default::default()
        };
        assert_eq!(
            server_explanation(&only),
            "The following file extensions are not allowed: .filepart"
        );
    }

    #[test]
    fn spaces_warnings() {
        rust_i18n::set_locale("en");
        assert_eq!(spaces_warning("a b"), None);
        assert_eq!(
            spaces_warning(" a").as_deref(),
            Some("Filename contains leading spaces.")
        );
        assert_eq!(
            spaces_warning("a ").as_deref(),
            Some("Filename contains trailing spaces.")
        );
        assert_eq!(
            spaces_warning(" a ").as_deref(),
            Some("Filename contains leading and trailing spaces.")
        );
    }
}
