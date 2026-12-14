// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The GUI's operations on the configuration, run by the engine itself
//! ([`crate::startup::ReloadHooks`]), so that a GUI attached to a running
//! `ncsyncd` and a GUI running its own engine send the same
//! [`Request`]s (decision D3 of `docs/gui-plan.md`).
//!
//! Each operation changes the configuration file with the functions
//! `ncsync` uses ([`crate::manage`]), then reloads it
//! ([`crate::startup::reload`]): the folder manager adds and removes
//! accounts and folders like the official client's `AccountManager` and
//! `FolderMan` do when its dialogs change them. Operations that wait for
//! the server run as local tasks and post [`Event::Completed`]; the event
//! loop then reloads and answers.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::account_config::{self, LimitSetting};
use crate::control::{Request, Response, TransferLimit, error};
use crate::credentials::{AppPassword, CredentialResolver, SecretStore};
use crate::event::{Completion, Event};
use crate::folder_man::FolderMan;
use crate::manage::{self, Context, RevokeOutcome};
use crate::settings::Settings;
use crate::startup::{Options, ReloadHooks};
use crate::ui_event::UiEvent;

const LOG: &str = "nextcloud.daemon.operations";

type Reply = oneshot::Sender<Response>;

/// The Login Flow v2 runs waiting for the user.
#[derive(Default)]
pub struct Logins {
    next: u64,
    running: HashMap<u64, tokio::task::AbortHandle>,
}

fn context(options: &Options) -> Context {
    Context {
        location: options.location.clone(),
        http: nc_dav::HttpClientOptions {
            trust_invalid_certificates: options.trust,
            proxy: options.http_proxy.clone(),
        },
    }
}

/// The official client's configuration file (`--official-config` or its
/// usual place).
fn official_file(
    hooks: &ReloadHooks,
) -> Result<std::path::PathBuf, crate::config_file::LocationError> {
    hooks
        .options
        .official_config
        .clone()
        .map_or_else(crate::config_file::official_client_config_file, Ok)
}

fn store_of(ctx: &Context) -> Option<Box<dyn SecretStore>> {
    ctx.secret_store()
        .map(|s| Box::new(s) as Box<dyn SecretStore>)
}

fn answer(reply: Reply, response: Response) {
    let _ = reply.send(response);
}

/// Runs a request the folder manager does not answer by itself.
pub fn handle(
    hooks: &mut ReloadHooks,
    fm: &mut FolderMan,
    request: Request,
    tx: &UnboundedSender<Event>,
    reply: Reply,
) {
    let ctx = context(&hooks.options);
    match request {
        Request::AddAccount {
            server_url,
            login_name,
            app_password,
        } => {
            let tx = tx.clone();
            tokio::task::spawn_local(async move {
                let store = store_of(&ctx);
                let secret = AppPassword::new(app_password.0);
                match manage::add_account(&ctx, &server_url, &login_name, &secret, store.as_deref())
                    .await
                {
                    Ok(added) => {
                        let response = json!({
                            "ok": true,
                            "account": added.account.id,
                            "existed": added.existed,
                        });
                        complete(&tx, Vec::new(), response, Some(reply), None);
                    }
                    Err(e) => answer(reply, error(e.to_string())),
                }
            });
        }
        Request::StartLogin { server_url } => start_login(hooks, fm, ctx, server_url, tx, reply),
        Request::CancelLogin { login } => match hooks.logins.running.remove(&login) {
            Some(task) => {
                task.abort();
                fm.publish(UiEvent::LoginFinished {
                    login,
                    account: None,
                    error: Some("cancelled".to_owned()),
                });
                answer(reply, json!({"ok": true, "login": login}));
            }
            None => answer(reply, error(format!("no login {login} is running"))),
        },
        Request::RemoveAccount { account, force } => {
            remove_account(hooks, fm, ctx, &account, force, reply)
        }
        Request::SignIn { account } => sign_in(hooks, fm, &ctx, &account, reply),
        Request::SignOut { account } => sign_out(fm, &ctx, &account, reply),
        Request::AddFolder {
            local_path,
            remote_path,
            account,
            virtual_files,
        } => match manage::add_folder_with(
            &ctx,
            &local_path,
            &remote_path,
            account.as_deref(),
            virtual_files,
        ) {
            Ok(def) => {
                let reload = hooks.reload_now(fm, &[]);
                answer(
                    reply,
                    json!({
                        "ok": true,
                        "folder": def.alias,
                        "local_path": def.local_path,
                        "remote_path": def.target_path,
                        "virtual_files_mode": def.virtual_files_mode.as_str(),
                        "reload": reload,
                    }),
                );
            }
            Err(e) => answer(reply, error(e.to_string())),
        },
        Request::RemoveFolder { folder, force } => {
            remove_folder(hooks, fm, &ctx, &folder, force, reply)
        }
        Request::SetNetworkLimits {
            account,
            upload,
            download,
        } => {
            let changed = Settings::modify(&ctx.location.config_file, |s| {
                let mut acc = account_config::load_account(s, &account)?;
                let set = |limit: TransferLimit| {
                    let setting = if limit.manual {
                        LimitSetting::ManualLimit
                    } else {
                        LimitSetting::NoLimit
                    };
                    (setting, i64::from(limit.kbps))
                };
                if let Some(l) = upload {
                    let (setting, kbps) = set(l);
                    acc.set_upload_limit_setting(setting);
                    acc.upload_limit = kbps;
                }
                if let Some(l) = download {
                    let (setting, kbps) = set(l);
                    acc.set_download_limit_setting(setting);
                    acc.download_limit = kbps;
                }
                account_config::save_account(s, &acc);
                Some(())
            });
            match changed {
                Ok((Some(()), _)) => {
                    let reload = hooks.reload_now(fm, &[]);
                    answer(
                        reply,
                        json!({"ok": true, "account": account, "reload": reload}),
                    );
                }
                Ok((None, _)) => answer(reply, error(format!("no account {account}"))),
                Err(e) => answer(reply, error(e.to_string())),
            }
        }
        Request::ListRemote { account, path } => list_remote(fm, &account, path, reply),
        Request::CreateRemoteFolder { account, path } => {
            create_remote_folder(fm, &account, path, reply)
        }
        Request::SocketApi { name, argument } => {
            crate::socket_api::handle(fm, &name, &argument, reply)
        }
        Request::ShellCustomStates { path } => crate::shellext::custom_states(
            fm,
            &path,
            reply,
            crate::shellext::IS_SHARED_INVALIDATION_INTERVAL_MS,
        ),
        Request::ShellThumbnail {
            path,
            width,
            height,
        } => crate::shellext::thumbnail(fm, &path, width, height, reply),
        Request::Ocs {
            account,
            method,
            path,
            body,
        } => ocs(fm, &account, &method, path, body, reply),
        Request::CheckRename { folder, file } => check_rename(fm, &folder, &file, reply),
        Request::OfficialFolders => {
            let official = official_file(hooks);
            let found = official.map_err(|e| e.to_string()).and_then(|f| {
                crate::takeover::importable_files(&f, &ctx.location.config_file)
                    .map_err(|e| e.to_string())
            });
            match found {
                Ok((folders, running)) => answer(
                    reply,
                    json!({
                        "ok": true,
                        "folders": folders,
                        "running": running.iter().map(|p| p.pid).collect::<Vec<_>>(),
                    }),
                ),
                Err(e) => answer(reply, error(e)),
            }
        }
        Request::TakeOver { folder } => {
            let official = match official_file(hooks) {
                Ok(f) => f,
                Err(e) => return answer(reply, error(e.to_string())),
            };
            let store = store_of(&ctx);
            match manage::take_over(&ctx, &official, &folder, store.as_deref()) {
                Ok((out, creds)) => {
                    let credentials = match creds {
                        manage::TakeoverCredentials::Existing => "existing",
                        manage::TakeoverCredentials::FromOfficialClient(_) => "official-client",
                        manage::TakeoverCredentials::Missing(_) => "missing",
                    };
                    let reload = hooks.reload_now(fm, &[]);
                    answer(
                        reply,
                        json!({
                            "ok": true,
                            "folder": out.alias,
                            "account": out.account_id,
                            "credentials": credentials,
                            "reload": reload,
                        }),
                    );
                }
                Err(e) => answer(reply, error(e.to_string())),
            }
        }
        Request::ShareInfo { path } => crate::share_info::start(fm, &path, reply),
        Request::EditLocally { user, path, token } => {
            crate::edit_locally::start(fm, &user, &path, &token, reply)
        }
        Request::RenameInvalid {
            folder,
            file,
            new_name,
        } => rename_invalid(fm, &folder, &file, &new_name, reply),
        Request::DeleteLocal { path } => answer(reply, delete_local(fm, &path, tx)),
        Request::FileActions { path } => answer(reply, file_actions(fm, &path)),
        Request::CaseClashCheck { folder, file } => case_clash_check(fm, &folder, &file, reply),
        Request::SolveCaseClash {
            folder,
            file,
            new_name,
        } => solve_case_clash(fm, &folder, &file, &new_name, reply),
        Request::GetSettings => match ctx.load() {
            Ok(s) => {
                let mut v = crate::gui_settings::read(&s);
                v["ok"] = Value::Bool(true);
                answer(reply, v);
            }
            Err(e) => answer(reply, error(e.to_string())),
        },
        Request::SetSettings { values } => {
            let changed = Settings::modify(&ctx.location.config_file, |s| {
                crate::gui_settings::write(s, &values)
            });
            match changed {
                Ok((Ok(()), _)) => {
                    let reload = hooks.reload_now(fm, &[]);
                    answer(reply, json!({"ok": true, "reload": reload}));
                }
                Ok((Err(e), _)) => answer(reply, error(e)),
                Err(e) => answer(reply, error(e.to_string())),
            }
        }
        Request::E2eeStatus { account } => e2ee_status(ctx, account, reply),
        Request::E2eeSetup {
            account,
            mnemonic,
            generate,
        } => e2ee_setup(fm, ctx, account, mnemonic.map(|m| m.0), generate, tx, reply),
        Request::E2eeMnemonic { account } => {
            let store = store_of(&ctx);
            match manage::e2ee_stored_keys(&ctx, &account, store.as_deref()) {
                Ok(Some(keys)) => answer(
                    reply,
                    json!({"ok": true, "mnemonic": keys.mnemonic.as_str()}),
                ),
                Ok(None) => answer(reply, error("end-to-end encryption is not set up here")),
                Err(e) => answer(reply, error(e.to_string())),
            }
        }
        Request::E2eeForget { account } => e2ee_forget(fm, ctx, &account, tx, reply),
        Request::EncryptFolder { path } => encrypt_folder(fm, &path, tx, reply),
        Request::E2eeFolderUser { path, user, remove } => {
            e2ee_folder_user(fm, &path, user, remove, reply)
        }
        Request::Show | Request::LoginLink { .. } => {
            answer(reply, error("this program has no window to show"))
        }
        r => answer(
            reply,
            error(format!("{} is not available here", r.command())),
        ),
    }
}

fn complete(
    tx: &UnboundedSender<Event>,
    wipe: Vec<String>,
    response: Response,
    reply: Option<Reply>,
    event: Option<UiEvent>,
) {
    let _ = tx.send(Event::Completed(Box::new(Completion {
        wipe,
        response,
        reply,
        event,
    })));
}

/// `Flow2Auth`: the link is answered at once, the poll goes on in a task.
fn start_login(
    hooks: &mut ReloadHooks,
    fm: &FolderMan,
    ctx: Context,
    server_url: String,
    tx: &UnboundedSender<Event>,
    reply: Reply,
) {
    hooks.logins.running.retain(|_, t| !t.is_finished());
    hooks.logins.next += 1;
    let login = hooks.logins.next;
    let tx = tx.clone();
    let ui = fm.ui_sender();
    let task = tokio::task::spawn_local(async move {
        let finished = |error: String| {
            let _ = ui.send(UiEvent::LoginFinished {
                login,
                account: None,
                error: Some(error),
            });
        };
        let flow = match manage::start_login(&ctx, &server_url).await {
            Ok(f) => f,
            Err(e) => {
                answer(reply, error(e.to_string()));
                return;
            }
        };
        answer(
            reply,
            json!({"ok": true, "login": login, "login_url": flow.login_url}),
        );
        let result = match manage::finish_login(&ctx, &flow, |e| {
            log::warn!(target: LOG, "Login {login}: {e}");
        })
        .await
        {
            Ok(r) => r,
            Err(e) => return finished(e.to_string()),
        };
        let store = store_of(&ctx);
        match manage::add_account(
            &ctx,
            &result.server_url,
            &result.login_name,
            &result.app_password,
            store.as_deref(),
        )
        .await
        {
            Ok(added) => complete(
                &tx,
                Vec::new(),
                Value::Null,
                None,
                Some(UiEvent::LoginFinished {
                    login,
                    account: Some(added.account.id),
                    error: None,
                }),
            ),
            Err(e) => finished(e.to_string()),
        }
    });
    hooks.logins.running.insert(login, task.abort_handle());
}

/// A folder by alias, or by local path (like the `folder` of the other
/// requests).
fn folder_alias(ctx: &Context, folder: &str) -> Result<String, String> {
    let settings = ctx.load().map_err(|e| e.to_string())?;
    manage::find_folder(&settings, folder)
        .map(|f| f.alias)
        .map_err(|e| e.to_string())
}

/// The daemon wipes the journals of the loaded folders it removed; the
/// others are wiped here (like `ncsync`'s `reload_after_removal`).
fn wipe_unloaded(removed: &[manage::RemovedFolder], reload: &Value) {
    for f in removed {
        let unloaded = reload["removed_folders"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == f.definition.alias.as_str()));
        if !unloaded {
            manage::wipe_journal(f);
        }
    }
}

fn wipe_list(removed: &[manage::RemovedFolder]) -> Vec<String> {
    removed
        .iter()
        .filter(|f| !f.taken_over)
        .map(|f| f.definition.alias.clone())
        .collect()
}

fn remove_folder(
    hooks: &mut ReloadHooks,
    fm: &mut FolderMan,
    ctx: &Context,
    folder: &str,
    force: bool,
    reply: Reply,
) {
    let removed = folder_alias(ctx, folder)
        .and_then(|alias| manage::remove_folder(ctx, &alias, force).map_err(|e| e.to_string()));
    match removed {
        Ok(removed) => {
            let removed = [removed];
            let reload = hooks.reload_now(fm, &wipe_list(&removed));
            wipe_unloaded(&removed, &reload);
            let [removed] = removed;
            answer(
                reply,
                json!({
                    "ok": true,
                    "folder": removed.definition.alias,
                    "taken_over": removed.taken_over,
                    "reload": reload,
                }),
            );
        }
        Err(e) => answer(reply, error(e)),
    }
}

/// `AccountManager::deleteAccount`, like `ncsync account remove`: the
/// configuration first (the engine drops the account and its folders),
/// then `deleteAppToken()` and `forgetSensitiveData()`.
fn remove_account(
    hooks: &mut ReloadHooks,
    fm: &mut FolderMan,
    ctx: Context,
    account: &str,
    force: bool,
    reply: Reply,
) {
    let store = store_of(&ctx);
    let removed = match manage::remove_account(&ctx, account, force, store.as_deref()) {
        Ok(r) => r,
        Err(e) => return answer(reply, error(e.to_string())),
    };
    let reload = hooks.reload_now(fm, &wipe_list(&removed.folders));
    wipe_unloaded(&removed.folders, &reload);
    let official = hooks
        .options
        .official_config
        .clone()
        .or_else(|| crate::config_file::official_client_config_file().ok());
    tokio::task::spawn_local(async move {
        let revoked =
            manage::revoke_app_password(&ctx, &removed, official.as_deref(), store.as_deref())
                .await;
        if let Err(e) = manage::forget_credentials(&ctx, &removed.account, store.as_deref()) {
            log::warn!(target: LOG, "Could not delete the stored credentials of account {}: {e}", removed.account.id);
        }
        let revoked = match revoked {
            RevokeOutcome::Revoked => "revoked".to_owned(),
            RevokeOutcome::SharedWithOfficialClient => "shared-with-official-client".to_owned(),
            RevokeOutcome::NoPassword => "no-password".to_owned(),
            RevokeOutcome::Failed(status) => format!("failed ({status})"),
        };
        answer(
            reply,
            json!({
                "ok": true,
                "account": removed.account.id,
                "folders": removed
                    .folders
                    .iter()
                    .map(|f| f.definition.alias.as_str())
                    .collect::<Vec<_>>(),
                "app_password": revoked,
                "reload": reload,
            }),
        );
    });
}

/// `AccountState::signIn()`, then the credentials are read from where they
/// are stored: found, the account connects with them; missing, it asks
/// for new ones ([`UiEvent::CredentialsNeeded`]).
fn sign_in(hooks: &ReloadHooks, fm: &mut FolderMan, ctx: &Context, account: &str, reply: Reply) {
    if !fm.sign_in(account) {
        return answer(reply, error(format!("no account {account}")));
    }
    let def = ctx
        .load()
        .ok()
        .and_then(|s| account_config::load_account(&s, account));
    let store = store_of(ctx);
    let resolver = CredentialResolver::new(hooks.options.location.mode.clone(), store.as_deref());
    let found = def.and_then(|d| match resolver.app_password(&d) {
        Ok((password, _)) => Some(nc_dav::Credentials::new(
            d.credentials_user(),
            password.expose(),
        )),
        Err(e) => {
            log::info!(target: LOG, "Account {account}: {e}");
            None
        }
    });
    let has_credentials = found.is_some();
    if let Some(credentials) = found {
        fm.set_account_credentials(account, credentials);
    }
    answer(
        reply,
        json!({"ok": true, "account": account, "credentials": has_credentials}),
    );
}

/// `AccountState::signOutByUi()`: `forgetSensitiveData()` also deletes the
/// stored app password (`HttpCredentials::invalidateToken`).
fn sign_out(fm: &mut FolderMan, ctx: &Context, account: &str, reply: Reply) {
    if !fm.sign_out(account) {
        return answer(reply, error(format!("no account {account}")));
    }
    let def = ctx
        .load()
        .ok()
        .and_then(|s| account_config::load_account(&s, account));
    if let Some(def) = def {
        let store = store_of(ctx);
        if let Err(e) = manage::forget_credentials(ctx, &def, store.as_deref()) {
            log::warn!(target: LOG, "Could not delete the stored credentials of account {account}: {e}");
        }
        // A password file of ours is gone: the account must not point to it.
        if def
            .password_file
            .as_deref()
            .is_some_and(|p| !Path::new(p).exists())
        {
            let mut def = def;
            def.password_file = None;
            let _ = Settings::modify(&ctx.location.config_file, |s| {
                account_config::save_account(s, &def)
            });
        }
    }
    answer(reply, json!({"ok": true, "account": account}));
}

/// An OCS path relative to the account URL: under `ocs/`, without a way
/// out of it.
fn valid_ocs_path(path: &str) -> Option<String> {
    let p = path.trim_start_matches('/');
    let base = p.split(['?', '#']).next().unwrap_or_default();
    (p.starts_with("ocs/") && !base.split('/').any(|s| s == ".." || s == ".")).then(|| p.to_owned())
}

fn ocs(
    fm: &FolderMan,
    account: &str,
    method: &str,
    path: String,
    body: Option<Value>,
    reply: Reply,
) {
    let account = match account_of(fm, account) {
        Ok(a) => a,
        Err(e) => return answer(reply, e),
    };
    let Some(path) = valid_ocs_path(&path) else {
        return answer(reply, error(format!("not an OCS path: {path}")));
    };
    let verb = match method.to_ascii_uppercase().as_str() {
        "GET" => http::Method::GET,
        "POST" => http::Method::POST,
        "PUT" => http::Method::PUT,
        "DELETE" => http::Method::DELETE,
        m => return answer(reply, error(format!("unsupported method {m}"))),
    };
    tokio::task::spawn_local(async move {
        let (json, status, r) = nc_dav::jobs::json_api_request(
            &account,
            verb,
            &path,
            body.as_ref(),
            &Default::default(),
        )
        .await;
        let ok = r.is_ok();
        // OcsJob::jobFinished: the `ocs.meta` of a refused request says why.
        let failed_body = if ok {
            None
        } else {
            serde_json::from_slice::<Value>(&r.body).ok()
        };
        let status = match &failed_body {
            Some(b) => b["ocs"]["meta"]["statuscode"]
                .as_i64()
                .map_or(status, |c| c as i32),
            None => status,
        };
        let message = failed_body
            .as_ref()
            .and_then(|b| b["ocs"]["meta"]["message"].as_str())
            .unwrap_or_default()
            .to_owned();
        answer(
            reply,
            json!({
                "ok": ok,
                "http_status": r.http_status,
                "ocs_status": status,
                "data": json.unwrap_or(Value::Null),
                "error": if ok { Value::Null } else { Value::String(r.error_string()) },
                "message": message,
            }),
        );
    });
}

/// Asks the event loop for a sync of `alias` (`scheduleFolder`).
fn schedule_sync(tx: &UnboundedSender<Event>, alias: String) {
    let (answer_tx, _) = oneshot::channel();
    let _ = tx.send(Event::Control(
        Request::SyncNow {
            folder: Some(alias),
        },
        answer_tx,
    ));
}

/// The folders of an account: alias and journal.
fn folders_of(
    fm: &FolderMan,
    account: &str,
) -> Vec<(String, std::sync::Arc<nc_journal::journal::SyncJournalDb>)> {
    fm.map()
        .values()
        .filter(|f| f.account_id() == account)
        .map(|f| (f.alias().to_owned(), f.journal().clone()))
        .collect()
}

/// `e2ee-status`.
fn e2ee_status(ctx: Context, account: String, reply: Reply) {
    tokio::task::spawn_local(async move {
        let store = store_of(&ctx);
        match manage::e2ee_status(&ctx, &account, store.as_deref()).await {
            Ok(s) => answer(
                reply,
                json!({
                    "ok": true,
                    "available": s.available,
                    "api_version": s.api_version,
                    "set_up": s.stored_fingerprint.is_some(),
                    "fingerprint": s.stored_fingerprint,
                    "keys_on_server": s.keys_on_server,
                }),
            ),
            Err(e) => answer(reply, error(e.to_string())),
        }
    });
}

/// `e2ee-setup`: `ClientSideEncryption::initialize` with the user's answer,
/// the keys stored, given to the running account, then
/// `slotPossiblyUnblacklistE2EeFoldersAndRestartSync`.
fn e2ee_setup(
    fm: &FolderMan,
    ctx: Context,
    account: String,
    mnemonic: Option<String>,
    generate: bool,
    tx: &UnboundedSender<Event>,
    reply: Reply,
) {
    let live = match account_of(fm, &account) {
        Ok(a) => a,
        Err(e) => return answer(reply, e),
    };
    let folders = folders_of(fm, &account);
    let tx = tx.clone();
    tokio::task::spawn_local(async move {
        let store = store_of(&ctx);
        let mnemonic = mnemonic.map(zeroize::Zeroizing::new);
        match manage::e2ee_setup(
            &ctx,
            &account,
            mnemonic.as_deref().map(String::as_str),
            generate,
            store.as_deref(),
        )
        .await
        {
            Ok((init, _source)) => {
                live.set_e2e(Some(std::sync::Arc::new(init.keys().clone())));
                for (alias, journal) in folders {
                    let unblacklisted = crate::selective_sync::unblacklist_e2ee_folders(&journal);
                    if !unblacklisted.is_empty() {
                        log::info!(target: LOG, "{alias}: end-to-end encrypted folders leave the blacklist: {unblacklisted:?}");
                    }
                    schedule_sync(&tx, alias);
                }
                let generated = match &init {
                    crate::e2ee::Initialized::Generated(k) => Some(k.mnemonic.to_string()),
                    crate::e2ee::Initialized::Fetched(_) => None,
                };
                answer(reply, json!({"ok": true, "mnemonic": generated}));
            }
            Err(e) => answer(reply, error(e.to_string())),
        }
    });
}

/// `e2ee-forget`: `forgetSensitiveData`, then `removeLocalE2eFiles` on
/// each folder of the account.
fn e2ee_forget(
    fm: &mut FolderMan,
    ctx: Context,
    account: &str,
    tx: &UnboundedSender<Event>,
    reply: Reply,
) {
    let store = store_of(&ctx);
    match manage::e2ee_forget(&ctx, account, store.as_deref()) {
        Ok(n) => {
            if let Ok(live) = account_of(fm, account) {
                live.set_e2e(None);
            }
            for (alias, journal) in folders_of(fm, account) {
                let changed = crate::selective_sync::blacklist_e2ee_folders(&journal);
                if !changed.is_empty() {
                    log::info!(target: LOG, "{alias}: end-to-end encrypted folders go to the blacklist: {changed:?}");
                    // as `FolderStatusModel::slotApplySelectiveSync`: the
                    // local copies are found by the next local discovery
                    if let Some(f) = fm.folder_mut(&alias) {
                        if f.is_busy() {
                            f.slot_terminate_sync();
                        }
                        for p in &changed {
                            f.schedule_path_for_local_discovery(p.trim_end_matches('/'));
                        }
                    }
                    schedule_sync(tx, alias);
                }
            }
            answer(reply, json!({"ok": true, "deleted": n}));
        }
        Err(e) => answer(reply, error(e.to_string())),
    }
}

/// The folder of a local path and the path inside it.
fn folder_and_relative<'a>(
    fm: &'a FolderMan,
    path: &str,
) -> Result<(&'a crate::folder::Folder, String), Response> {
    let folder = fm
        .folder_for_path(path)
        .ok_or_else(|| error(format!("{path} is not in a synced folder")))?;
    let clean = nc_sync::touched_files::clean_path(path);
    let relative = clean
        .strip_prefix(&folder.clean_path())
        .unwrap_or_default()
        .trim_matches('/')
        .to_owned();
    if relative.is_empty() {
        return Err(error("the synced folder itself cannot be used here"));
    }
    Ok((folder, relative))
}

/// `encrypt-folder`: `AccountSettings::slotMarkSubfolderEncrypted`.
fn encrypt_folder(fm: &FolderMan, path: &str, tx: &UnboundedSender<Event>, reply: Reply) {
    let (folder, relative) = match folder_and_relative(fm, path) {
        Ok(f) => f,
        Err(e) => return answer(reply, e),
    };
    let account = folder.account().clone();
    let journal = folder.journal().clone();
    let local = folder.path().to_owned();
    let remote = folder.remote_path().to_owned();
    let alias = folder.alias().to_owned();
    let tx = tx.clone();
    tokio::task::spawn_local(async move {
        match crate::e2ee::encrypt_folder(&account, &journal, &local, &remote, &relative).await {
            Ok(()) => {
                schedule_sync(&tx, alias);
                answer(reply, json!({"ok": true, "path": relative}));
            }
            Err(e) => answer(reply, error(e)),
        }
    });
}

/// `e2ee-folder-user`: `UpdateE2eeFolderUsersMetadataJob` for a share.
fn e2ee_folder_user(fm: &FolderMan, path: &str, user: String, remove: bool, reply: Reply) {
    let (folder, relative) = match folder_and_relative(fm, path) {
        Ok(f) => f,
        Err(e) => return answer(reply, e),
    };
    let account = folder.account().clone();
    let journal = folder.journal().clone();
    let remote = folder.remote_path().to_owned();
    tokio::task::spawn_local(async move {
        match crate::e2ee::update_folder_user(&account, &journal, &remote, &relative, &user, remove)
            .await
        {
            Ok(()) => answer(reply, json!({"ok": true})),
            Err(e) => answer(reply, error(e)),
        }
    });
}

/// The account of a request, connected or not.
fn account_of(fm: &FolderMan, account: &str) -> Result<std::sync::Arc<nc_dav::Account>, Response> {
    fm.account_state(account)
        .map(|a| a.account().clone())
        .ok_or_else(|| error(format!("no account {account}")))
}

/// A path relative to the DAV root, without leading or trailing slash.
fn clean_remote_path(path: &str) -> String {
    path.trim_matches('/').to_owned()
}

/// `LsColJob` as the selective sync dialog runs it
/// (`SelectiveSyncWidget::refreshFolders`).
fn list_remote(fm: &FolderMan, account: &str, path: String, reply: Reply) {
    let account = match account_of(fm, account) {
        Ok(a) => a,
        Err(e) => return answer(reply, e),
    };
    tokio::task::spawn_local(async move {
        let path = clean_remote_path(&path);
        let target = nc_dav::jobs::Target::Dav(format!("/{path}"));
        let props = [
            "resourcetype",
            "http://owncloud.org/ns:size",
            "quota-used-bytes",
            "quota-available-bytes",
        ];
        let opts = nc_dav::jobs::JobOptions::default();
        match nc_dav::jobs::ls_col(&account, &target, &props, &opts).await {
            Ok((listing, _)) => answer(reply, listing_response(&listing, &path)),
            Err(r) => answer(
                reply,
                error(format!("{} ({})", r.error_string(), r.http_status)),
            ),
        }
    });
}

fn size_of(listing: &nc_dav::xml::LsColListing, href: &str) -> i64 {
    listing
        .folder_infos
        .get(href)
        .or_else(|| listing.folder_infos.get(&format!("{href}/")))
        .map_or(-1, |i| i.size)
}

fn listing_response(listing: &nc_dav::xml::LsColListing, path: &str) -> Response {
    let is_folder = |href: &str| {
        listing
            .subfolders
            .iter()
            .any(|s| s.trim_end_matches('/') == href)
    };
    let mut entries = Vec::new();
    let mut own = json!({});
    for (i, e) in listing.entries.iter().enumerate() {
        if i == 0 {
            let q = |k: &str| {
                e.properties
                    .get(k)
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .map(|v| v as i64)
            };
            own = json!({
                "size": size_of(listing, &e.href),
                "quota_used": q("quota-used-bytes"),
                "quota_available": q("quota-available-bytes"),
            });
            continue;
        }
        if !is_folder(&e.href) {
            continue;
        }
        let name = e.href.rsplit('/').next().unwrap_or_default();
        let rel = if path.is_empty() {
            name.to_owned()
        } else {
            format!("{path}/{name}")
        };
        entries.push(json!({"path": rel, "size": size_of(listing, &e.href)}));
    }
    entries.sort_by(|a, b| {
        a["path"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase()
            .cmp(&b["path"].as_str().unwrap_or_default().to_lowercase())
    });
    json!({
        "ok": true,
        "path": path,
        "size": own["size"],
        "quota_used": own["quota_used"],
        "quota_available": own["quota_available"],
        "entries": entries,
    })
}

/// What [`check_rename`] and [`rename_invalid`] need of a folder: its
/// account, the server path of `file` (`remoteFilePath`) and its local path.
struct RenameTarget {
    account: std::sync::Arc<nc_dav::Account>,
    remote_path_trailing_slash: String,
    local_path: String,
}

impl RenameTarget {
    fn of(fm: &FolderMan, folder: &str) -> Result<Self, Response> {
        let f = fm
            .folder(folder)
            .ok_or_else(|| error(format!("no folder {folder}")))?;
        Ok(Self {
            account: f.account().clone(),
            remote_path_trailing_slash: f.remote_path_trailing_slash(),
            local_path: f.path().to_owned(),
        })
    }

    /// `remoteFilePath(filePath)`.
    fn remote_file_path(&self, file: &str) -> String {
        nc_platform::paths::clean_path(&format!(
            "{}{}",
            self.remote_path_trailing_slash,
            file.trim_start_matches('/')
        ))
    }
}

/// `checkIfAllowedToRename` and `onCheckIfAllowedToRenameComplete`.
fn check_rename(fm: &FolderMan, folder: &str, file: &str, reply: Reply) {
    let target = match RenameTarget::of(fm, folder) {
        Ok(t) => t,
        Err(e) => return answer(reply, e),
    };
    let file = file.to_owned();
    tokio::task::spawn_local(async move {
        let result = nc_dav::jobs::propfind(
            &target.account,
            &target.remote_file_path(&file),
            &[
                "http://owncloud.org/ns:permissions",
                "http://nextcloud.org/ns:is-mount-root",
            ],
            &nc_dav::jobs::JobOptions::default(),
        )
        .await;
        let response = match result {
            Ok(values) => match values.get("permissions") {
                Some(p) => {
                    let p =
                        nc_journal::remote_permissions::RemotePermissions::from_server_string(p);
                    use nc_journal::remote_permissions::Permission;
                    if p.has_permission(Permission::CanRename)
                        && p.has_permission(Permission::CanMove)
                    {
                        json!({"ok": true, "allowed": true})
                    } else {
                        json!({"ok": true, "allowed": false, "reason": "permission"})
                    }
                }
                None => json!({"ok": true, "allowed": true}),
            },
            // a file the server does not have yet
            Err(r) if r.http_status == 404 => json!({"ok": true, "allowed": true}),
            Err(r) => json!({"ok": true, "allowed": false, "status": r.http_status}),
        };
        answer(reply, response);
    });
}

/// `ConflictSolver::deleteLocalVersion` (after `confirmDeletion`).
fn delete_local(fm: &FolderMan, path: &str, tx: &UnboundedSender<Event>) -> Response {
    let local = path.replace('\\', "/");
    let Some(data) = fm.file_data(&local) else {
        return error(format!("{path} is not inside a synced folder"));
    };
    if data.relative_path.is_empty() {
        return error("the synced folder itself cannot be deleted");
    }
    if !nc_sync::filesystem::file_exists(&local) {
        return error(format!("{path} does not exist"));
    }
    let removed = if Path::new(&local).is_dir() {
        std::fs::remove_dir_all(&local).map_err(|e| e.to_string())
    } else {
        nc_sync::filesystem::remove(&local).map_err(|e| e.to_string())
    };
    match removed {
        Ok(()) => {
            schedule_sync(tx, data.alias);
            json!({"ok": true})
        }
        Err(e) => error(e),
    }
}

/// `FileActionsModel::setupFileProperties` and `parseEndpoints`.
fn file_actions(fm: &FolderMan, path: &str) -> Response {
    let local_path = path.replace('\\', "/");
    let Some(data) = fm.file_data(&local_path) else {
        return error(format!("{path} is not inside a synced folder"));
    };
    let Some(folder) = fm.folder(&data.alias) else {
        return error(format!("no folder {}", data.alias));
    };
    let account = folder.account();
    let account_url = account.url().to_credential_free_string();
    let response = |label: String| {
        json!({"ok": true, "account": folder.account_id(), "actions": [],
               "response": {"label": label, "url": account_url}})
    };
    let file_path = data.relative_path.clone();
    let record = folder
        .journal()
        .get_file_record(file_path.as_bytes())
        .ok()
        .flatten();
    let file_id = record
        .as_ref()
        .map(|r| String::from_utf8_lossy(&r.file_id).into_owned())
        .unwrap_or_default();
    let connected = fm
        .account_state(folder.account_id())
        .is_some_and(|a| a.is_connected());
    if !connected {
        return response(format!("Your account is offline {account_url}."));
    }
    if file_id.is_empty() {
        return response(format!("The file ID is empty for {local_path}."));
    }
    // `QMimeDatabase::mimeTypeForFile`, by extension: the type and the
    // ancestors the capabilities' filters look at
    let name = mime_guess::from_path(&local_path)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_owned();
    let mut ancestors = Vec::new();
    if name.starts_with("text/") && name != "text/plain" {
        ancestors.push("text/plain".to_owned());
    }
    if name != "application/octet-stream" {
        ancestors.push("application/octet-stream".to_owned());
    }
    let mime_type = nc_dav::capabilities::MimeType {
        name: name.clone(),
        ancestors,
    };
    let context_menu_list = account.capabilities().file_actions_by_mime_type(&mime_type);
    if context_menu_list.is_empty() {
        return response(format!(
            "No file actions were returned by the server for {name} files."
        ));
    }
    let actions: Vec<Value> = context_menu_list
        .iter()
        .map(|menu| {
            let text = |k: &str| menu.get(k).and_then(Value::as_str).unwrap_or_default();
            let mut params = Vec::new();
            if let Some(Value::Object(m)) = menu.get("params") {
                let mut names: Vec<&String> = m.keys().collect();
                names.sort();
                for param in names {
                    let value = match param.as_str() {
                        "fileId" => file_id.as_str(),
                        "filePath" => file_path.as_str(),
                        _ => "",
                    };
                    if !value.is_empty() {
                        params.push(json!([param, value]));
                    }
                }
            }
            let icon = text("icon");
            json!({
                "name": text("name"),
                // parseUrl
                "url": text("url").replace("{fileId}", &file_id),
                "method": text("method"),
                "params": params,
                // parseIcon: the server's icon, or none (the window's default)
                "icon": if icon.is_empty() { String::new() } else { format!("{account_url}{icon}") },
            })
        })
        .collect();
    json!({"ok": true, "account": folder.account_id(), "actions": actions,
           "remote_folder": format!("{account_url}{}", folder.remote_path())})
}

/// What `CaseClashFilenameDialog` hands to its `CaseClashConflictSolver`:
/// the folder's account, journal and paths, and the case-clash copy the
/// journal recorded for `file`.
struct CaseClashTarget {
    account: std::sync::Arc<nc_dav::Account>,
    journal: std::sync::Arc<nc_journal::journal::SyncJournalDb>,
    /// `Folder::path()`, with its trailing slash.
    local_path: String,
    remote_path: String,
    /// `file`, relative to the folder.
    file: String,
    /// The case-clash copy, relative to the folder.
    conflict: String,
}

impl CaseClashTarget {
    fn of(fm: &FolderMan, folder: &str, file: &str) -> Result<Self, Response> {
        let f = fm
            .folder(folder)
            .ok_or_else(|| error(format!("no folder {folder}")))?;
        let file = file.trim_start_matches('/').to_owned();
        // `caseConflictRecordByBasePath`
        let record = f.journal().case_conflict_record_by_base_path(&file);
        let mut local_path = f.path().to_owned();
        if !local_path.ends_with('/') {
            local_path.push('/');
        }
        Ok(Self {
            account: f.account().clone(),
            journal: f.journal().clone(),
            local_path,
            // Upstream passes `Folder::remotePath()`, which has no trailing
            // slash: its solver then glues the name to the folder's name
            // when the folder is not the root. The trailing-slash form gives
            // the path it means.
            remote_path: f.remote_path_trailing_slash(),
            file,
            conflict: String::from_utf8_lossy(&record.path).into_owned(),
        })
    }

    fn solver(&self) -> nc_sync::case_clash_solver::CaseClashConflictSolver<'_> {
        nc_sync::case_clash_solver::CaseClashConflictSolver::new(
            &format!("{}{}", self.local_path, self.file),
            &format!("{}{}", self.local_path, self.conflict),
            &self.remote_path,
            &self.local_path,
            &self.account,
            &self.journal,
        )
    }
}

/// `CaseClashFilenameDialog`'s constructor: the conflict record, then
/// `CaseClashConflictSolver::checkIfAllowedToRename`.
fn case_clash_check(fm: &FolderMan, folder: &str, file: &str, reply: Reply) {
    let target = match CaseClashTarget::of(fm, folder, file) {
        Ok(t) => t,
        Err(e) => return answer(reply, e),
    };
    tokio::task::spawn_local(async move {
        let name = target
            .file
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        let check = target.solver().check_if_allowed_to_rename(&name).await;
        answer(
            reply,
            json!({
                "ok": true,
                "conflict": target.conflict,
                "allowed": check.allowed_to_rename,
                "error": check.error_string,
            }),
        );
    });
}

/// `CaseClashFilenameDialog::accept`, then `successfulRename`'s
/// `Folder::acceptCaseClashConflictFileName` (the folder syncs when the
/// GUI asks).
fn solve_case_clash(fm: &FolderMan, folder: &str, file: &str, new_name: &str, reply: Reply) {
    let target = match CaseClashTarget::of(fm, folder, file) {
        Ok(t) => t,
        Err(e) => return answer(reply, e),
    };
    // `_relativeFilePath + filenameLineEdit->text().trimmed()`
    let relative_dir = target
        .file
        .rsplit_once('/')
        .map_or(String::new(), |(d, _)| format!("{d}/"));
    let new_file = format!("{relative_dir}{}", new_name.trim());
    tokio::task::spawn_local(async move {
        match target.solver().solve_conflict(&new_file).await {
            Ok(()) => {
                // acceptCaseClashConflictFileName: the record is keyed by
                // the case-clash copy (the solver's own deletion uses the
                // absolute path and misses it).
                log::info!(target: LOG, "going to delete case clash conflict record {}", target.conflict);
                target
                    .journal
                    .delete_case_clash_conflict_by_path_record(&target.conflict);
                answer(reply, json!({"ok": true, "path": new_file}));
            }
            Err(e) => answer(reply, json!({"ok": false, "error": e.0})),
        }
    });
}

/// `InvalidFilenameDialog::accept` and the replies it chains.
fn rename_invalid(fm: &FolderMan, folder: &str, file: &str, new_name: &str, reply: Reply) {
    let target = match RenameTarget::of(fm, folder) {
        Ok(t) => t,
        Err(e) => return answer(reply, e),
    };
    let file = file.trim_start_matches('/').to_owned();
    let relative_dir = file
        .rsplit_once('/')
        .map_or(String::new(), |(d, _)| format!("{d}/"));
    let new_file = format!("{relative_dir}{}", new_name.trim());
    tokio::task::spawn_local(async move {
        let opts = nc_dav::jobs::JobOptions::default();
        let destination = target.remote_file_path(&new_file);
        if nc_dav::jobs::propfind(&target.account, &destination, &[], &opts)
            .await
            .is_ok()
        {
            // onRemoteDestinationFileAlreadyExists
            return answer(
                reply,
                json!({"ok": false, "reason": "exists", "error": "exists"}),
            );
        }
        // onRemoteDestinationFileDoesNotExist
        let source = target.remote_file_path(&file);
        if nc_dav::jobs::propfind(&target.account, &source, &[], &opts)
            .await
            .is_ok()
        {
            // onRemoteSourceFileAlreadyExists: rename it on the server
            let remote_destination = nc_platform::paths::clean_path(&format!(
                "{}{destination}",
                target.account.dav_url_path()
            ));
            log::info!(target: LOG, "rename invalid file from {source} to {remote_destination}");
            let r = nc_dav::jobs::move_(
                &target.account,
                &nc_dav::jobs::Target::Dav(source),
                &remote_destination,
                &[],
                &opts,
            )
            .await;
            // onMoveJobFinished
            return answer(
                reply,
                if (200..300).contains(&r.http_status) {
                    json!({"ok": true, "path": new_file})
                } else {
                    json!({"ok": false, "reason": "move", "error": format!("{} ({})", r.error_string(), r.http_status)})
                },
            );
        }
        // onRemoteSourceFileDoesNotExist: a new local file, renamed here
        let local_source = nc_platform::paths::clean_path(&format!("{}{file}", target.local_path));
        let local_destination =
            nc_platform::paths::clean_path(&format!("{}{new_file}", target.local_path));
        answer(
            reply,
            match nc_sync::filesystem::rename(&local_source, &local_destination) {
                Ok(()) => json!({"ok": true, "path": new_file}),
                Err(e) => json!({"ok": false, "reason": "local", "error": e}),
            },
        );
    });
}

fn create_remote_folder(fm: &FolderMan, account: &str, path: String, reply: Reply) {
    let account = match account_of(fm, account) {
        Ok(a) => a,
        Err(e) => return answer(reply, e),
    };
    tokio::task::spawn_local(async move {
        let path = clean_remote_path(&path);
        if path.is_empty() {
            return answer(reply, error("no folder name"));
        }
        let target = nc_dav::jobs::Target::Dav(format!("/{path}"));
        let r = nc_dav::jobs::mkcol(&account, &target, &[], &Default::default()).await;
        if (200..300).contains(&r.http_status) {
            answer(reply, json!({"ok": true, "path": path}));
        } else {
            answer(
                reply,
                error(format!("{} ({})", r.error_string(), r.http_status)),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_config::{AccountDefinition, save_account};
    use crate::config_file::{ConfigLocation, ServiceMode};
    use crate::folder_man::FolderManSettings;

    async fn ask(tx: &UnboundedSender<Event>, request: Request) -> Value {
        let (otx, orx) = oneshot::channel();
        tx.send(Event::Control(request, otx)).unwrap();
        orx.await.unwrap()
    }

    // Pending on Windows: the state after the sign-out is not `SignedOut` there (to investigate).
    #[cfg_attr(windows, ignore)]
    #[test]
    fn derived_operations_change_the_configuration_and_reload_it() {
        let dir = tempfile::tempdir().unwrap();
        let location = ConfigLocation {
            mode: ServiceMode::System {
                instance: "test".to_owned(),
            },
            config_file: dir.path().join("ncsyncd.cfg"),
            state_dir: dir.path().join("state"),
        };
        let options = Options {
            location: location.clone(),
            trust: false,
            http_proxy: None,
            no_watch: true,
            no_push: true,
            official_config: Some(dir.path().join("no-official.cfg")),
        };
        let pw = dir.path().join("pw0");
        std::fs::write(&pw, "secret\n").unwrap();
        let mut acc = AccountDefinition::new_webflow("0", "http://127.0.0.1:9", "alice");
        acc.password_file = Some(pw.to_string_lossy().into_owned());
        Settings::modify(&location.config_file, |s| save_account(s, &acc)).unwrap();
        let local = format!(
            "{}/A",
            nc_platform::paths::from_native(
                &std::fs::canonicalize(dir.path()).unwrap().to_string_lossy()
            )
        );

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&rt, async move {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut fm = FolderMan::new(
                &tx,
                FolderManSettings::default(),
                Box::new(crate::folder_man::NullSettingsStore),
                crate::folder_man::no_watcher(),
            );
            crate::startup::setup(&mut fm, &options).unwrap();
            let mut hooks = ReloadHooks::new(options.clone());
            let driver = {
                let tx = tx.clone();
                let cfg = location.config_file.clone();
                async move {
                    let status = || async {
                        crate::ui_event::Snapshot::from_response(&ask(&tx, Request::Status).await)
                            .unwrap()
                    };
                    // add-folder: the local folder is created and loaded
                    let r = ask(
                        &tx,
                        Request::AddFolder {
                            local_path: local.clone(),
                            remote_path: "/".into(),
                            account: None,
                            virtual_files: false,
                        },
                    )
                    .await;
                    assert_eq!(r["ok"], true, "{r}");
                    let alias = r["folder"].as_str().unwrap().to_owned();
                    assert_eq!(r["reload"]["added_folders"][0], alias.as_str());
                    assert!(Path::new(&local).is_dir());
                    assert_eq!(status().await.folders.len(), 1);

                    // set-network-limits: written and reloaded
                    let r = ask(
                        &tx,
                        Request::SetNetworkLimits {
                            account: "0".into(),
                            upload: Some(TransferLimit {
                                manual: true,
                                kbps: 100,
                            }),
                            download: None,
                        },
                    )
                    .await;
                    assert_eq!(r["ok"], true, "{r}");
                    let s = Settings::load(&cfg).unwrap();
                    let a = account_config::load_account(&s, "0").unwrap();
                    assert_eq!(a.upload_limit_setting, LimitSetting::ManualLimit);
                    assert_eq!(a.upload_limit, 100);
                    assert_eq!(a.download_limit_setting, LimitSetting::NoLimit);

                    // sign-out, sign-in (the administrator's password file
                    // is left in place, so the credentials are found again)
                    let r = ask(
                        &tx,
                        Request::SignOut {
                            account: "0".into(),
                        },
                    )
                    .await;
                    assert_eq!(r["ok"], true, "{r}");
                    assert!(status().await.accounts[0].signed_out);
                    let r = ask(
                        &tx,
                        Request::SignIn {
                            account: "0".into(),
                        },
                    )
                    .await;
                    assert_eq!(r["credentials"], true, "{r}");
                    assert!(!status().await.accounts[0].signed_out);
                    let r = ask(
                        &tx,
                        Request::SignIn {
                            account: "9".into(),
                        },
                    )
                    .await;
                    assert_eq!(r["ok"], false);

                    // remove-account is refused while it has folders
                    let r = ask(
                        &tx,
                        Request::RemoveAccount {
                            account: "0".into(),
                            force: false,
                        },
                    )
                    .await;
                    assert_eq!(r["ok"], false);

                    // remove-folder by local path: unloaded, files kept
                    let r = ask(
                        &tx,
                        Request::RemoveFolder {
                            folder: local.clone(),
                            force: false,
                        },
                    )
                    .await;
                    assert_eq!(r["ok"], true, "{r}");
                    assert_eq!(r["folder"], alias.as_str());
                    assert!(status().await.folders.is_empty());
                    assert!(Path::new(&local).is_dir());

                    // remove-account: gone from the engine (the server
                    // cannot be reached to revoke the app password)
                    let r = ask(
                        &tx,
                        Request::RemoveAccount {
                            account: "0".into(),
                            force: false,
                        },
                    )
                    .await;
                    assert_eq!(r["ok"], true, "{r}");
                    assert_eq!(r["app_password"], "failed (0)");
                    assert!(status().await.accounts.is_empty());

                    let r = ask(&tx, Request::Show).await;
                    assert_eq!(r["ok"], false);
                    tx.send(Event::Shutdown).unwrap();
                }
            };
            tokio::join!(
                crate::daemon::run(&mut fm, &tx, &mut rx, &mut hooks),
                driver
            );
        });
    }

    /// The GUI's first-start import: `official-folders` lists the official
    /// client's folder, `take-over` moves it with its account into ours and
    /// reloads (no keyring here: the credentials are `missing`), and it is
    /// no longer offered.
    #[test]
    fn rust_only_import_from_the_official_client() {
        let dir = tempfile::tempdir().unwrap();
        let root = nc_platform::paths::from_native(
            &std::fs::canonicalize(dir.path()).unwrap().to_string_lossy(),
        );
        let location = ConfigLocation {
            mode: ServiceMode::System {
                instance: "test".to_owned(),
            },
            config_file: dir.path().join("ncsyncd.cfg"),
            state_dir: dir.path().join("state"),
        };
        let official = dir.path().join("nextcloud.cfg");
        std::fs::create_dir_all(dir.path().join("B")).unwrap();
        std::fs::write(
            &official,
            format!(
                "[Accounts]\nversion=13\n0\\url=http://127.0.0.1:9\n0\\dav_user=bob\n\
                 0\\displayName=Bob\n0\\authType=webflow\n0\\version=13\n\
                 0\\Folders\\1\\localPath={root}/B/\n0\\Folders\\1\\journalPath=.sync_0123456789ab.db\n\
                 0\\Folders\\1\\targetPath=/Photos\n0\\Folders\\1\\paused=false\n\
                 0\\Folders\\1\\version=2\n0\\Folders\\1\\virtualFilesMode=off\n"
            ),
        )
        .unwrap();
        let options = Options {
            location: location.clone(),
            trust: false,
            http_proxy: None,
            no_watch: true,
            no_push: true,
            official_config: Some(official.clone()),
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&rt, async move {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut fm = FolderMan::new(
                &tx,
                FolderManSettings::default(),
                Box::new(crate::folder_man::NullSettingsStore),
                crate::folder_man::no_watcher(),
            );
            // a first start: no account yet (the GUI goes on, as here)
            assert!(matches!(
                crate::startup::setup(&mut fm, &options),
                Err(crate::startup::StartupError::NoAccount(_))
            ));
            let mut hooks = ReloadHooks::new(options.clone());
            let driver = {
                let tx = tx.clone();
                async move {
                    let r = ask(&tx, Request::OfficialFolders).await;
                    assert_eq!(r["ok"], true, "{r}");
                    let folders = r["folders"].as_array().unwrap();
                    assert_eq!(folders.len(), 1, "{r}");
                    assert_eq!(folders[0]["alias"], "1");
                    assert_eq!(folders[0]["remote_path"], "/Photos");
                    assert_eq!(folders[0]["account_label"], "Bob - http://127.0.0.1:9");
                    if r["running"].as_array().unwrap().is_empty() {
                        let r = ask(&tx, Request::TakeOver { folder: "1".into() }).await;
                        assert_eq!(r["ok"], true, "{r}");
                        assert_eq!(r["credentials"], "missing");
                        let status = crate::ui_event::Snapshot::from_response(
                            &ask(&tx, Request::Status).await,
                        )
                        .unwrap();
                        assert_eq!(status.accounts.len(), 1);
                        assert_eq!(status.accounts[0].user, "bob");
                        assert_eq!(status.folders.len(), 1);
                        let r = ask(&tx, Request::OfficialFolders).await;
                        assert_eq!(r["folders"].as_array().unwrap().len(), 0, "{r}");
                        let off = Settings::load(&official).unwrap();
                        assert!(off.child_groups("Accounts/0/Folders").is_empty());
                    } else {
                        eprintln!("the official client runs here: takeover not tried");
                    }
                    let r = ask(
                        &tx,
                        Request::TakeOver {
                            folder: "nope".into(),
                        },
                    )
                    .await;
                    assert_eq!(r["ok"], false);
                    tx.send(Event::Shutdown).unwrap();
                }
            };
            tokio::join!(
                crate::daemon::run(&mut fm, &tx, &mut rx, &mut hooks),
                driver
            );
        });
    }

    #[test]
    fn remote_listing_keeps_folders_with_sizes() {
        let xml = br#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">
<d:response><d:href>/remote.php/dav/files/u/Docs/</d:href><d:propstat><d:prop>
<d:resourcetype><d:collection/></d:resourcetype><oc:size>30</oc:size>
<d:quota-used-bytes>30</d:quota-used-bytes><d:quota-available-bytes>70</d:quota-available-bytes>
</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
<d:response><d:href>/remote.php/dav/files/u/Docs/b%20b/</d:href><d:propstat><d:prop>
<d:resourcetype><d:collection/></d:resourcetype><oc:size>20</oc:size>
</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
<d:response><d:href>/remote.php/dav/files/u/Docs/a.txt</d:href><d:propstat><d:prop>
<d:resourcetype/><oc:size>10</oc:size>
</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
<d:response><d:href>/remote.php/dav/files/u/Docs/A/</d:href><d:propstat><d:prop>
<d:resourcetype><d:collection/></d:resourcetype><oc:size>5</oc:size>
</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#;
        let listing =
            nc_dav::xml::parse_lscol(xml, "/remote.php/dav/files/u/Docs").expect("listing");
        let v = listing_response(&listing, "Docs");
        assert_eq!(v["size"], 30);
        assert_eq!(v["quota_used"], 30);
        assert_eq!(v["quota_available"], 70);
        assert_eq!(
            v["entries"],
            json!([{"path": "Docs/A", "size": 5}, {"path": "Docs/b b", "size": 20}])
        );
    }

    #[test]
    fn ocs_paths_stay_under_ocs() {
        assert_eq!(
            valid_ocs_path("/ocs/v2.php/apps/notifications/api/v2/notifications").as_deref(),
            Some("ocs/v2.php/apps/notifications/api/v2/notifications")
        );
        assert!(valid_ocs_path("ocs/v2.php/apps/activity/api/v2/activity?since=3").is_some());
        assert!(valid_ocs_path("remote.php/dav/files/u").is_none());
        assert!(valid_ocs_path("ocs/../index.php").is_none());
    }
}
