// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The `nc://` links (`UriSchemeHandler`, `EditLocallyManager`):
//!
//! - `nc://open/<user@host[:port]>/<path>?token=<token>`, "Edit locally"
//!   of the server's web interface: the engine checks the token, syncs and
//!   locks the file ([`nc_daemon::edit_locally`]), then the file is opened
//!   here;
//! - `nc://login/server:<url>`: the account wizard, started on that
//!   server's login page (`OwncloudSetupWizard::runWizardForLoginFlow`).
//!
//! The configured server restrictions of upstream (`overrideServerUrl`)
//! have no equivalent in this port, so every server is accepted.

use nc_daemon::client::EngineClient;
use nc_daemon::control::Request;
use rust_i18n::t;
use serde_json::Value;

/// `APPLICATION_URI_HANDLER_SCHEME`.
pub const SCHEME: &str = "nc";

/// `UriSchemeHandler::Action` with its data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// `OpenLocalEdit`, with `parseEditLocallyUrl`'s inputs.
    OpenLocalEdit {
        user_id: String,
        rel_path: String,
        token: String,
    },
    /// `Login`.
    Login { server_url: String },
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

/// `isValidServerUrl(serverUrl)`: an absolute `http`/`https` URL with a
/// host.
fn is_valid_server_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if host_port.starts_with('[') {
        host_port.split(']').next().unwrap_or_default()
    } else {
        host_port.split(':').next().unwrap_or_default()
    };
    !host.trim_start_matches('[').is_empty()
}

/// `UriSchemeHandler::parseUri(url)` (and `parseEditLocallyUrl` for an
/// `open` link): the action, or the error upstream logs and shows.
pub fn parse(url: &str) -> Result<Action, String> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err("The supplied URL is invalid.".to_owned());
    };
    if scheme != SCHEME {
        return Err("The supplied URL does not use the supported scheme.".to_owned());
    }
    let (before_fragment, _) = rest.split_once('#').unwrap_or((rest, ""));
    let (authority_path, query) = before_fragment
        .split_once('?')
        .unwrap_or((before_fragment, ""));
    let (host, path) = match authority_path.find('/') {
        Some(i) => (&authority_path[..i], &authority_path[i..]),
        None => (authority_path, ""),
    };
    match host.to_lowercase().as_str() {
        "open" => {
            // EditLocallyManager::parseEditLocallyUrl
            let mut split: Vec<String> = path
                .split('/')
                .filter(|s| !s.is_empty())
                .map(decode)
                .collect();
            if split.len() < 2 {
                log::warn!(target: "nextcloud.gui.editlocallymanager", "Invalid URL for file local editing: {}", split.join("/"));
                return Ok(Action::OpenLocalEdit {
                    user_id: String::new(),
                    rel_path: String::new(),
                    token: String::new(),
                });
            }
            let user_id = split.remove(0);
            let token = query
                .split('&')
                .filter_map(|kv| kv.split_once('=').or(Some((kv, ""))))
                .find(|(k, _)| *k == "token")
                .map(|(_, v)| decode(&v.replace('+', " ")))
                .unwrap_or_else(|| {
                    log::warn!(target: "nextcloud.gui.editlocallymanager", "Invalid URL for file local editing: missing token");
                    String::new()
                });
            Ok(Action::OpenLocalEdit {
                user_id,
                rel_path: split.join("/"),
                token,
            })
        }
        "login" => {
            let path = decode(path);
            let Some(server_url) = path.strip_prefix("/server:") else {
                return Err(
                    "The login URL must use the nc://login/server:{server} path.".to_owned(),
                );
            };
            if !is_valid_server_url(server_url) {
                return Err("The login URL contains an invalid server URL.".to_owned());
            }
            Ok(Action::Login {
                server_url: server_url.to_owned(),
            })
        }
        _ => Err("The supplied URL action is not supported.".to_owned()),
    }
}

/// Whether a command-line argument is a link of ours
/// (`Application::parseOptions`).
pub fn is_link(arg: &str) -> bool {
    arg.starts_with("nc://")
}

/// `EditLocallyManager::showError`: a notification, and a message box so
/// that the error is not missed.
fn show_error(message: &str, informative: &str) {
    log::warn!(target: "nextcloud.gui.editlocallymanager", "{message} {informative}");
    crate::notify::show_now(message, informative);
    let _ = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Warning)
        .set_title(crate::autostart::APP_NAME)
        .set_description(format!("{message}\n\n{informative}"))
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

/// The message and informative text of a failed job (the `error` id of
/// [`nc_daemon::edit_locally::ErrorKind`]).
pub fn error_text(answer: &Value) -> (String, String) {
    let detail = answer["detail"].as_str().unwrap_or_default().to_owned();
    match answer["error"].as_str().unwrap_or_default() {
        "validate" => (
            t!("edit_locally_validate").into_owned(),
            t!("edit_locally_try_again").into_owned(),
        ),
        "no-folder" => (t!("edit_locally_no_folder").into_owned(), detail),
        "not-synced" => (t!("edit_locally_not_synced").into_owned(), detail),
        "remote-info" => (t!("edit_locally_remote_info").into_owned(), detail),
        "sync" => (
            t!("edit_locally_start").into_owned(),
            t!("edit_locally_sync").into_owned(),
        ),
        _ => (
            t!("edit_locally_start").into_owned(),
            t!("edit_locally_setup").into_owned(),
        ),
    }
}

/// The notification of the lock (`fileLockProcedureComplete`), if one was
/// asked.
pub fn lock_text(answer: &Value) -> Option<(String, String)> {
    let lock = answer.get("lock")?;
    let name = answer["file_name"].as_str().unwrap_or_default();
    let minutes = lock["minutes"].as_i64().unwrap_or(-1);
    let lasting = if minutes < 0 {
        t!("edit_locally_lock_no_expiry").into_owned()
    } else {
        t!("edit_locally_lock_minutes", minutes = minutes).into_owned()
    };
    match lock["result"].as_str()? {
        "already-locked" => Some((
            t!("edit_locally_already_locked", name = name).into_owned(),
            lasting,
        )),
        "locked" => Some((
            t!("edit_locally_now_locked", name = name).into_owned(),
            lasting,
        )),
        _ => Some((
            t!("edit_locally_lock_failed", name = name).into_owned(),
            lock["error"].as_str().unwrap_or_default().to_owned(),
        )),
    }
}

/// `EditLocallyManager::handleRequest` through the engine (this process'
/// or the running instance's), then `openFile()`. False when it failed.
pub fn edit_locally(client: &dyn EngineClient, user_id: &str, rel_path: &str, token: &str) -> bool {
    let answer = match client
        .request(Request::EditLocally {
            user: user_id.to_owned(),
            path: rel_path.to_owned(),
            token: token.to_owned(),
        })
        .blocking_recv()
    {
        Ok(a) => a,
        Err(_) => {
            show_error(&t!("edit_locally_start"), &t!("edit_locally_setup"));
            return false;
        }
    };
    if answer["ok"] != true {
        let (message, informative) = error_text(&answer);
        show_error(&message, &informative);
        return false;
    }
    if let Some((title, message)) = lock_text(&answer) {
        crate::notify::show_now(&title, &message);
    }
    let path = answer["path"].as_str().unwrap_or_default();
    let local = std::path::PathBuf::from(nc_platform::paths::to_native_separators(path));
    if let Err(e) = opener::open(&local) {
        log::warn!(target: "nextcloud.gui.editlocallyjob", "cannot open {path}: {e}");
        let name = answer["file_name"].as_str().unwrap_or_default();
        show_error(
            &t!("edit_locally_open_failed", name = name),
            &t!("edit_locally_try_again"),
        );
        return false;
    }
    true
}

/// `Utility::registerUriHandlerForLocalEditing()` (Linux): inside an
/// AppImage, makes our desktop entry the `nc://` handler (`xdg-mime
/// default`); installed packages declare it in their desktop entry. On
/// Windows the installer registers it, on macOS `Info.plist`.
pub fn register_uri_handler_for_local_editing() {
    #[cfg(all(unix, not(target_vendor = "apple")))]
    {
        let Some(app_image) = std::env::var_os("APPIMAGE") else {
            // only register x-scheme-handler if running inside appImage
            return;
        };
        if !std::path::Path::new(&app_image).exists() {
            return;
        }
        let desktop_file = format!("{}.desktop", crate::autostart::APP_ID);
        let status = std::process::Command::new("xdg-mime")
            .args([
                "default",
                &desktop_file,
                &format!("x-scheme-handler/{SCHEME}"),
            ])
            .status();
        if let Err(e) = status {
            log::info!(target: "nextcloud.gui.urischemehandler", "xdg-mime: {e}");
        }
    }
}

/// `UriSchemeHandler::showWarning`.
pub fn show_warning(message: &str) {
    crate::notify::show_now(&t!("uri_could_not_handle"), message);
}

#[cfg(test)]
mod tests {
    use super::*;

    // testurischemehandler.cpp (v35), parseUri_data: the rows without the
    // server restriction (which this port does not have).
    #[test]
    fn parse_uri() {
        let login = |s: &str| {
            Ok(Action::Login {
                server_url: s.to_owned(),
            })
        };
        assert_eq!(
            parse("nc://login/server:https://cloud.example.com"),
            login("https://cloud.example.com")
        );
        assert_eq!(
            parse("nc://login/server:https%3A%2F%2Fcloud.example.com"),
            login("https://cloud.example.com")
        );
        assert_eq!(
            parse("nc://LOGIN/server:https://cloud.example.com"),
            login("https://cloud.example.com")
        );
        for invalid in [
            "nc://login/https://cloud.example.com",
            "nc://login/server:",
            "nc://login/server:cloud.example.com",
            "nc://login/server:https://",
            "nc://login/server:ftp://cloud.example.com",
            "nc://addAccount/?serverUrl=https%3A%2F%2Fcloud.example.com",
            "nc://unknown/",
            "https://cloud.example.com",
            "not a url",
        ] {
            assert!(parse(invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            parse("nc://open/admin@cloud.example.com/Documents/file.txt?token=secret"),
            Ok(Action::OpenLocalEdit {
                user_id: "admin@cloud.example.com".to_owned(),
                rel_path: "Documents/file.txt".to_owned(),
                token: "secret".to_owned(),
            })
        );
    }

    #[test]
    fn parse_edit_locally_url() {
        // "nc://open/admin@nextcloud.lan:8080/Photos/lovely.jpg"
        assert_eq!(
            parse("nc://open/admin@nextcloud.lan:8080/Photos/lovely%20photo.jpg?token=abc&x=1"),
            Ok(Action::OpenLocalEdit {
                user_id: "admin@nextcloud.lan:8080".to_owned(),
                rel_path: "Photos/lovely photo.jpg".to_owned(),
                token: "abc".to_owned(),
            })
        );
        // a missing token or path gives empty inputs, refused by the engine
        assert_eq!(
            parse("nc://open/admin@host/file.txt"),
            Ok(Action::OpenLocalEdit {
                user_id: "admin@host".to_owned(),
                rel_path: "file.txt".to_owned(),
                token: String::new(),
            })
        );
        assert_eq!(
            parse("nc://open/admin@host?token=abc"),
            Ok(Action::OpenLocalEdit {
                user_id: String::new(),
                rel_path: String::new(),
                token: String::new(),
            })
        );
        assert!(is_link("nc://open/x"));
        assert!(!is_link("file.nextcloud"));
    }

    #[test]
    fn job_answers_become_upstream_messages() {
        rust_i18n::set_locale("en");
        let (m, i) = error_text(
            &serde_json::json!({"ok": false, "error": "not-synced", "detail": "A/b.txt"}),
        );
        assert_eq!(
            m,
            "Could not find a file for local editing. Make sure its path is valid and it is synced locally."
        );
        assert_eq!(i, "A/b.txt");
        let (m, i) = error_text(&serde_json::json!({"ok": false, "error": "validate"}));
        assert_eq!(
            m,
            "Could not validate the request to open a file from server."
        );
        assert_eq!(i, "Please try again.");
        assert_eq!(
            lock_text(&serde_json::json!({"ok": true, "file_name": "b.txt", "lock": {"result": "locked", "minutes": 30}})),
            Some((
                "File b.txt now locked.".to_owned(),
                "Lock will last for 30 minutes. You can also unlock this file manually once you are finished editing.".to_owned()
            ))
        );
        assert_eq!(
            lock_text(&serde_json::json!({"ok": true, "file_name": "b.txt", "lock": {"result": "already-locked", "minutes": -1}})),
            Some((
                "File b.txt already locked.".to_owned(),
                "Lock has no expiry. You can unlock this file manually once you are finished editing.".to_owned()
            ))
        );
        assert_eq!(
            lock_text(&serde_json::json!({"ok": true, "file_name": "b.txt"})),
            None
        );
    }
}
