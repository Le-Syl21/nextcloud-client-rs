// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The eframe application: the main window (the settings dialog of the
//! official client: a sidebar with the overview, one page per account,
//! General, Advanced and Info), its dialogs (the account wizard, the folder
//! wizard, the selective sync dialog, the ignore editors, confirmations),
//! the tray, and the engine's events.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use nc_daemon::account_state::State;
use nc_daemon::control::{PinStateArg, Request, Secret, TransferLimit};
use nc_daemon::sync_result::SyncStatus;
use nc_daemon::tray_status::{StateIcon, TooltipStyle, sync_state_icon};
use nc_daemon::ui_event::{
    AccountSnapshot, Availability, FolderSnapshot, ProgressPhase, Snapshot, UiEvent,
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use rust_i18n::t;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::activity::Activities;
use crate::autostart::Autostart;
use crate::calls::{Call, Calls, Owner, error_of};
use crate::engine::{Engine, Notice, Waker};
use crate::folder_wizard::{self, FolderWizard};
use crate::icons::{self, Flavour};
use crate::ignore_editor::{self, IgnoreEditor};
use crate::model::Model;
use crate::selective::{self, Mode, Tree};
use crate::theme::{self, Theme};
use crate::tray::{Action, Tray};
use crate::wizard::{self, Wizard};

mod activity_ui;
mod assistant_ui;
mod e2ee_ui;
mod legacy_ui;
mod search_ui;
mod share_ui;
mod shell_ui;
mod talk_ui;
mod userstatus_ui;

/// The key of [`Prefs`] in eframe's storage.
const PREFS_KEY: &str = "nc-client-prefs";

/// The project's home page (Info).
pub const HOME_PAGE: &str = "https://github.com/Le-Syl21/nextcloud-client-rs";
/// Opens the #nextcloud-client-rs channel.
const DISCORD: &str = "https://discord.gg/BbmDMkUjdC";

/// The window's own preferences (upstream has no such keys, so they stay
/// out of `nextcloud.cfg`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: Theme,
    pub zoom: f32,
    /// A [`crate::i18n::LANGUAGES`] code; `None`: the system's language.
    pub language: Option<String>,
    /// The import from the official client was offered (once, as
    /// upstream's legacy import at first start).
    pub legacy_import_asked: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            zoom: 1.0,
            language: None,
            legacy_import_asked: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Status,
    Activity,
    Search,
    Account(String),
    /// The Assistant of an account.
    Assistant(String),
    General,
    Advanced,
    Info,
}

/// A question before a destructive request.
pub struct Confirm {
    pub title: String,
    pub text: String,
    pub button: String,
    /// The reject button's text ("Cancel" when `None`).
    pub cancel: Option<String>,
    pub request: Request,
}

/// The selective sync dialog of one folder.
pub struct Selective {
    pub folder: String,
    pub old: BTreeSet<String>,
    pub tree: Option<Tree>,
    pub remote: String,
    pub error: Option<String>,
}

pub enum Dialog {
    Wizard(Box<Wizard>),
    FolderWizard(Box<FolderWizard>),
    Selective(Box<Selective>),
    Ignore(Box<IgnoreEditor>),
    Conflicts(Box<activity_ui::ConflictsDialog>),
    Rename(Box<activity_ui::RenameDialog>),
    Share(Box<share_ui::ShareDialog>),
    UserStatus(Box<userstatus_ui::UserStatusDialog>),
    LegacyImport(Box<legacy_ui::LegacyImport>),
    E2ee(Box<e2ee_ui::E2eeDialog>),
    FileActions(Box<shell_ui::FileActionsDialog>),
}

/// A big folder waiting for the user's decision
/// (`newBigFolder`/`ExistingFolderNowBig`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BigFolder {
    pub folder: String,
    pub path: String,
    pub external: bool,
    pub existing: bool,
}

/// What the window needs besides the engine.
pub struct Options {
    /// Start without showing the window (`--background`).
    pub background: bool,
    /// The configuration file, shown in the settings.
    pub config_file: String,
}

pub struct App {
    engine: Option<Engine>,
    notices_tx: Option<mpsc::Sender<Notice>>,
    notices: mpsc::Receiver<Notice>,
    actions_tx: mpsc::Sender<Action>,
    actions: mpsc::Receiver<Action>,
    waker: Waker,
    pub model: Model,
    tray: Option<Tray>,
    /// The folders as GNOME Files sees them (libcloudproviders).
    cloud: crate::cloud_providers::CloudProviders,
    #[cfg(all(unix, not(target_vendor = "apple")))]
    cloud_export: Option<crate::cloud_providers::dbus::Exporter>,
    /// Whether to try the tray (off in tests).
    want_tray: bool,
    pub page: Page,
    pub prefs: Prefs,
    autostart: Autostart,
    autostart_error: Option<String>,
    calls: Calls,
    /// Recompute the tray at this time (2 s after a sync is done).
    recompute_at: Option<Instant>,
    visible: bool,
    quitting: bool,
    home: String,
    config_file: String,
    textures: HashMap<StateIcon, egui::TextureHandle>,
    started: bool,
    /// Started in the background with a tray: eframe shows the window
    /// once its first frame is painted, whatever the viewport's `visible`
    /// says, so the window is hidden again on the next frame.
    hide_after_first_frame: bool,
    pub dialog: Option<Dialog>,
    pub confirm: Option<Confirm>,
    /// The last failed request.
    pub banner: Option<String>,
    /// The client-wide settings (`get-settings`), once read.
    pub settings: Option<Value>,
    /// The quota of the accounts: (used, available) bytes.
    quotas: HashMap<String, (i64, i64)>,
    /// The end-to-end encryption state of each account (`e2ee-status`).
    e2ee: HashMap<String, e2ee_ui::E2eeInfo>,
    /// Accounts that asked for new credentials.
    needs_login: BTreeSet<String>,
    pub big_folders: Vec<BigFolder>,
    /// The folders whose files were all deleted on one side and restored.
    restored: Vec<String>,
    /// The answer of a folder picker running on its own thread.
    picked: Option<mpsc::Receiver<Option<PathBuf>>>,
    /// The wizard opens by itself once when there is no account.
    wizard_offered: bool,
    /// The first-start import from the official client.
    legacy: legacy_ui::LegacyState,
    /// The connection settings being edited, per account:
    /// (upload, download) in KB/s, 0 = no limit.
    limits: HashMap<String, (u32, u32)>,
    /// The Activities list, the notifications, apps and quotas.
    pub activities: Activities,
    polls: activity_ui::Polls,
    /// Errors and conflicts of the sync running in each folder, for the
    /// notification posted when it ends: (errors, conflicts, first file).
    problems: HashMap<String, (u32, u32, String)>,
    /// The debug archive being written.
    archive: Option<mpsc::Receiver<Result<PathBuf, String>>>,
    /// An information line (debug archive written, …).
    pub info: Option<String>,
    /// The subfolder trees of the virtual files folders, by alias.
    pub vfs_trees: HashMap<String, Tree>,
    /// The requests made without an engine ([`App::for_test`]).
    pub sent: Vec<Request>,
    /// The unified search page, once shown.
    pub search: Option<search_ui::SearchPage>,
    /// Talk reply fields being written: (account, notification id).
    pub talk_drafts: HashMap<(String, i64), String>,
    /// Talk replies sent (`messageSent`).
    pub talk_sent: HashMap<(String, i64), String>,
    /// The open call dialogs.
    pub call_dialogs: Vec<crate::talk::CallDialog>,
    /// `_callsAlreadyNotified`.
    calls_notified: BTreeSet<(String, i64)>,
    ringtones: HashMap<(String, i64), nc_platform::ringtone::Ringtone>,
    /// Play the ringtone ([`Self::new`]; not in tests).
    ring: bool,
    /// The Assistant pages, by account.
    pub assistants: HashMap<String, assistant_ui::AssistantPage>,
    /// The update checks (`UpdaterScheduler`, `OCUpdater`).
    pub updater: crate::updater::Updater,
    update_replies: (mpsc::Sender<UpdateReply>, mpsc::Receiver<UpdateReply>),
    /// Fetch for real ([`Self::new`]); tests count the fetches instead.
    fetch_updates: bool,
    /// The update fetches asked for without fetching (tests).
    pub update_fetches: usize,
}

/// The body of the releases, or the error of the fetch.
type UpdateReply = Result<String, String>;

impl App {
    /// The application around a connected engine.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        engine: Engine,
        (notices_tx, notices): (mpsc::Sender<Notice>, mpsc::Receiver<Notice>),
        waker: Waker,
        options: Options,
    ) -> Self {
        waker.set(&cc.egui_ctx);
        let prefs: Prefs = cc
            .storage
            .and_then(|s| eframe::get_value(s, PREFS_KEY))
            .unwrap_or_default();
        let snapshot = crate::engine::status(&engine).unwrap_or_default();
        let mut app = Self::with_parts(Some(engine), notices, waker, Model::new(snapshot), prefs);
        app.notices_tx = Some(notices_tx);
        app.visible = !options.background;
        app.config_file = options.config_file;
        app.want_tray = true;
        app.fetch_updates = true;
        app.ring = true;
        crate::notify::init();
        app.start(&cc.egui_ctx);
        app
    }

    /// Feeds the answer of a request sent without an engine (tests: the
    /// request is in [`Self::sent`]).
    pub fn answer_for_test(&mut self, call: Call, v: Value) -> bool {
        self.answer(call, v)
    }

    /// The application without an engine and without a tray (tests): the
    /// model is given; it starts on its first [`Self::draw`].
    pub fn for_test(snapshot: Snapshot) -> Self {
        let (_tx, rx) = mpsc::channel();
        let mut app = Self::with_parts(
            None,
            rx,
            Waker::default(),
            Model::new(snapshot),
            Prefs::default(),
        );
        app.prefs.language = Some("en".to_owned());
        app.wizard_offered = true;
        // No background check during a test: only "Check for updates now".
        app.updater = crate::updater::Updater::new(
            Instant::now() + Duration::from_secs(86_400 * 365),
            env!("CARGO_PKG_VERSION"),
        );
        app
    }

    /// At first start without an account: the import from the official
    /// client, then the account wizard.
    fn first_start(&mut self) {
        if !self.wizard_offered
            && self.visible
            && self.model.snapshot.accounts.is_empty()
            && !self.is_attached()
            && !self.legacy_import_pending()
            && !matches!(self.dialog, Some(Dialog::LegacyImport(_)))
        {
            self.wizard_offered = true;
            self.open_wizard();
        }
    }

    /// A first start without an account (tests): [`Self::first_start`]
    /// as the event loop runs it.
    pub fn first_start_for_test(&mut self) {
        self.wizard_offered = false;
        self.first_start();
    }

    /// Feeds the answer of an update fetch (tests).
    pub fn answer_update_for_test(&mut self, reply: Result<String, String>) {
        self.update_reply(reply);
    }

    fn with_parts(
        engine: Option<Engine>,
        notices: mpsc::Receiver<Notice>,
        waker: Waker,
        model: Model,
        prefs: Prefs,
    ) -> Self {
        let (actions_tx, actions) = mpsc::channel();
        Self {
            engine,
            notices_tx: None,
            notices,
            actions_tx,
            actions,
            waker,
            model,
            tray: None,
            want_tray: false,
            cloud: Default::default(),
            #[cfg(all(unix, not(target_vendor = "apple")))]
            cloud_export: None,
            page: Page::Status,
            prefs,
            autostart: Autostart::native(),
            autostart_error: None,
            calls: Calls::default(),
            recompute_at: None,
            visible: true,
            quitting: false,
            home: dirs::home_dir()
                .map(|h| h.to_string_lossy().into_owned())
                .unwrap_or_default(),
            config_file: String::new(),
            textures: HashMap::new(),
            started: false,
            hide_after_first_frame: false,
            dialog: None,
            confirm: None,
            banner: None,
            settings: None,
            quotas: HashMap::new(),
            e2ee: HashMap::new(),
            needs_login: BTreeSet::new(),
            big_folders: Vec::new(),
            restored: Vec::new(),
            picked: None,
            wizard_offered: false,
            legacy: Default::default(),
            limits: HashMap::new(),
            activities: Activities::default(),
            polls: activity_ui::Polls::default(),
            problems: HashMap::new(),
            archive: None,
            info: None,
            vfs_trees: HashMap::new(),
            sent: Vec::new(),
            search: None,
            updater: crate::updater::Updater::new(Instant::now(), env!("CARGO_PKG_VERSION")),
            assistants: HashMap::new(),
            talk_drafts: HashMap::new(),
            talk_sent: HashMap::new(),
            call_dialogs: Vec::new(),
            calls_notified: BTreeSet::new(),
            ringtones: HashMap::new(),
            ring: false,
            update_replies: mpsc::channel(),
            fetch_updates: false,
            update_fetches: 0,
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.started = true;
        self.waker.set(ctx);
        crate::i18n::apply(self.prefs.language.as_deref());
        theme::apply(ctx, self.prefs.theme, self.prefs.zoom);
        if self.want_tray && crate::tray::host_available() {
            let tx = self.actions_tx.clone();
            let waker = self.waker.clone();
            match Tray::new(&self.model, move |a| {
                let _ = tx.send(a);
                waker.wake();
            }) {
                Ok(t) => self.tray = Some(t),
                Err(e) => log::warn!(target: "nextcloud.gui", "no tray icon: {e}"),
            }
        }
        // CloudProviderManager: owned by the GUI, as the tray.
        #[cfg(all(unix, not(target_vendor = "apple")))]
        if self.want_tray {
            let tx = self.actions_tx.clone();
            let waker = self.waker.clone();
            match crate::cloud_providers::dbus::Exporter::new(move |a| {
                let _ = tx.send(a);
                waker.wake();
            }) {
                Ok(e) => self.cloud_export = Some(e),
                Err(e) => log::info!(target: "nextcloud.gui", "no cloud providers export: {e}"),
            }
        }
        if self.tray.is_none() && !self.visible {
            // Without a tray the window is the only way in.
            self.show_window(ctx);
        } else if !self.visible {
            self.hide_after_first_frame = true;
            ctx.request_repaint();
        }
        if let (Some(engine), Some(tx)) = (&self.engine, &self.notices_tx) {
            crate::engine::pump(engine.subscribe(), tx.clone(), self.waker.clone());
        }
        self.call(Call::Settings, Request::GetSettings);
        self.refresh_tray();
    }

    pub fn has_tray(&self) -> bool {
        self.tray.is_some()
    }

    pub fn is_attached(&self) -> bool {
        self.engine.as_ref().is_some_and(Engine::is_attached)
    }

    /// Sends a request whose answer is handled by `call`'s owner.
    fn call(&mut self, call: Call, request: Request) {
        if let Some(engine) = &self.engine {
            self.calls.push(call, engine.request(request));
        } else {
            self.sent.push(request);
        }
    }

    /// Sends a request whose answer only matters when it fails.
    fn request(&mut self, request: Request) {
        self.call(Call::Other, request);
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.visible = true;
        self.hide_after_first_frame = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn open_path(path: &str) {
        if let Err(e) = opener::open(path) {
            log::warn!(target: "nextcloud.gui", "cannot open {path}: {e}");
        }
    }

    fn open_url(url: &str) {
        if let Err(e) = opener::open_browser(url) {
            log::warn!(target: "nextcloud.gui", "cannot open {url}: {e}");
        }
    }

    /// Local folders already synchronized.
    fn used_folders(&self) -> Vec<String> {
        self.model
            .snapshot
            .folders
            .iter()
            .map(|f| f.local_path.clone())
            .collect()
    }

    pub fn open_wizard(&mut self) {
        if !matches!(self.dialog, Some(Dialog::Wizard(_))) {
            self.dialog = Some(Dialog::Wizard(Box::new(Wizard::new(self.used_folders()))));
        }
    }

    /// `OwncloudSetupWizard::runWizardForLoginFlow(serverUrl)`: a running
    /// wizard is restarted on the server's login page.
    pub fn open_login_wizard(&mut self, server_url: &str) {
        let (w, start) = Wizard::login(server_url, self.used_folders());
        self.dialog = Some(Dialog::Wizard(Box::new(w)));
        self.wizard_out(vec![start]);
    }

    fn open_reauth(&mut self, account: &str) {
        if self.dialog.is_some() {
            return;
        }
        let Some(a) = self.model.account(account) else {
            return;
        };
        let (w, start) = Wizard::reauth(account, &a.user, &a.url);
        self.dialog = Some(Dialog::Wizard(Box::new(w)));
        self.wizard_out(vec![start]);
    }

    fn handle_action(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Open => {
                self.show_window(ctx);
            }
            Action::AddAccount => {
                self.open_wizard();
                self.show_window(ctx);
            }
            Action::Settings => {
                self.page = Page::General;
                self.show_window(ctx);
            }
            Action::PauseAll => self.request(Request::Pause { folder: None }),
            Action::ResumeAll => self.request(Request::Resume { folder: None }),
            Action::Quit => {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Action::OpenFolder(alias) => {
                if let Some(f) = self
                    .model
                    .snapshot
                    .folders
                    .iter()
                    .find(|f| f.alias == alias)
                {
                    Self::open_path(&f.local_path);
                }
            }
            Action::OpenFirstFolder => {
                if let Some(f) = self.model.snapshot.folders.first() {
                    Self::open_path(&f.local_path);
                }
            }
            Action::Activity => {
                self.page = Page::Activity;
                self.show_window(ctx);
            }
            Action::OpenLink(url) => Self::open_url(&url),
            Action::ShowFile(path) => {
                // showInFileManager: the file's folder.
                if let Some(dir) = Path::new(&path).parent() {
                    Self::open_path(&dir.to_string_lossy());
                }
            }
            // signOutByUi: no confirmation from the file manager's menu.
            Action::LogOut(account) => self.request(Request::SignOut { account }),
            Action::SetFolderPaused(alias, paused) => {
                let folder = Some(alias);
                if paused {
                    self.request(Request::Pause { folder });
                } else {
                    self.request(Request::Resume { folder });
                }
            }
        }
    }

    /// The events the dialogs and prompts care about (the model takes the
    /// rest).
    fn on_event(&mut self, ctx: &egui::Context, e: &UiEvent) {
        self.activity_event(e);
        if let UiEvent::ItemCompleted { folder, item } = e
            && let Some(f) = self
                .model
                .snapshot
                .folders
                .iter()
                .find(|f| &f.alias == folder)
        {
            let time = jiff::ZonedDateTime::now().strftime("%H:%M").to_string();
            self.cloud
                .item_completed(folder, &f.local_path, item, &time);
        }
        let home = PathBuf::from(&self.home);
        match e {
            UiEvent::LoginFinished {
                login,
                account,
                error,
            } => {
                let vfs_offer = self.vfs_offer().is_some();
                if let Some(Dialog::Wizard(w)) = &mut self.dialog {
                    w.vfs_offer = vfs_offer;
                    let out =
                        w.on_login_finished(*login, account.as_deref(), error.as_deref(), &home);
                    self.wizard_out(out);
                }
            }
            UiEvent::CredentialsNeeded { account } => {
                if self.needs_login.insert(account.clone()) {
                    self.open_reauth(account);
                    self.show_window(ctx);
                }
            }
            UiEvent::AccountStateChanged { account } if account.connected => {
                self.needs_login.remove(&account.id);
            }
            UiEvent::NewBigFolder {
                folder,
                path,
                external,
            } => self.add_big_folder(folder, path, *external, false),
            UiEvent::ExistingFolderNowBig { folder, path } => {
                self.add_big_folder(folder, path, false, true)
            }
            UiEvent::AllFilesDeletedRestored { folder } if !self.restored.contains(folder) => {
                self.restored.push(folder.clone());
            }
            // the file managers' menu (socket API)
            UiEvent::ShellAction {
                action,
                path,
                link,
                target,
            } => match action.as_str() {
                "share" | "activity" => {
                    self.open_share_dialog(path);
                    self.show_window(ctx);
                }
                "copy-private-link" => match link {
                    Some(link) => ctx.copy_text(link.clone()),
                    None => log::warn!(target: "nextcloud.gui", "no internal link for {path}"),
                },
                "email-private-link" => {
                    if let Some(link) = link {
                        // `emailPrivateLink`
                        let name = Path::new(path)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let mailto = format!(
                            "mailto:?subject={}&body={}",
                            utf8_percent_encode(&name, NON_ALPHANUMERIC),
                            utf8_percent_encode(link, NON_ALPHANUMERIC)
                        );
                        Self::open_url(&mailto);
                    }
                }
                other => {
                    if self.shell_window_action(other, path, target.as_deref()) {
                        self.show_window(ctx);
                    }
                }
            },
            _ => {}
        }
    }

    fn add_big_folder(&mut self, folder: &str, path: &str, external: bool, existing: bool) {
        let b = BigFolder {
            folder: folder.to_owned(),
            path: path.to_owned(),
            external,
            existing,
        };
        if !self.big_folders.contains(&b) {
            self.big_folders.push(b);
        }
    }

    /// Takes in the engine's notices, the answers and the tray's actions.
    fn drain(&mut self, ctx: &egui::Context) {
        let mut changed = false;
        while let Ok(n) = self.notices.try_recv() {
            match n {
                Notice::Show => self.show_window(ctx),
                Notice::Login(server_url) => {
                    self.open_login_wizard(&server_url);
                    self.show_window(ctx);
                }
                Notice::Ui(e) => {
                    self.on_event(ctx, &e);
                    let a = self.model.apply(*e);
                    changed |= a.changed;
                    if a.done {
                        self.recompute_at = Some(Instant::now() + Duration::from_secs(2));
                    }
                    if a.resync && !self.calls.waiting(&Call::Status) {
                        self.call(Call::Status, Request::Status);
                    }
                }
                Notice::Closed => {
                    self.model.disconnected = true;
                    changed = true;
                }
            }
        }
        for (call, v) in self.calls.poll() {
            changed |= self.answer(call, v);
        }
        if !self.calls.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(rx) = &self.picked {
            match rx.try_recv() {
                Ok(p) => {
                    self.picked = None;
                    if let Some(p) = p {
                        self.folder_picked(p);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(200));
                }
                Err(mpsc::TryRecvError::Disconnected) => self.picked = None,
            }
        }
        while let Ok(a) = self.actions.try_recv() {
            self.handle_action(ctx, a);
        }
        changed |= self.drain_updater(ctx);
        changed |= self.poll_servers(ctx);
        if self.recompute_at.is_some_and(|t| Instant::now() >= t) {
            self.recompute_at = None;
            changed = true;
        }
        if let Some(t) = self.recompute_at {
            ctx.request_repaint_after(t.saturating_duration_since(Instant::now()));
        }
        self.first_start();
        if changed {
            self.refresh_tray();
        }
        // a throttled menu rebuild still waiting
        if let Some(tray) = &mut self.tray
            && let Some(after) = tray.update(
                self.model.tray_state(TooltipStyle::native(), &self.home),
                &self.model,
                &self.activities,
            )
        {
            ctx.request_repaint_after(after);
        }
    }

    /// Handles an answer; true when the model changed.
    fn answer(&mut self, call: Call, v: Value) -> bool {
        let home = PathBuf::from(&self.home);
        match call {
            Call::Status => {
                if let Some(s) = Snapshot::from_response(&v) {
                    self.model.snapshot = s;
                    return true;
                }
            }
            Call::Settings => {
                if v["ok"] == true {
                    if let Some(tray) = &mut self.tray {
                        tray.set_mono(v["monoIcons"] == true);
                    }
                    if let Err(e) =
                        crate::logging::set_file_logging(v["logToTemporaryLogDir"] == true)
                    {
                        log::warn!(target: "nextcloud.gui", "log file: {e}");
                    }
                    self.settings = Some(v);
                    return true;
                }
            }
            Call::StartLogin => {
                if let Some(Dialog::Wizard(w)) = &mut self.dialog {
                    let out = w.on_login_started(&v);
                    self.wizard_out(out);
                }
            }
            Call::AddAccount => {
                let vfs_offer = self.vfs_offer().is_some();
                if let Some(Dialog::Wizard(w)) = &mut self.dialog {
                    w.vfs_offer = vfs_offer;
                    let out = w.on_account_added(&v, &home);
                    self.wizard_out(out);
                }
            }
            Call::ListRemote(Owner::Availability(alias), path) => {
                if let Some(t) = self.vfs_trees.get_mut(&alias) {
                    t.loaded(&path, &v);
                }
            }
            Call::ListRemote(owner, path) => {
                let tree = match (&mut self.dialog, owner) {
                    (Some(Dialog::Wizard(w)), Owner::Wizard) => w.tree.as_mut(),
                    (Some(Dialog::FolderWizard(w)), Owner::FolderWizard) => {
                        if w.page == folder_wizard::Page::Selective
                            && w.selective
                                .as_ref()
                                .is_some_and(|t| t.nodes.contains_key(&path))
                        {
                            w.selective.as_mut()
                        } else {
                            Some(&mut w.remote)
                        }
                    }
                    (Some(Dialog::Selective(s)), Owner::Selective) => s.tree.as_mut(),
                    _ => None,
                };
                if let Some(t) = tree {
                    t.loaded(&path, &v);
                }
            }
            Call::CreateRemoteFolder => {
                if let Some(Dialog::FolderWizard(w)) = &mut self.dialog {
                    let out = w.on_created(&v);
                    self.folder_wizard_out(out);
                }
            }
            Call::AddFolder(exclude) => {
                if v["ok"] == true
                    && !exclude.is_empty()
                    && let Some(folder) = v["folder"].as_str()
                {
                    self.request(Request::SelectiveSync {
                        folder: folder.to_owned(),
                        exclude: exclude.clone(),
                        include: Vec::new(),
                    });
                }
                match &mut self.dialog {
                    Some(Dialog::Wizard(w)) => {
                        let out = w.on_folder_added(&v);
                        if v["ok"] == true && !self.autostart.enabled() {
                            // the wizard turns autostart on (upstream)
                            let _ = self.autostart.set_enabled(true);
                        }
                        self.wizard_out(out);
                    }
                    Some(Dialog::FolderWizard(w)) => {
                        // vfs-plan D7: only a running client serves the
                        // placeholders of a Windows virtual files folder
                        if cfg!(windows)
                            && v["ok"] == true
                            && w.vfs_offer.is_some()
                            && w.use_virtual_files
                            && !self.autostart.enabled()
                        {
                            let _ = self.autostart.set_enabled(true);
                        }
                        let out = w.on_added(&v);
                        self.folder_wizard_out(out);
                    }
                    _ => {
                        if let Some(e) = error_of(&v) {
                            self.banner = Some(e);
                        }
                    }
                }
            }
            Call::Blacklist(folder) => {
                if let Some(Dialog::Selective(s)) = &mut self.dialog
                    && s.folder == folder
                {
                    match error_of(&v) {
                        Some(e) => s.error = Some(e),
                        None => {
                            let old: BTreeSet<String> = v["blacklist"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|x| x.as_str())
                                .map(selective::normalize)
                                .collect();
                            s.tree = Some(Tree::new(&s.remote, Mode::Check, old.clone()));
                            s.old = old;
                        }
                    }
                }
            }
            Call::Quota(account) => {
                if let (Some(u), Some(a)) =
                    (v["quota_used"].as_i64(), v["quota_available"].as_i64())
                {
                    self.quotas.insert(account, (u, a));
                }
            }
            Call::Notifications(_)
            | Call::Activity(_)
            | Call::Apps(_)
            | Call::User(_)
            | Call::NotificationAction(_) => return self.activity_answer(call, v),
            Call::TalkReply(..) | Call::CallState(..) => return self.talk_answer(call, &v),
            Call::CheckRename(..)
            | Call::RenameInvalid(..)
            | Call::CaseClashCheck(..)
            | Call::SolveCaseClash(..) => self.rename_answer(call, &v),
            Call::FileActions(_) | Call::FileAction(..) => self.file_actions_answer(call, &v),
            Call::ShareInfo(_) | Call::Share(..) | Call::Sharees(_) | Call::ShareE2ee(..) => {
                self.share_answer(call, &v)
            }
            Call::E2eeStatus(_)
            | Call::E2eeSetup(_)
            | Call::E2eeMnemonic(_)
            | Call::EncryptFolder(_) => self.e2ee_answer(call, &v),
            Call::Search(..) | Call::SearchPeople(..) => self.search_answer(call, &v),
            Call::UserStatus(_) | Call::UserStatusOp(..) => self.user_status_answer(call, &v),
            Call::OfficialFolders | Call::TakeOver(_) => return self.legacy_answer(call, &v),
            Call::Assistant(..) => return self.assistant_answer(call, &v),
            Call::Other => {
                if let Some(e) = error_of(&v) {
                    self.banner = Some(e);
                }
            }
        }
        false
    }

    fn pick_folder(&mut self) {
        if self.picked.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let waker = self.waker.clone();
        let start = PathBuf::from(&self.home);
        std::thread::spawn(move || {
            let p = rfd::FileDialog::new().set_directory(start).pick_folder();
            let _ = tx.send(p);
            waker.wake();
        });
        self.picked = Some(rx);
    }

    fn folder_picked(&mut self, p: PathBuf) {
        let s = p.to_string_lossy().into_owned();
        match &mut self.dialog {
            Some(Dialog::Wizard(w)) => w.local = s,
            Some(Dialog::FolderWizard(w)) => w.local = s,
            _ => {}
        }
    }

    fn wizard_out(&mut self, out: Vec<wizard::Out>) {
        for o in out {
            match o {
                wizard::Out::StartLogin(server_url) => {
                    self.call(Call::StartLogin, Request::StartLogin { server_url })
                }
                wizard::Out::CancelLogin(login) => self.request(Request::CancelLogin { login }),
                wizard::Out::AddAccount {
                    server,
                    user,
                    password,
                } => self.call(
                    Call::AddAccount,
                    Request::AddAccount {
                        server_url: server,
                        login_name: user,
                        app_password: Secret(password),
                    },
                ),
                wizard::Out::ListRemote(path) => {
                    let account = match &self.dialog {
                        Some(Dialog::Wizard(w)) => match &w.step {
                            wizard::Step::SyncOptions { account } => account.clone(),
                            _ => continue,
                        },
                        _ => continue,
                    };
                    self.call(
                        Call::ListRemote(Owner::Wizard, path.clone()),
                        Request::ListRemote { account, path },
                    );
                }
                wizard::Out::AddFolder {
                    account,
                    local,
                    exclude,
                    virtual_files,
                } => self.call(
                    Call::AddFolder(exclude),
                    Request::AddFolder {
                        local_path: local,
                        remote_path: "/".to_owned(),
                        account: Some(account),
                        virtual_files,
                    },
                ),
                wizard::Out::OpenUrl(u) => Self::open_url(&u),
                wizard::Out::CopyText(text) => {
                    if let Some(ctx) = self.waker.context() {
                        ctx.copy_text(text);
                    }
                }
                wizard::Out::PickFolder => self.pick_folder(),
                wizard::Out::SignIn(account) => {
                    self.needs_login.remove(&account);
                    self.request(Request::SignIn { account });
                }
                wizard::Out::Close(account) => {
                    self.dialog = None;
                    if let Some(a) = account {
                        self.page = Page::Account(a);
                    }
                }
            }
        }
    }

    fn folder_wizard_out(&mut self, out: Vec<folder_wizard::Out>) {
        let account = match &self.dialog {
            Some(Dialog::FolderWizard(w)) => w.account.clone(),
            _ => return,
        };
        for o in out {
            match o {
                folder_wizard::Out::ListRemote(path) => self.call(
                    Call::ListRemote(Owner::FolderWizard, path.clone()),
                    Request::ListRemote {
                        account: account.clone(),
                        path,
                    },
                ),
                folder_wizard::Out::CreateRemoteFolder(path) => self.call(
                    Call::CreateRemoteFolder,
                    Request::CreateRemoteFolder {
                        account: account.clone(),
                        path,
                    },
                ),
                folder_wizard::Out::PickFolder => self.pick_folder(),
                folder_wizard::Out::AddFolder {
                    local,
                    remote,
                    exclude,
                    virtual_files,
                } => self.call(
                    Call::AddFolder(exclude),
                    Request::AddFolder {
                        local_path: local,
                        remote_path: remote,
                        account: Some(account.clone()),
                        virtual_files,
                    },
                ),
                folder_wizard::Out::Close => self.dialog = None,
            }
        }
    }

    fn refresh_tray(&mut self) {
        let state = self.model.tray_state(TooltipStyle::native(), &self.home);
        if let Some(tray) = &mut self.tray {
            tray.update(state, &self.model, &self.activities);
        }
        #[cfg(all(unix, not(target_vendor = "apple")))]
        if let Some(export) = &mut self.cloud_export {
            export.update(&self.cloud.views(&self.model, &self.home));
        }
    }

    fn texture(&mut self, ctx: &egui::Context, icon: StateIcon) -> egui::TextureHandle {
        self.textures
            .entry(icon)
            .or_insert_with(|| {
                let img = icons::render(icon, Flavour::Colored, 48);
                let size = [img.size as usize, img.size as usize];
                ctx.load_texture(
                    format!("state-{icon:?}"),
                    egui::ColorImage::from_rgba_unmultiplied(size, &img.pixels),
                    egui::TextureOptions::LINEAR,
                )
            })
            .clone()
    }

    fn state_icon(&mut self, ui: &mut egui::Ui, icon: StateIcon) {
        let tex = self.texture(ui.ctx(), icon);
        ui.add(egui::Image::new(&tex).fit_to_exact_size(egui::vec2(18.0, 18.0)));
    }

    fn account_icon(&self, account: &AccountSnapshot) -> StateIcon {
        if !account.connected || account.signed_out {
            return StateIcon::Offline;
        }
        let folders: Vec<&FolderSnapshot> = self.model.folders_of(&account.id).collect();
        if folders.iter().any(|f| f.syncing) {
            StateIcon::Sync
        } else if !folders.is_empty() && folders.iter().all(|f| f.paused) {
            StateIcon::Pause
        } else if folders
            .iter()
            .any(|f| matches!(f.status, SyncStatus::Error | SyncStatus::SetupError))
        {
            StateIcon::Error
        } else if folders
            .iter()
            .any(|f| f.unresolved_conflicts || f.status == SyncStatus::Problem)
        {
            StateIcon::Warning
        } else {
            StateIcon::Ok
        }
    }

    // ----- pages -----

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.selectable_value(&mut self.page, Page::Status, t!("page_status"));
        let n = self.activities.problem_count();
        let label = if n > 0 {
            format!("{} ({n})", t!("page_activity"))
        } else {
            t!("page_activity").into_owned()
        };
        ui.selectable_value(&mut self.page, Page::Activity, label);
        ui.selectable_value(&mut self.page, Page::Search, t!("page_search"));
        ui.separator();
        let accounts = self.model.snapshot.accounts.clone();
        for a in &accounts {
            let icon = self.account_icon(a);
            ui.horizontal(|ui| {
                self.state_icon(ui, icon);
                let page = Page::Account(a.id.clone());
                let label = crate::tray::elide_middle(&a.display_name, 22);
                ui.selectable_value(&mut self.page, page, label)
                    .on_hover_text(format!("{} ({})", a.display_name, a.url));
            });
        }
        if ui.button(t!("page_add_account")).clicked() {
            self.open_wizard();
        }
        ui.separator();
        ui.selectable_value(&mut self.page, Page::General, t!("page_general"));
        ui.selectable_value(&mut self.page, Page::Advanced, t!("page_advanced"));
        ui.selectable_value(&mut self.page, Page::Info, t!("page_info"));
    }

    fn status_page(&mut self, ui: &mut egui::Ui) {
        if self.model.disconnected {
            ui.colored_label(ui.visuals().error_fg_color, t!("status_disconnected"));
            ui.add_space(8.0);
        }
        if let Some(Engine::Attached { holder, .. }) = &self.engine {
            ui.label(t!("status_attached", holder = holder));
            ui.add_space(8.0);
        }
        if self.model.snapshot.accounts.is_empty() {
            ui.heading(t!("status_no_account"));
            ui.add_space(4.0);
            if ui.button(t!("page_add_account")).clicked() {
                self.open_wizard();
            }
            return;
        }
        let accounts = self.model.snapshot.accounts.clone();
        for account in &accounts {
            let icon = self.account_icon(account);
            ui.horizontal(|ui| {
                self.state_icon(ui, icon);
                if ui
                    .link(egui::RichText::new(&account.display_name).heading())
                    .clicked()
                {
                    self.page = Page::Account(account.id.clone());
                }
            });
            ui.label(self.connection_label(account));
            let folders: Vec<FolderSnapshot> =
                self.model.folders_of(&account.id).cloned().collect();
            if folders.is_empty() {
                ui.label(t!("status_no_folders"));
            }
            for f in &folders {
                ui.separator();
                self.folder_row(ui, f, false);
            }
            ui.add_space(12.0);
        }
    }

    /// The server refused the account's password, or there was none to be
    /// found at start-up.
    fn account_needs_login(&self, a: &AccountSnapshot) -> bool {
        self.needs_login.contains(&a.id) || a.state == State::AskingCredentials
    }

    /// The account page's connection label
    /// (`AccountSettings::slotAccountStateChanged`).
    fn connection_label(&self, a: &AccountSnapshot) -> String {
        let server = &a.url;
        if a.signed_out {
            return t!("account_signed_out").into_owned();
        }
        if a.connected {
            let mut s = t!("account_connected_as", server = server, user = a.user).into_owned();
            if let Some((used, avail)) = self.quotas.get(&a.id)
                && *avail >= 0
            {
                s.push(' ');
                s.push_str(&t!(
                    "account_quota",
                    used = selective::human_size(*used),
                    total = selective::human_size(used + avail)
                ));
            }
            return s;
        }
        if self.account_needs_login(a) {
            return t!("account_reauth_needed", server = server).into_owned();
        }
        let mut s = t!(
            "account_not_connected",
            server = server,
            state = crate::status_text::account_state(a.state)
        )
        .into_owned();
        for e in &a.errors {
            s.push_str("\n• ");
            s.push_str(e);
        }
        s
    }

    fn folder_icon(f: &FolderSnapshot) -> StateIcon {
        if f.paused {
            StateIcon::Pause
        } else if f.syncing {
            StateIcon::Sync
        } else if f.status == SyncStatus::Success && f.unresolved_conflicts {
            StateIcon::Warning
        } else {
            sync_state_icon(f.status)
        }
    }

    /// The state icon, local path and remote path of a folder's row.
    fn folder_row_names(&mut self, ui: &mut egui::Ui, f: &FolderSnapshot, icon: StateIcon) {
        self.state_icon(ui, icon);
        let local = nc_daemon::tray_status::short_gui_local_path(&f.local_path, &self.home);
        let name = ui.add(egui::Label::new(egui::RichText::new(&local).strong()).truncate());
        if let Some(a) = f.availability {
            name.on_hover_text(Self::availability_text(a));
        }
        ui.add(egui::Label::new(egui::RichText::new(&f.remote_path).weak()).truncate());
    }

    fn folder_row(&mut self, ui: &mut egui::Ui, f: &FolderSnapshot, full: bool) {
        let icon = Self::folder_icon(f);
        ui.horizontal(|ui| {
            // The menu button is laid out first, at the right edge, so that
            // a long local path is truncated instead of pushing it out of
            // the window.
            if full {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.menu_button("…", |ui| self.folder_menu(ui, f))
                        .response
                        .on_hover_text(t!("folder_menu"));
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        self.folder_row_names(ui, f, icon);
                    });
                });
            } else {
                self.folder_row_names(ui, f, icon);
            }
        });
        ui.label(crate::status_text::folder_line(f));
        if f.syncing
            && let Some(p) = &f.progress
            && p.status == ProgressPhase::Propagation
            && p.total_size > 0
        {
            let frac = p.completed_size as f32 / p.total_size as f32;
            ui.add(egui::ProgressBar::new(frac.clamp(0.0, 1.0)).text(t!(
                "folder_progress_files",
                done = selective::human_size(p.completed_size),
                total = selective::human_size(p.total_size),
                file = p.current_file.max(p.completed_files),
                files = p.total_files
            )));
        }
        if f.unresolved_conflicts {
            ui.colored_label(ui.visuals().warn_fg_color, t!("folder_conflicts"));
        }
        for e in &f.errors {
            ui.colored_label(ui.visuals().warn_fg_color, e);
        }
        if !full {
            ui.horizontal(|ui| self.folder_buttons(ui, f));
        } else if f.virtual_files {
            self.vfs_subfolders(ui, f);
        }
    }

    fn folder_buttons(&mut self, ui: &mut egui::Ui, f: &FolderSnapshot) {
        let folder = Some(f.alias.clone());
        if f.paused {
            if ui.button(t!("folder_resume")).clicked() {
                self.request(Request::Resume { folder });
            }
        } else if ui.button(t!("folder_pause")).clicked() {
            self.request(Request::Pause { folder });
        }
        if ui
            .add_enabled(!f.paused, egui::Button::new(t!("folder_sync_now")))
            .clicked()
        {
            self.request(Request::SyncNow {
                folder: Some(f.alias.clone()),
            });
        }
        if ui.button(t!("folder_open")).clicked() {
            Self::open_path(&f.local_path);
        }
    }

    /// The root folder's context menu
    /// (`AccountSettings::slotCustomContextMenuRequested`).
    fn folder_menu(&mut self, ui: &mut egui::Ui, f: &FolderSnapshot) {
        if ui.button(t!("folder_open")).clicked() {
            Self::open_path(&f.local_path);
            ui.close();
        }
        if ui.button(t!("folder_edit_ignored")).clicked() {
            let path = Path::new(&f.local_path).join(".sync-exclude.lst");
            self.dialog = Some(Dialog::Ignore(Box::new(IgnoreEditor::open(path, false))));
            ui.close();
        }
        // folder->supportsSelectiveSync()
        if !f.virtual_files
            && !f.vfs_switch_pending
            && ui.button(t!("folder_choose_what")).clicked()
        {
            self.open_selective(f);
            ui.close();
        }
        let label = if f.syncing {
            t!("folder_restart_sync")
        } else {
            t!("folder_force_sync")
        };
        if ui
            .add_enabled(!f.paused, egui::Button::new(label))
            .clicked()
        {
            self.request(Request::SyncNow {
                folder: Some(f.alias.clone()),
            });
            ui.close();
        }
        let folder = Some(f.alias.clone());
        if f.paused {
            if ui.button(t!("folder_resume_sync")).clicked() {
                self.request(Request::Resume { folder });
                ui.close();
            }
        } else if ui.button(t!("folder_pause_sync")).clicked() {
            self.request(Request::Pause { folder });
            ui.close();
        }
        if ui.button(t!("folder_remove")).clicked() {
            self.confirm = Some(Confirm {
                title: t!("folder_remove_title").into_owned(),
                text: t!("folder_remove_text", path = f.local_path).into_owned(),
                button: t!("folder_remove_button").into_owned(),
                cancel: None,
                request: Request::RemoveFolder {
                    folder: f.alias.clone(),
                    force: false,
                },
            });
            ui.close();
        }
        self.folder_vfs_menu(ui, f);
        self.e2ee_folder_menu(ui, f);
    }

    /// The virtual files offer of the folder wizard and the folder menu:
    /// `Some(experimental)` when `Theme::showVirtualFilesOption()` and a
    /// mode is available (`bestAvailableVfsMode() != Vfs::Off`).
    fn vfs_offer(&self) -> Option<bool> {
        let s = self.settings.as_ref()?;
        let mode = s["bestAvailableVfsMode"].as_str().unwrap_or("off");
        (s["showVirtualFilesOption"] == true && mode != "off").then_some(mode != "wincfapi")
    }

    /// The virtual files entries of the folder menu
    /// (`accountsettings.cpp:815-845`).
    fn folder_vfs_menu(&mut self, ui: &mut egui::Ui, f: &FolderSnapshot) {
        if f.virtual_files {
            ui.menu_button(t!("vfs_availability"), |ui| {
                // slotSetCurrentFolderAvailability
                for (text, state) in [
                    (t!("vfs_pin_action"), PinStateArg::AlwaysLocal),
                    (t!("vfs_free_space_action"), PinStateArg::OnlineOnly),
                ] {
                    if ui.button(text).clicked() {
                        self.request(Request::SetPinState {
                            path: f.local_path.clone(),
                            state,
                        });
                        ui.close();
                    }
                }
            });
            if ui.button(t!("vfs_disable")).clicked() {
                // slotDisableVfsCurrentFolder
                self.confirm = Some(Confirm {
                    title: t!("vfs_disable_title").into_owned(),
                    text: t!("vfs_disable_text").into_owned(),
                    button: t!("vfs_disable_button").into_owned(),
                    cancel: None,
                    request: Request::SetVirtualFiles {
                        folder: f.alias.clone(),
                        enabled: false,
                    },
                });
                ui.close();
            }
        } else if let Some(experimental) = self.vfs_offer() {
            // Suffix mode only with showExperimentalOptions, which
            // showVirtualFilesOption already requires off Windows.
            let label = t!(
                "vfs_enable",
                experimental = if experimental {
                    t!("vfs_experimental")
                } else {
                    "".into()
                }
            );
            if ui
                .add_enabled(!f.vfs_switch_pending, egui::Button::new(label))
                .clicked()
            {
                // slotEnableVfsCurrentFolder after askExperimentalVirtualFilesFeature
                let request = Request::SetVirtualFiles {
                    folder: f.alias.clone(),
                    enabled: true,
                };
                if experimental {
                    self.confirm = Some(Confirm {
                        title: t!("vfs_experimental_title").into_owned(),
                        text: t!(
                            "vfs_experimental_text",
                            suffix = nc_daemon::ui_event::APPLICATION_DOTVIRTUALFILE_SUFFIX
                        )
                        .into_owned(),
                        button: t!("vfs_experimental_button").into_owned(),
                        cancel: Some(t!("vfs_stay_safe").into_owned()),
                        request,
                    });
                } else {
                    self.request(request);
                }
                ui.close();
            }
        }
    }

    /// `Utility::vfsCurrentAvailabilityText(availability)`.
    pub fn availability_text(a: Availability) -> String {
        match a {
            Availability::AlwaysLocal => t!("vfs_availability_always_local"),
            Availability::AllHydrated => t!("vfs_availability_all_hydrated"),
            Availability::Mixed => t!("vfs_availability_mixed"),
            Availability::AllDehydrated | Availability::OnlineOnly => {
                t!("vfs_availability_online_only")
            }
        }
        .into_owned()
    }

    /// The subfolders of a virtual files folder with their "Availability"
    /// menu (the folder tree of `AccountSettings`,
    /// `slotSubfolderContextMenuRequested`).
    fn vfs_subfolders(&mut self, ui: &mut egui::Ui, f: &FolderSnapshot) {
        let mut wanted = Vec::new();
        let mut choices = Vec::new();
        egui::CollapsingHeader::new(t!("vfs_subfolders"))
            .id_salt(("vfs-subfolders", &f.alias))
            .show(ui, |ui| {
                let tree = self
                    .vfs_trees
                    .entry(f.alias.clone())
                    .or_insert_with(|| Tree::new(&f.remote_path, Mode::Availability, Vec::new()));
                wanted = tree.ui(ui);
                choices = std::mem::take(&mut tree.choices);
            });
        for p in wanted {
            self.call(
                Call::ListRemote(Owner::Availability(f.alias.clone()), p.clone()),
                Request::ListRemote {
                    account: f.account.clone(),
                    path: p,
                },
            );
        }
        for c in choices {
            // slotSetSubFolderAvailability
            let path = format!("{}/{}", f.local_path.trim_end_matches('/'), c.path);
            let state = if c.always_local {
                PinStateArg::AlwaysLocal
            } else {
                PinStateArg::OnlineOnly
            };
            self.request(Request::SetPinState { path, state });
        }
    }

    fn open_selective(&mut self, f: &FolderSnapshot) {
        self.dialog = Some(Dialog::Selective(Box::new(Selective {
            folder: f.alias.clone(),
            old: BTreeSet::new(),
            tree: None,
            remote: f.remote_path.clone(),
            error: None,
        })));
        self.call(
            Call::Blacklist(f.alias.clone()),
            Request::SelectiveSync {
                folder: f.alias.clone(),
                exclude: Vec::new(),
                include: Vec::new(),
            },
        );
    }

    fn account_page(&mut self, ui: &mut egui::Ui, id: &str) {
        let Some(account) = self.model.account(id).cloned() else {
            self.page = Page::Status;
            return;
        };
        if account.connected
            && !self.quotas.contains_key(id)
            && !self.calls.waiting(&Call::Quota(id.to_owned()))
        {
            self.call(
                Call::Quota(id.to_owned()),
                Request::ListRemote {
                    account: id.to_owned(),
                    path: "/".to_owned(),
                },
            );
        }
        let icon = self.account_icon(&account);
        ui.horizontal(|ui| {
            self.state_icon(ui, icon);
            ui.heading(&account.display_name);
        });
        ui.label(self.connection_label(&account));
        if !account.server_version.is_empty() {
            ui.weak(t!(
                "account_server_version",
                version = account.server_version
            ));
        }
        self.user_status_line(ui, &account);
        // assistantShortcutButton: connected and ncAssistantEnabled
        if account.connected && account.assistant && ui.button(t!("assistant")).clicked() {
            self.open_assistant(&account);
        }
        ui.add_space(8.0);

        // big folders waiting for a decision
        let big: Vec<BigFolder> = self
            .big_folders
            .iter()
            .filter(|b| {
                self.model
                    .snapshot
                    .folders
                    .iter()
                    .any(|f| f.alias == b.folder && f.account == id)
            })
            .cloned()
            .collect();
        for b in &big {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                let text = if b.existing {
                    t!("big_folder_existing", path = b.path)
                } else if b.external {
                    t!("big_folder_external", path = b.path)
                } else {
                    t!("big_folder_new", path = b.path)
                };
                ui.label(text);
                ui.horizontal(|ui| {
                    if ui.button(t!("big_folder_sync")).clicked() {
                        self.request(Request::SelectiveSync {
                            folder: b.folder.clone(),
                            exclude: Vec::new(),
                            include: vec![b.path.clone()],
                        });
                        self.big_folders.retain(|x| x != b);
                    }
                    if ui.button(t!("big_folder_skip")).clicked() {
                        self.request(Request::SelectiveSync {
                            folder: b.folder.clone(),
                            exclude: vec![b.path.clone()],
                            include: Vec::new(),
                        });
                        self.big_folders.retain(|x| x != b);
                    }
                });
            });
        }

        let folders: Vec<FolderSnapshot> = self.model.folders_of(id).cloned().collect();
        for f in &folders {
            if let Some(i) = self.restored.iter().position(|r| *r == f.alias) {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.label(t!("all_files_restored", path = f.local_path));
                    if ui.button(t!("dismiss")).clicked() {
                        self.restored.remove(i);
                    }
                });
            }
        }
        if folders.is_empty() {
            ui.label(t!("status_no_folders"));
        }
        for f in &folders {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.folder_row(ui, f, true);
            });
        }
        ui.add_space(4.0);
        if ui
            .add_enabled(
                account.connected,
                egui::Button::new(t!("account_add_folder")),
            )
            .clicked()
        {
            let synced = folders.iter().map(|f| f.remote_path.clone()).collect();
            let vfs_offer = self.vfs_offer();
            self.dialog = Some(Dialog::FolderWizard(Box::new(FolderWizard::new(
                id, synced, vfs_offer,
            ))));
        }

        ui.add_space(12.0);
        egui::CollapsingHeader::new(t!("account_connection_settings"))
            .id_salt(("connection", id))
            .show(ui, |ui| self.connection_settings(ui, id));
        egui::CollapsingHeader::new(t!("e2ee_section"))
            .id_salt(("e2ee", id))
            .default_open(true)
            .show(ui, |ui| self.e2ee_section(ui, id, account.connected));

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let attached = self.is_attached();
            let needs_login = self.account_needs_login(&account);
            if account.signed_out || needs_login {
                if ui.button(t!("account_log_in")).clicked() {
                    if needs_login {
                        self.open_reauth(id);
                    } else {
                        self.request(Request::SignIn {
                            account: id.to_owned(),
                        });
                    }
                }
            } else if attached {
                // D10: a daemon could only come back through a new login
                let all_paused = folders.iter().all(|f| f.paused);
                if !folders.is_empty() && !all_paused && ui.button(t!("folder_pause")).clicked() {
                    for f in &folders {
                        self.request(Request::Pause {
                            folder: Some(f.alias.clone()),
                        });
                    }
                }
                if ui.button(t!("account_log_out_ellipsis")).clicked() {
                    self.confirm = Some(Confirm {
                        title: t!("account_log_out").into_owned(),
                        text: t!("account_log_out_attached").into_owned(),
                        button: t!("account_log_out").into_owned(),
                        cancel: None,
                        request: Request::SignOut {
                            account: id.to_owned(),
                        },
                    });
                }
            } else if ui.button(t!("account_log_out")).clicked() {
                self.request(Request::SignOut {
                    account: id.to_owned(),
                });
            }
            if ui.button(t!("account_remove")).clicked() {
                self.confirm = Some(Confirm {
                    title: t!("account_remove_title").into_owned(),
                    text: t!("account_remove_text", account = account.display_name).into_owned(),
                    button: t!("account_remove_button").into_owned(),
                    cancel: None,
                    request: Request::RemoveAccount {
                        account: id.to_owned(),
                        force: true,
                    },
                });
            }
        });
    }

    /// The bandwidth limits of an account ("Connection settings",
    /// `NetworkSettings` per account), read from the configuration file.
    fn connection_settings(&mut self, ui: &mut egui::Ui, id: &str) {
        if !self.limits.contains_key(id) {
            let current = nc_daemon::settings::Settings::load(&self.config_file)
                .ok()
                .and_then(|s| nc_daemon::account_config::load_account(&s, id))
                .map(|a| {
                    let of = |manual: bool, kbps: i64| {
                        if manual {
                            kbps.clamp(1, i64::from(u32::MAX)) as u32
                        } else {
                            0
                        }
                    };
                    let manual = nc_daemon::account_config::LimitSetting::ManualLimit;
                    (
                        of(a.upload_limit_setting == manual, a.upload_limit),
                        of(a.download_limit_setting == manual, a.download_limit),
                    )
                })
                .unwrap_or((0, 0));
            self.limits.insert(id.to_owned(), current);
        }
        let Some((mut up, mut down)) = self.limits.get(id).copied() else {
            return;
        };
        let before = (up, down);
        let row = |ui: &mut egui::Ui, label: String, v: &mut u32| {
            ui.horizontal(|ui| {
                ui.label(label);
                let mut limited = *v > 0;
                if ui.checkbox(&mut limited, t!("limit_to")).changed() {
                    *v = if limited { 100 } else { 0 };
                }
                if limited {
                    ui.add(egui::DragValue::new(v).range(1..=1_000_000).suffix(" KB/s"));
                } else {
                    ui.weak(t!("limit_none"));
                }
            });
        };
        row(ui, t!("limit_upload").into_owned(), &mut up);
        row(ui, t!("limit_download").into_owned(), &mut down);
        ui.weak(t!("proxy_hint"));
        if (up, down) != before {
            self.limits.insert(id.to_owned(), (up, down));
            let limit = |v: u32| TransferLimit {
                manual: v > 0,
                kbps: v.max(1),
            };
            self.request(Request::SetNetworkLimits {
                account: id.to_owned(),
                upload: Some(limit(up)),
                download: Some(limit(down)),
            });
        }
    }

    /// A boolean of the client-wide settings, written at once.
    fn setting_checkbox(&mut self, ui: &mut egui::Ui, key: &str, label: String) -> bool {
        let Some(s) = &mut self.settings else {
            return false;
        };
        let mut v = s[key] == true;
        if ui.checkbox(&mut v, label).changed() {
            s[key] = Value::Bool(v);
            let mut values = serde_json::Map::new();
            values.insert(key.to_owned(), Value::Bool(v));
            self.request(Request::SetSettings { values });
            return true;
        }
        false
    }

    /// An integer of the client-wide settings, written once edited.
    fn setting_number(
        &mut self,
        ui: &mut egui::Ui,
        key: &str,
        scale: i64,
        range: std::ops::RangeInclusive<i64>,
        suffix: &str,
        enabled: bool,
    ) -> egui::Response {
        let mut written = None;
        let r = {
            let s = self.settings.get_or_insert_with(|| json!({}));
            let mut v = s[key].as_i64().unwrap_or(0) / scale;
            let r = ui.add_enabled(
                enabled,
                egui::DragValue::new(&mut v).range(range).suffix(suffix),
            );
            if r.changed() {
                s[key] = json!(v * scale);
            }
            if r.drag_stopped() || r.lost_focus() {
                written = Some(v * scale);
            }
            r
        };
        if let Some(v) = written {
            let mut values = serde_json::Map::new();
            values.insert(key.to_owned(), json!(v));
            self.request(Request::SetSettings { values });
        }
        r
    }

    fn general_page(&mut self, ui: &mut egui::Ui) {
        let before = self.prefs.clone();
        ui.heading(t!("settings_appearance"));
        egui::Grid::new("appearance")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label(t!("settings_theme"));
                ui.horizontal(|ui| {
                    for th in Theme::ALL {
                        ui.selectable_value(&mut self.prefs.theme, th, t!(th.label_key()));
                    }
                });
                ui.end_row();

                let label = ui.label(t!("settings_zoom"));
                egui::ComboBox::from_id_salt("zoom")
                    .selected_text(format!("{:.0} %", self.prefs.zoom * 100.0))
                    .show_ui(ui, |ui| {
                        for z in theme::ZOOMS {
                            ui.selectable_value(
                                &mut self.prefs.zoom,
                                z,
                                format!("{:.0} %", z * 100.0),
                            );
                        }
                    })
                    .response
                    .labelled_by(label.id);
                ui.end_row();

                let label = ui.label(t!("settings_language"));
                let current = match &self.prefs.language {
                    None => t!("settings_language_system").into_owned(),
                    Some(code) => crate::i18n::LANGUAGES
                        .iter()
                        .find(|(c, _)| c == code)
                        .map(|(_, name)| (*name).to_owned())
                        .unwrap_or_else(|| code.clone()),
                };
                egui::ComboBox::from_id_salt("language")
                    .selected_text(current)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.prefs.language,
                            None,
                            t!("settings_language_system"),
                        );
                        for (code, name) in crate::i18n::LANGUAGES {
                            ui.selectable_value(
                                &mut self.prefs.language,
                                Some((*code).to_owned()),
                                *name,
                            );
                        }
                    })
                    .response
                    .labelled_by(label.id);
                ui.end_row();
            });
        if self.prefs != before {
            crate::i18n::apply(self.prefs.language.as_deref());
            theme::apply(ui.ctx(), self.prefs.theme, self.prefs.zoom);
            self.refresh_tray();
        }
        if self.setting_checkbox(ui, "monoIcons", t!("settings_mono_icons").into_owned()) {
            let mono = self
                .settings
                .as_ref()
                .is_some_and(|s| s["monoIcons"] == true);
            if let Some(tray) = &mut self.tray {
                tray.set_mono(mono);
            }
            self.refresh_tray();
        }

        ui.add_space(16.0);
        ui.heading(t!("settings_general"));
        let system = self.autostart.system_enabled();
        let mut on = system || self.autostart.enabled();
        let r = ui
            .add_enabled(
                !system,
                egui::Checkbox::new(&mut on, t!("settings_autostart")),
            )
            .on_disabled_hover_text(t!("settings_autostart_system"));
        if r.changed() {
            self.autostart_error = self
                .autostart
                .set_enabled(on)
                .err()
                .map(|e| t!("settings_autostart_error", error = e.to_string()).into_owned());
            if self.autostart_error.is_none() {
                let mut values = serde_json::Map::new();
                values.insert("launchOnSystemStartup".to_owned(), Value::Bool(on));
                self.request(Request::SetSettings { values });
            }
        }
        if let Some(e) = &self.autostart_error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }

        ui.add_space(16.0);
        ui.heading(t!("settings_notifications"));
        self.setting_checkbox(
            ui,
            "optionalServerNotifications",
            t!("settings_server_notifications").into_owned(),
        );
        let server = self
            .settings
            .as_ref()
            .is_some_and(|s| s["optionalServerNotifications"] == true);
        ui.add_enabled_ui(server, |ui| {
            ui.indent("server-notifications", |ui| {
                self.setting_checkbox(
                    ui,
                    "showChatNotifications",
                    t!("settings_chat_notifications").into_owned(),
                );
                self.setting_checkbox(
                    ui,
                    "showCallNotifications",
                    t!("settings_call_notifications").into_owned(),
                );
                self.setting_checkbox(
                    ui,
                    "showQuotaWarningNotifications",
                    t!("settings_quota_notifications").into_owned(),
                );
            });
        });

        ui.add_space(8.0);
        if self.tray.is_some() {
            ui.label(t!("settings_close_to_tray"));
        } else if self.want_tray {
            ui.label(t!("settings_no_tray"));
        }
        if !self.config_file.is_empty() {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(t!("settings_config"));
                ui.monospace(&self.config_file);
            });
        }
    }

    fn advanced_page(&mut self, ui: &mut egui::Ui) {
        ui.heading(t!("page_advanced"));
        if self.settings.is_none() {
            ui.spinner();
            return;
        }
        let limit_on = |s: &Option<Value>| {
            s.as_ref()
                .is_some_and(|s| s["useNewBigFolderSizeLimit"] == true)
        };
        ui.horizontal(|ui| {
            self.setting_checkbox(
                ui,
                "useNewBigFolderSizeLimit",
                t!("advanced_big_folder").into_owned(),
            );
            let on = limit_on(&self.settings);
            self.setting_number(ui, "newBigFolderSizeLimit", 1, 0..=999_999, " MB", on);
        });
        let on = limit_on(&self.settings);
        ui.add_enabled_ui(on, |ui| {
            ui.indent("existing-big", |ui| {
                self.setting_checkbox(
                    ui,
                    "notifyExistingFoldersOverLimit",
                    t!("advanced_notify_existing").into_owned(),
                );
                self.setting_checkbox(
                    ui,
                    "stopSyncingExistingFoldersOverLimit",
                    t!("advanced_stop_existing").into_owned(),
                );
            });
        });
        self.setting_checkbox(
            ui,
            "confirmExternalStorage",
            t!("advanced_external_storage").into_owned(),
        );
        self.setting_checkbox(ui, "moveToTrash", t!("advanced_move_to_trash").into_owned());
        // Hidden elsewhere, as upstream (Windows 10 and later only).
        if cfg!(windows) {
            self.setting_checkbox(
                ui,
                "showInExplorerNavigationPane",
                t!("advanced_navigation_pane").into_owned(),
            );
        }
        ui.horizontal(|ui| {
            let l = ui.label(t!("advanced_poll_interval"));
            self.setting_number(ui, "remotePollInterval", 1000, 5..=3600, " s", true)
                .labelled_by(l.id);
        });
        ui.add_space(12.0);
        if ui.button(t!("advanced_edit_ignored")).clicked() {
            let path = Path::new(&self.config_file)
                .parent()
                .map(|d| d.join("sync-exclude.lst"))
                .unwrap_or_else(|| PathBuf::from("sync-exclude.lst"));
            self.dialog = Some(Dialog::Ignore(Box::new(IgnoreEditor::open(path, true))));
        }
        ui.add_space(12.0);
        self.logs_section(ui);
    }

    /// The updater's settings, once the engine gave them.
    fn updater_settings(&self) -> Option<crate::updater::UpdaterSettings> {
        self.settings
            .as_ref()
            .map(crate::updater::UpdaterSettings::from_settings)
    }

    /// Fetches the releases for the updater.
    fn start_update_fetch(&mut self) {
        if !self.fetch_updates {
            self.update_fetches += 1;
            return;
        }
        let tx = self.update_replies.0.clone();
        let waker = self.waker.clone();
        crate::updater::fetch(move |reply| {
            let _ = tx.send(reply);
            waker.wake();
        });
    }

    /// The fetch's answer: the state, and the notification of a new
    /// update (`updaterAnnouncement` → `slotShowTrayUpdateMessage`).
    fn update_reply(&mut self, reply: Result<String, String>) {
        let channel = self
            .updater_settings()
            .map(|s| s.channel)
            .unwrap_or_else(|| "stable".to_owned());
        if let Some(a) = self.updater.on_reply(reply, &channel) {
            crate::notify::show(&a.title, &a.message);
        }
    }

    /// The scheduler's timer and the fetches' answers.
    fn drain_updater(&mut self, ctx: &egui::Context) -> bool {
        let mut changed = false;
        while let Ok(reply) = self.update_replies.1.try_recv() {
            self.update_reply(reply);
            changed = true;
        }
        if let Some(settings) = self.updater_settings() {
            let now = Instant::now();
            if self.updater.tick(now, &settings) {
                self.start_update_fetch();
                changed = true;
            }
            ctx.request_repaint_after(self.updater.next_deadline().saturating_duration_since(now));
        }
        changed
    }

    /// The updater group of the Info page (`generalsettings.cpp`).
    fn updater_ui(&mut self, ui: &mut egui::Ui) {
        use crate::updater::DownloadState;
        let Some(settings) = self.updater_settings() else {
            return;
        };
        ui.add_space(12.0);
        ui.heading(t!("update_heading"));
        if settings.skip_update_check {
            ui.label(t!("update_skipped"));
            return;
        }
        ui.label(self.updater.status_string());
        if self.updater.state() == DownloadState::UpdateOnlyAvailableThroughSystem {
            ui.hyperlink_to(t!("update_open_page"), self.updater.info().web.clone());
        }
        self.setting_checkbox(ui, "autoUpdateCheck", t!("update_auto").into_owned());
        ui.horizontal(|ui| {
            let l = ui.label(t!("update_channel"));
            let mut channel = settings.channel.clone();
            let name = |c: &str| {
                if c == "beta" {
                    t!("update_channel_beta").into_owned()
                } else {
                    t!("update_channel_stable").into_owned()
                }
            };
            egui::ComboBox::from_id_salt("update-channel")
                .selected_text(name(&channel))
                .show_ui(ui, |ui| {
                    for c in ["stable", "beta"] {
                        ui.selectable_value(&mut channel, c.to_owned(), name(c));
                    }
                })
                .response
                .labelled_by(l.id);
            if channel != settings.channel {
                if let Some(s) = &mut self.settings {
                    s["updateChannel"] = Value::String(channel.clone());
                }
                let mut values = serde_json::Map::new();
                values.insert("updateChannel".to_owned(), Value::String(channel));
                self.request(Request::SetSettings { values });
            }
        });
        let checking = self.updater.state() == DownloadState::CheckingServer;
        if ui
            .add_enabled(!checking, egui::Button::new(t!("update_check_now")))
            .clicked()
            && self.updater.check_now(&settings)
        {
            self.start_update_fetch();
        }
    }

    fn info_page(&mut self, ui: &mut egui::Ui) {
        ui.heading(format!("nc-client {}", env!("CARGO_PKG_VERSION")));
        ui.add_space(4.0);
        ui.label(t!("info_about"));
        ui.add_space(8.0);
        ui.hyperlink_to(t!("info_home_page"), HOME_PAGE);
        ui.hyperlink_to(t!("info_discord"), DISCORD);
        self.updater_ui(ui);
        ui.add_space(8.0);
        egui::CollapsingHeader::new(t!("info_legal")).show(ui, |ui| {
            ui.label(t!("info_legal_text"));
        });
    }

    // ----- dialogs -----

    fn selective_ui(&mut self, ui: &mut egui::Ui) {
        let Some(Dialog::Selective(s)) = &mut self.dialog else {
            return;
        };
        ui.heading(t!("selective_title"));
        ui.label(t!("selective_text"));
        let mut wanted = Vec::new();
        let mut close = false;
        let mut changes = None;
        if let Some(e) = &s.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        if let Some(tree) = &mut s.tree {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(300.0)
                    .show(ui, |ui| wanted = tree.ui(ui));
            });
            if let Some(size) = tree.estimated_size() {
                ui.weak(t!("wizard_size", size = selective::human_size(size)));
            }
            let (exclude, include) = selective::diff(&s.old, &tree.blacklist);
            if !exclude.is_empty() {
                ui.colored_label(ui.visuals().warn_fg_color, t!("selective_removed_warning"));
            }
            if !exclude.is_empty() || !include.is_empty() {
                changes = Some((exclude, include));
            }
        } else if s.error.is_none() {
            ui.spinner();
        }
        let mut apply = false;
        ui.horizontal(|ui| {
            if ui.button(t!("wizard_cancel")).clicked() {
                close = true;
            }
            if ui
                .add_enabled(changes.is_some(), egui::Button::new(t!("selective_apply")))
                .clicked()
            {
                apply = true;
                close = true;
            }
        });
        let folder = s.folder.clone();
        let account = self
            .model
            .snapshot
            .folders
            .iter()
            .find(|f| f.alias == folder)
            .map(|f| f.account.clone())
            .unwrap_or_default();
        for p in wanted {
            self.call(
                Call::ListRemote(Owner::Selective, p.clone()),
                Request::ListRemote {
                    account: account.clone(),
                    path: p,
                },
            );
        }
        if apply && let Some((exclude, include)) = changes {
            self.request(Request::SelectiveSync {
                folder: folder.clone(),
                exclude,
                include,
            });
            self.request(Request::SyncNow {
                folder: Some(folder),
            });
        }
        if close {
            self.dialog = None;
        }
    }

    fn dialog_ui(&mut self, ui: &mut egui::Ui) {
        match &mut self.dialog {
            None => {}
            Some(Dialog::Wizard(w)) => {
                let out = w.ui(ui);
                self.wizard_out(out);
            }
            Some(Dialog::FolderWizard(w)) => {
                let out = w.ui(ui);
                self.folder_wizard_out(out);
            }
            Some(Dialog::Selective(_)) => self.selective_ui(ui),
            Some(Dialog::Ignore(e)) => match e.ui(ui) {
                Some(ignore_editor::Out::Saved { global }) => {
                    if global {
                        self.request(Request::Reload {
                            config: Some(self.config_file.clone()),
                            wipe: Vec::new(),
                        });
                    }
                    self.dialog = None;
                }
                Some(ignore_editor::Out::Close) => self.dialog = None,
                None => {}
            },
            Some(Dialog::Conflicts(_)) => self.conflicts_ui(ui),
            Some(Dialog::Rename(_)) => self.rename_ui(ui),
            Some(Dialog::Share(_)) => self.share_ui(ui),
            Some(Dialog::UserStatus(_)) => self.user_status_ui(ui),
            Some(Dialog::LegacyImport(_)) => self.legacy_ui(ui),
            Some(Dialog::E2ee(_)) => self.e2ee_ui(ui),
            Some(Dialog::FileActions(_)) => self.file_actions_ui(ui),
        }
    }

    fn confirm_ui(&mut self, ctx: &egui::Context) {
        let Some(c) = &self.confirm else { return };
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("confirm")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.heading(&c.title);
            ui.label(&c.text);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let cancel = c
                    .cancel
                    .clone()
                    .unwrap_or_else(|| t!("wizard_cancel").into());
                if ui.button(cancel).clicked() {
                    answer = Some(false);
                }
                if ui.button(&c.button).clicked() {
                    answer = Some(true);
                }
            });
        });
        match answer {
            Some(true) => {
                if let Some(c) = self.confirm.take() {
                    if let Request::RemoveAccount { account, .. } = &c.request {
                        self.quotas.remove(account);
                        self.limits.remove(account);
                        self.page = Page::Status;
                    }
                    if let Request::E2eeForget { account } = &c.request {
                        // asked again once forgotten
                        self.e2ee.insert(
                            account.clone(),
                            e2ee_ui::E2eeInfo {
                                pending: true,
                                ..Default::default()
                            },
                        );
                        let account = account.clone();
                        self.call(Call::E2eeSetup(account), c.request);
                        return;
                    }
                    self.request(c.request);
                }
            }
            Some(false) => self.confirm = None,
            None => {}
        }
    }

    /// The window's content (also what the UI tests drive).
    pub fn draw(&mut self, ui: &mut egui::Ui) {
        if !self.started {
            self.start(ui.ctx());
        }
        if let Some(b) = self.banner.clone() {
            egui::Panel::top("banner").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(ui.visuals().error_fg_color, b);
                    if ui.small_button(t!("dismiss")).clicked() {
                        self.banner = None;
                    }
                });
            });
        }
        if let Some(i) = self.info.clone() {
            egui::Panel::top("info").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(i);
                    if ui.small_button(t!("dismiss")).clicked() {
                        self.info = None;
                    }
                });
            });
        }
        if self.dialog.is_some() {
            egui::CentralPanel::default().show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.dialog_ui(ui));
            });
        } else {
            egui::Panel::left("sidebar")
                .resizable(false)
                .default_size(170.0)
                .show(ui, |ui| self.sidebar(ui));
            egui::CentralPanel::default().show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| match self.page.clone() {
                    Page::Status => self.status_page(ui),
                    Page::Activity => self.activity_page(ui),
                    Page::Search => self.search_page(ui),
                    Page::Account(id) => self.account_page(ui, &id),
                    Page::Assistant(id) => self.assistant_page(ui, &id),
                    Page::General => self.general_page(ui),
                    Page::Advanced => self.advanced_page(ui),
                    Page::Info => self.info_page(ui),
                });
            });
        }
        let ctx = ui.ctx().clone();
        self.confirm_ui(&ctx);
        self.calls_ui(&ctx);
        self.assistant_timers(&ctx);
    }

    /// Applies an engine event as if it came from the engine (tests).
    pub fn apply_event(&mut self, ctx: &egui::Context, e: UiEvent) {
        self.on_event(ctx, &e);
        self.model.apply(e);
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain(ctx);
        if self.hide_after_first_frame && ctx.cumulative_frame_nr() >= 1 {
            self.hide_after_first_frame = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.tray.is_some() && !self.quitting {
                // hide to the tray
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.visible = false;
            } else {
                self.quitting = true;
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, PREFS_KEY, &self.prefs);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(engine) = self.engine.take() {
            engine.shutdown();
        }
    }
}
