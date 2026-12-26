// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The status line of a folder in the language of the interface: the one of
//! the tray tooltip, with the official client's translations.

use nc_daemon::account_state::State;
use nc_daemon::tray_status::FolderMessage;
use nc_daemon::ui_event::FolderSnapshot;
use rust_i18n::t;

/// `AccountState::stateString(state)`.
pub fn account_state(state: State) -> String {
    account_state_in(state, &rust_i18n::locale())
}

fn account_state_in(state: State, locale: &str) -> String {
    let key = match state {
        State::SignedOut => "account_state_signed_out",
        State::Disconnected => "account_state_disconnected",
        State::Connected => "account_state_connected",
        State::ServiceUnavailable => "account_state_service_unavailable",
        State::MaintenanceMode => "account_state_maintenance",
        State::RedirectDetected => "account_state_redirect",
        State::NetworkError => "account_state_network_error",
        State::ConfigurationError => "account_state_configuration_error",
        State::AskingCredentials => "account_state_asking_credentials",
        State::NeedToSignTermsOfService => "account_state_terms_of_service",
    };
    t!(key, locale = locale).into_owned()
}

/// The line under the name of a folder.
pub fn folder_line(f: &FolderSnapshot) -> String {
    let message = FolderMessage::new(f.status, f.unresolved_conflicts, f.progress.as_ref());
    let locale = &*rust_i18n::locale();
    let text = folder_message(message, locale);
    if f.paused {
        t!("sync_status_with_pause", locale = locale, status = text)
            .trim()
            .to_owned()
    } else if text.is_empty() {
        f.status_string.clone()
    } else {
        text
    }
}

fn folder_message(message: FolderMessage, locale: &str) -> String {
    let (doing, eta_msecs) = match message {
        FolderMessage::Undefined => (t!("sync_status_undefined", locale = locale), None),
        FolderMessage::Waiting => (t!("sync_status_waiting", locale = locale), None),
        FolderMessage::Preparing => (t!("sync_status_preparing", locale = locale), None),
        FolderMessage::SyncingFiles {
            current,
            total,
            eta_msecs,
        } => (
            t!(
                "sync_status_files",
                locale = locale,
                current = current,
                total = total
            ),
            eta_msecs,
        ),
        FolderMessage::SyncingSize { total, eta_msecs } => (
            t!(
                "sync_status_size",
                locale = locale,
                size = crate::selective::human_size(total)
            ),
            eta_msecs,
        ),
        FolderMessage::Running => (t!("sync_status_running", locale = locale), None),
        FolderMessage::Conflicts => (t!("sync_status_conflicts", locale = locale), None),
        FolderMessage::Success => (t!("sync_status_success", locale = locale), None),
        FolderMessage::Error => return String::new(),
        FolderMessage::SetupError => (t!("sync_status_setup_error", locale = locale), None),
        FolderMessage::Cancelled => (t!("sync_status_cancelled", locale = locale), None),
        FolderMessage::Paused => (t!("sync_status_paused", locale = locale), None),
    };
    match eta_msecs {
        None => doing.into_owned(),
        Some(0) => t!("sync_status_few_seconds", locale = locale, status = doing).into_owned(),
        Some(ms) => t!(
            "sync_status_time_left",
            locale = locale,
            status = doing,
            time = duration(ms, locale)
        )
        .into_owned(),
    }
}

/// `Utility::durationToDescriptiveString1`: the most significant unit.
fn duration(msecs: u64, locale: &str) -> String {
    let seconds = msecs as f64 / 1000.0;
    let (key, unit) = if seconds >= 86400.0 {
        ("duration_days", 86400.0)
    } else if seconds >= 3600.0 {
        ("duration_hours", 3600.0)
    } else if seconds >= 60.0 {
        ("duration_minutes", 60.0)
    } else {
        ("duration_seconds", 1.0)
    };
    t!(key, locale = locale, n = (seconds / unit).round() as u64).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_states_in_both_languages() {
        for state in [
            State::SignedOut,
            State::Disconnected,
            State::Connected,
            State::ServiceUnavailable,
            State::MaintenanceMode,
            State::RedirectDetected,
            State::NetworkError,
            State::ConfigurationError,
            State::AskingCredentials,
            State::NeedToSignTermsOfService,
        ] {
            assert_eq!(account_state_in(state, "en"), state.state_string());
            let fr = account_state_in(state, "fr");
            assert!(!fr.contains("account_state") && fr != state.state_string());
        }
    }

    /// Both languages have every line, and the English one is the tray's.
    #[test]
    fn lines_in_both_languages() {
        use FolderMessage as M;
        let all = [
            M::Undefined,
            M::Waiting,
            M::Preparing,
            M::SyncingFiles {
                current: 2,
                total: 5,
                eta_msecs: None,
            },
            M::SyncingFiles {
                current: 2,
                total: 5,
                eta_msecs: Some(0),
            },
            M::SyncingFiles {
                current: 2,
                total: 5,
                eta_msecs: Some(7_200_000),
            },
            M::Running,
            M::Conflicts,
            M::Success,
            M::SetupError,
            M::Cancelled,
            M::Paused,
        ];
        for m in all {
            assert_eq!(folder_message(m, "en"), m.to_string());
            let fr = folder_message(m, "fr");
            assert!(!fr.contains("sync_status") && fr != m.to_string(), "{fr}");
        }
        assert_eq!(
            folder_message(
                M::SyncingFiles {
                    current: 2,
                    total: 5,
                    eta_msecs: Some(7_200_000)
                },
                "fr"
            ),
            "Synchronisation de 2 sur 5 (temps restant : 2 heure(s))"
        );
    }
}
