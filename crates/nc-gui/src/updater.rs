// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The update check (`updater.cpp`, `ocupdater.cpp`: `UpdaterScheduler`,
//! `OCUpdater`, `PassiveUpdateNotifier`, v35.0.5), without I/O: a check 3 s
//! after the start and every `updateCheckInterval` (10 h) when
//! `autoUpdateCheck` allows it, "Check for updates now" by hand, the
//! download states and their texts, and the notification when an update
//! becomes available.
//!
//! The source differs: upstream asks `updates.nextcloud.com` for the
//! official client; ours are this project's GitHub releases, the newest of
//! the update channel ("stable": releases, "beta": pre-releases too). As
//! upstream's `PassiveUpdateNotifier` (Linux, and here every system), the
//! update is only announced with its download page: nothing is downloaded
//! or installed.

use std::time::{Duration, Instant};

use rust_i18n::t;

/// The releases, newest first.
pub const RELEASES_URL: &str =
    "https://api.github.com/repos/Le-Syl21/nextcloud-client-rs/releases?per_page=30";

/// The check 3 s after the start (`QTimer::singleShot(3000, …)`).
const FIRST_CHECK: Duration = Duration::from_secs(3);

/// `OCUpdater::DownloadState` (the states a passive notifier reaches).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadState {
    Unknown,
    CheckingServer,
    UpToDate,
    DownloadTimedOut,
    UpdateOnlyAvailableThroughSystem,
}

/// `UpdateInfo`: the newer version and its page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateInfo {
    /// `versionString()`: the tag without its "v".
    pub version: String,
    /// `web()`: the release page.
    pub web: String,
}

/// The settings a check reads (`ConfigFile`, through `get-settings`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdaterSettings {
    pub skip_update_check: bool,
    pub auto_update_check: bool,
    pub update_check_interval: Duration,
    /// "stable" or "beta".
    pub channel: String,
}

impl Default for UpdaterSettings {
    fn default() -> Self {
        Self {
            skip_update_check: false,
            auto_update_check: true,
            update_check_interval: Duration::from_secs(10 * 3600),
            channel: "stable".to_owned(),
        }
    }
}

impl UpdaterSettings {
    /// From the answer of `get-settings`.
    pub fn from_settings(v: &serde_json::Value) -> Self {
        let d = Self::default();
        Self {
            skip_update_check: v["skipUpdateCheck"]
                .as_bool()
                .unwrap_or(d.skip_update_check),
            auto_update_check: v["autoUpdateCheck"]
                .as_bool()
                .unwrap_or(d.auto_update_check),
            update_check_interval: v["updateCheckInterval"]
                .as_u64()
                .map_or(d.update_check_interval, Duration::from_millis),
            channel: v["updateChannel"].as_str().map_or(d.channel, str::to_owned),
        }
    }
}

/// `Updater::updateCheckAllowed`.
pub fn update_check_allowed(user_initiated: bool, skip: bool, auto: bool) -> bool {
    !skip && (user_initiated || auto)
}

fn version_of(tag: &str) -> Option<semver::Version> {
    semver::Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

/// The newest release of `channel` newer than `current`, from the GitHub
/// answer; `Err` when the answer is not a list of releases
/// (`UpdateInfo::parseString` failing). Drafts are never offered.
pub fn newer_release(
    json: &str,
    channel: &str,
    current: &str,
) -> Result<Option<UpdateInfo>, String> {
    let releases: Vec<serde_json::Value> = serde_json::from_str(json)
        .map_err(|e| format!("Could not parse update information: {e}"))?;
    let current = version_of(current).ok_or_else(|| format!("bad current version {current}"))?;
    let best = releases
        .iter()
        .filter(|r| r["draft"] != true)
        .filter(|r| channel == "beta" || r["prerelease"] != true)
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?;
            let v = version_of(tag)?;
            Some((v, r))
        })
        // A pre-release tag on the stable channel is not offered either.
        .filter(|(v, _)| channel == "beta" || v.pre.is_empty())
        .max_by(|a, b| a.0.cmp(&b.0));
    Ok(best.filter(|(v, _)| *v > current).map(|(v, r)| UpdateInfo {
        version: v.to_string(),
        web: r["html_url"].as_str().unwrap_or_default().to_owned(),
    }))
}

/// A notification to show (`newUpdateAvailable(title, message, web)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Announcement {
    pub title: String,
    pub message: String,
    pub url: String,
}

/// The scheduler and the updater's state.
#[derive(Debug)]
pub struct Updater {
    state: DownloadState,
    info: UpdateInfo,
    next_check: Instant,
    /// The running version (`MIRALL_VERSION_FULL`).
    current: String,
}

impl Updater {
    pub fn new(now: Instant, current: &str) -> Self {
        Self {
            state: DownloadState::Unknown,
            info: UpdateInfo::default(),
            next_check: now + FIRST_CHECK,
            current: current.to_owned(),
        }
    }

    pub fn state(&self) -> DownloadState {
        self.state
    }

    pub fn info(&self) -> &UpdateInfo {
        &self.info
    }

    /// When [`Self::tick`] has something to do.
    pub fn next_deadline(&self) -> Instant {
        self.next_check
    }

    /// `UpdaterScheduler::slotTimerFired`: true when a check starts (the
    /// caller fetches [`RELEASES_URL`]).
    pub fn tick(&mut self, now: Instant, settings: &UpdaterSettings) -> bool {
        if now < self.next_check {
            return false;
        }
        // re-set the check interval if it changed in the config file meanwhile
        self.next_check = now + settings.update_check_interval;
        // consider the skipUpdateCheck and !autoUpdateCheck flags in the config.
        if !update_check_allowed(
            false,
            settings.skip_update_check,
            settings.auto_update_check,
        ) {
            log::info!(target: "nextcloud.gui.updater", "Skipping update check because of config file");
            return false;
        }
        // backgroundCheckForUpdate: no new check once an update is known.
        if self.state == DownloadState::UpdateOnlyAvailableThroughSystem {
            log::info!(target: "nextcloud.gui.updater", "Update is only available through system, skip check.");
            return false;
        }
        self.check_for_update();
        true
    }

    /// "Check for updates now": true when the check starts.
    pub fn check_now(&mut self, settings: &UpdaterSettings) -> bool {
        if !update_check_allowed(true, settings.skip_update_check, settings.auto_update_check)
            || self.state == DownloadState::CheckingServer
        {
            return false;
        }
        self.check_for_update();
        true
    }

    /// `checkForUpdate`.
    fn check_for_update(&mut self) {
        self.set_download_state(DownloadState::CheckingServer);
    }

    /// `slotVersionInfoArrived` and `slotTimedOut`: the answer (or the
    /// error) of the fetch. Returns the notification to show, if any.
    pub fn on_reply(
        &mut self,
        reply: Result<String, String>,
        channel: &str,
    ) -> Option<Announcement> {
        let found = reply.and_then(|body| newer_release(&body, channel, &self.current));
        match found {
            Err(e) => {
                log::warn!(target: "nextcloud.gui.updater", "Failed to reach version check url: {e}");
                self.set_download_state(DownloadState::DownloadTimedOut)
            }
            // PassiveUpdateNotifier::versionInfoArrived
            Ok(None) => {
                log::info!(target: "nextcloud.gui.updater", "Client is on latest version!");
                self.set_download_state(DownloadState::UpToDate)
            }
            Ok(Some(info)) => {
                log::info!(target: "nextcloud.gui.updater", "Client is on older version. We will update!");
                self.info = info;
                self.set_download_state(DownloadState::UpdateOnlyAvailableThroughSystem)
            }
        }
    }

    /// `setDownloadState`: the notification once, when a system update
    /// becomes known.
    fn set_download_state(&mut self, state: DownloadState) -> Option<Announcement> {
        let old = self.state;
        self.state = state;
        (old != DownloadState::UpdateOnlyAvailableThroughSystem
            && state == DownloadState::UpdateOnlyAvailableThroughSystem)
            .then(|| Announcement {
                title: t!("update_check").into_owned(),
                message: self.status_string(),
                url: self.info.web.clone(),
            })
    }

    /// `statusString()` (text form).
    pub fn status_string(&self) -> String {
        let version = &self.info.version;
        match self.state {
            DownloadState::DownloadTimedOut => t!("update_could_not_check").into_owned(),
            DownloadState::UpdateOnlyAvailableThroughSystem => {
                t!("update_available", version = version, url = self.info.web).into_owned()
            }
            DownloadState::CheckingServer => t!("update_checking").into_owned(),
            DownloadState::Unknown => t!("update_unknown").into_owned(),
            DownloadState::UpToDate => t!("update_up_to_date").into_owned(),
        }
    }
}

/// Fetches [`RELEASES_URL`] on a thread of its own; `done` gets the body
/// or the error (30 s at most, as `_timeoutWatchdog`).
pub fn fetch(done: impl FnOnce(Result<String, String>) + Send + 'static) {
    std::thread::spawn(move || {
        let run = || -> Result<String, String> {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            rt.block_on(async {
                let client = reqwest::Client::builder()
                    .user_agent(concat!("nc-client/", env!("CARGO_PKG_VERSION")))
                    .timeout(Duration::from_secs(30))
                    .build()
                    .map_err(|e| e.to_string())?;
                let reply = client
                    .get(RELEASES_URL)
                    .header("Accept", "application/vnd.github+json")
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                if !reply.status().is_success() {
                    return Err(format!("HTTP {}", reply.status()));
                }
                reply.text().await.map_err(|e| e.to_string())
            })
        };
        done(run());
    });
}

#[cfg(test)]
mod tests;
