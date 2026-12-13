// SPDX-FileCopyrightText: 2021 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Unified search: `UnifiedSearchResultsListModel` and
//! `UnifiedSearchPeopleModel` (src/gui/search) as models without I/O.
//!
//! Every action returns the OCS GET requests to send ([`Op`]); the GUI sends
//! them through the engine's `ocs` request and gives each answer back to
//! `on_reply` with the op's id. An op the model no longer waits for (a search
//! replaced by a newer term: `abortSearchJobs`) is forgotten, and its late
//! answer is ignored. The two `QTimer`s (the 300 ms edit debounce and the
//! 1 s reveal window) are deadlines: the GUI calls `tick(now)` and asks for a
//! repaint at [`SearchModel::next_deadline`].

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use percent_encoding::{percent_decode_str, utf8_percent_encode};
use serde_json::Value;

use crate::share::{QUERY, query};

/// The providers of the account's server.
pub const PROVIDERS: &str = "ocs/v2.php/search/providers";
/// The people of the person filter (`UnifiedSearchPeopleModel`).
pub const SHAREES: &str = "ocs/v2.php/apps/files_sharing/api/v1/sharees";
/// The rows a provider shows in the aggregate view.
pub const AGGREGATE_RESULTS_PER_PROVIDER: usize = 3;
/// The results asked from each provider.
pub const REQUEST_RESULTS_PER_PROVIDER: usize = 10;
/// The edit debounce of the search term.
pub const DEBOUNCE: Duration = Duration::from_millis(300);
/// How long fast providers wait for slower ones placed before them.
pub const REVEAL: Duration = Duration::from_millis(1000);
const MAXIMUM_PEOPLE_RESULTS: usize = 50;

/// A navigation app of the account (`AccountApp`): its id, name and icon.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NavApp {
    pub id: String,
    pub name: String,
    pub icon: String,
}

/// The navigation apps of `core/navigation/apps`, with their icon.
pub fn parse_nav_apps(v: &Value) -> Vec<NavApp> {
    v["data"]["ocs"]["data"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|app| {
                    Some(NavApp {
                        id: app["id"].as_str()?.to_owned(),
                        name: app["name"].as_str()?.to_owned(),
                        icon: app["icon"].as_str().unwrap_or_default().to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What the search needs to know of its account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchAccount {
    pub id: String,
    /// The server URL, without credentials.
    pub url: String,
    pub dav_user: String,
    /// `Account::prettyName()`.
    pub display_name: String,
    pub apps: Vec<NavApp>,
}

/// An OCS GET request to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Op {
    pub id: u64,
    pub path: String,
}

/// `UnifiedSearchResult::Type`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResultType {
    #[default]
    Default,
    ProviderHeader,
    PartialMatchesHeader,
    FetchMoreTrigger,
    RetryFetchMoreTrigger,
}

/// `SearchState`: the top-level presentation state of the results view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchState {
    None,
    Placeholder,
    Skeleton,
    NothingFound,
    Results,
    SearchError,
}

/// `ViewMode`: the results of all providers, or of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Aggregate,
    ProviderDetail,
}

/// `SelectionDirection`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionDirection {
    Previous,
    Next,
    First,
    Last,
}

/// The `errorString` of the model, translated by the GUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchError {
    /// "Search is unavailable while this account is offline."
    Offline,
    /// "Failed to fetch search providers."
    ProvidersFailed,
    /// "No search providers are available."
    NoProviders,
    /// "Search failed for all available sources. Please try again."
    AllFailed,
}

/// The `accessibilityStatus` of the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    None,
    Searching,
    Cleared,
    /// "%1 results in %2".
    ResultsIn(usize, String),
    NoMatching,
    /// "%1 results. Some sources are unavailable."
    ResultsPartial(usize),
    Results(usize),
}

/// The date filter, labelled by the GUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateFilter {
    Today,
    Last7Days,
    Last30Days,
    ThisYear,
    LastYear,
    Custom(Date, Date),
}

/// An active filter (`activeFilters()`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActiveFilter {
    Provider { id: String, label: String },
    Date(DateFilter),
    Person { id: String, label: String },
}

/// A provider of the filter list (`providers()`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub selected: bool,
    pub external: bool,
}

/// What a click on a result opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Open {
    /// The local folder of a file result.
    Local(PathBuf),
    Url(String),
}

/// `UnifiedSearchResult`: a row of the model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchResult {
    pub title: String,
    pub subline: String,
    pub provider_id: String,
    pub provider_name: String,
    pub provider_icon: String,
    pub stable_key: String,
    pub rounded: bool,
    pub selected: bool,
    pub selectable: bool,
    pub order: i64,
    pub resource_url: String,
    pub dark_icons: String,
    pub light_icons: String,
    pub dark_icons_is_thumbnail: bool,
    pub light_icons_is_thumbnail: bool,
    pub partial_match: bool,
    pub has_overflow: bool,
    pub loading: bool,
    pub kind: ResultType,
}

impl SearchResult {
    /// `DarkImagePlaceholderRole` / `LightImagePlaceholderRole`.
    pub fn image_placeholder(&self, dark: bool) -> String {
        image_placeholder_url_for_provider_id(&self.provider_id, dark)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ProviderStatus {
    #[default]
    Idle,
    Loading,
    Blocked,
    Loaded,
    Failed,
}

#[derive(Clone, Debug, Default)]
struct Provider {
    id: String,
    app_id: String,
    name: String,
    icon: String,
    filters: HashSet<String>,
    order: i64,
    discovery_index: usize,
    external: bool,
    status: ProviderStatus,
    entries: Vec<SearchResult>,
    cursor: Value,
    has_more: bool,
    load_more_failed: bool,
    paging: bool,
    partial_match: bool,
}

enum Pending {
    Discovery,
    Search { provider: String, pagination: bool },
}

// The theme icons of `theme.qrc`, for `QFile::exists`.
const THEME_BLACK: &[&str] = &[
    "account-group",
    "activity",
    "add",
    "bell",
    "calendar",
    "caret-down",
    "change",
    "clear",
    "close",
    "comment",
    "confirm",
    "control-next",
    "control-prev",
    "deck",
    "edit",
    "email",
    "error",
    "expand-less-black",
    "filter",
    "folder",
    "folder-group",
    "info",
    "label",
    "more-apps",
    "nc-assistant-app",
    "search",
    "settings",
    "user",
    "warning",
    "wizard-files",
    "wizard-groupware",
    "wizard-talk",
];
const THEME_WHITE: &[&str] = &[
    "activity",
    "add",
    "bell",
    "calendar",
    "caret-down",
    "change",
    "close",
    "comment",
    "confirm",
    "control-next",
    "control-prev",
    "deck",
    "edit",
    "email",
    "error",
    "folder",
    "info",
    "label",
    "more-apps",
    "nc-assistant-app",
    "settings",
    "talk-app",
    "user",
    "warning",
    "wizard-files",
    "wizard-groupware",
];
const THEME_ROOT: &[&str] = &[
    "account",
    "add",
    "advanced",
    "arrow-left",
    "arrow-right",
    "back",
    "backup",
    "change",
    "chevron-double-up",
    "close",
    "confirm",
    "convert_to_text",
    "copy",
    "delete",
    "external",
    "file-clock-outline",
    "file-open",
    "files",
    "globe",
    "info",
    "lock",
    "lock-broken",
    "lock-http",
    "lock-https",
    "magnifying-glass",
    "more",
    "network",
    "pause",
    "person_add",
    "play",
    "public",
    "reply",
    "security",
    "send",
    "settings",
    "share",
    "sync-arrow",
    "talk-app",
];

fn color_icon_path(dark: bool) -> &'static str {
    if dark {
        ":/client/theme/white/"
    } else {
        ":/client/theme/black/"
    }
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(needle)
}

/// `imagePlaceholderUrlForProviderId`.
pub fn image_placeholder_url_for_provider_id(provider_id: &str, dark: bool) -> String {
    let name = if contains_ci(provider_id, "message") || contains_ci(provider_id, "talk") {
        "wizard-talk"
    } else if contains_ci(provider_id, "file") {
        "edit"
    } else if contains_ci(provider_id, "deck") {
        "deck"
    } else if contains_ci(provider_id, "calendar") {
        "calendar"
    } else if contains_ci(provider_id, "mail") {
        "email"
    } else if contains_ci(provider_id, "comment") {
        "comment"
    } else {
        "change"
    };
    format!("{}{name}.svg", color_icon_path(dark))
}

/// `localIconPathFromIconPrefix`.
fn local_icon_path_from_icon_prefix(icon: &str, dark: bool) -> String {
    let name = if contains_ci(icon, "message") || contains_ci(icon, "talk") {
        "wizard-talk"
    } else if contains_ci(icon, "folder") {
        "folder"
    } else if contains_ci(icon, "deck") {
        "deck"
    } else if contains_ci(icon, "contacts") {
        "wizard-groupware"
    } else if contains_ci(icon, "calendar") {
        "calendar"
    } else if contains_ci(icon, "mail") {
        "email"
    } else {
        "change"
    };
    format!("{}{name}.svg", color_icon_path(dark))
}

/// Whether `s` parses as a URL with a scheme (`!QUrl::isRelative()`).
fn has_scheme(s: &str) -> bool {
    url::Url::parse(s).is_ok()
}

/// `iconUrlForDefaultIconName`.
fn icon_url_for_default_icon_name(name: &str, dark: bool) -> String {
    if has_scheme(name) {
        return name.to_owned();
    }
    if name.starts_with("icon-") {
        if let Some(part) = name.split('-').nth(1) {
            let themed = if dark { THEME_WHITE } else { THEME_BLACK };
            if themed.contains(&part) {
                return format!("{}{part}.svg", color_icon_path(dark));
            }
            if THEME_ROOT.contains(&part) {
                return format!(":/client/theme/{part}.svg");
            }
        }
        return local_icon_path_from_icon_prefix(name, dark);
    }
    format!("{}change.svg", color_icon_path(dark))
}

/// `absoluteServerResource`: a server path or a relative URL made absolute
/// against the server URL.
pub fn absolute_server_resource(resource: &str, server_url: &str) -> String {
    if resource.is_empty() {
        return String::new();
    }
    if has_scheme(resource) {
        return resource.to_owned();
    }
    let Ok(mut base) = url::Url::parse(server_url) else {
        return resource.to_owned();
    };
    if resource.starts_with('/') || resource.starts_with('\\') {
        let (path, q) = match resource.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (resource, None),
        };
        base.set_path(path);
        if q.is_some() {
            base.set_query(q);
        }
        base.to_string()
    } else {
        base.join(resource)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| resource.to_owned())
    }
}

/// `normalizedIcon`.
fn normalized_icon(icon: &str, server_url: &str, dark: bool) -> String {
    if icon.is_empty() {
        return String::new();
    }
    if icon.starts_with(":/") {
        return icon.to_owned();
    }
    if icon.starts_with('/') || icon.starts_with('\\') {
        return absolute_server_resource(icon, server_url);
    }
    icon_url_for_default_icon_name(icon, dark)
}

/// `iconsFromThumbnailAndFallbackIcon`: "thumbnail;icon", and whether
/// there is a thumbnail.
fn icons_from_thumbnail_and_fallback_icon(
    thumbnail: &str,
    fallback: &str,
    server_url: &str,
    dark: bool,
) -> (String, bool) {
    let thumbnail = absolute_server_resource(thumbnail, server_url);
    let icon = normalized_icon(fallback, server_url, dark);
    let icons: Vec<&str> = [thumbnail.as_str(), icon.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
    (icons.join(";"), !thumbnail.is_empty())
}

/// `navigationAppIconForResult`: the "Apps" provider shows the icon of the
/// app a result names.
fn navigation_app_icon_for_result(
    apps: &[NavApp],
    provider_id: &str,
    title: &str,
    dark: bool,
) -> String {
    if provider_id != "settings_apps" {
        return String::new();
    }
    match apps
        .iter()
        .find(|a| a.name.to_lowercase() == title.to_lowercase())
    {
        Some(a) if !a.icon.is_empty() => {
            format!("{}{}", a.icon, if dark { "/white" } else { "/black" })
        }
        _ => String::new(),
    }
}

/// `openableResourceUrl`.
pub fn openable_resource_url(resource: &str, account_url: &str) -> String {
    if resource.is_empty() || has_scheme(resource) {
        return resource.to_owned();
    }
    url::Url::parse(account_url)
        .and_then(|b| b.join(resource))
        .map(|u| u.to_string())
        .unwrap_or_else(|_| resource.to_owned())
}

/// `stableKeyForResult`.
fn stable_key_for_result(provider_id: &str, resource_url: &str, index: usize) -> String {
    format!("result:{provider_id}:{resource_url}:{index}")
}

/// A fully decoded query item of a URL (`QUrlQuery::queryItemValue`).
fn query_item(url: &str, key: &str) -> String {
    let Some((_, q)) = url.split_once('?') else {
        return String::new();
    };
    let q = q.split('#').next().unwrap_or_default();
    q.split('&')
        .filter_map(|kv| kv.split_once('=').or(Some((kv, ""))))
        .find(|(k, _)| percent_decode_str(k).decode_utf8_lossy() == key)
        .map(|(_, v)| percent_decode_str(v).decode_utf8_lossy().into_owned())
        .unwrap_or_default()
}

/// `QFileInfo(path).path()` of a server path.
fn parent_path(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".to_owned(),
        Some(i) => path[..i].to_owned(),
        None => ".".to_owned(),
    }
}

fn is_ok(answer: &Value) -> bool {
    answer["ok"] == true
}

fn ocs_data(answer: &Value) -> &Value {
    &answer["data"]["ocs"]["data"]
}

/// `UnifiedSearchResultsListModel`.
pub struct SearchModel {
    account: Option<SearchAccount>,
    connected: bool,
    tz: TimeZone,
    providers: HashMap<String, Provider>,
    provider_order: Vec<String>,
    reveal_order: Vec<String>,
    results: Vec<SearchResult>,
    pending: HashMap<u64, Pending>,
    next_op: u64,
    search_term: String,
    error: Option<SearchError>,
    current_fetch_more_provider: String,
    selected_provider_ids: Vec<String>,
    date: Option<DateFilter>,
    since: Option<Date>,
    until: Option<Date>,
    person_id: String,
    person_name: String,
    detail_provider_id: String,
    selected_stable_key: String,
    aggregate_selected_stable_key: String,
    status: Status,
    waiting_for_search_term_edit_end: bool,
    providers_loading: bool,
    providers_ready: bool,
    pending_search: bool,
    reveal_window_closed: bool,
    external_providers_enabled: bool,
    has_partial_failure: bool,
    selected_row: Option<usize>,
    view_mode: ViewMode,
    debounce_at: Option<Instant>,
    reveal_at: Option<Instant>,
}

impl SearchModel {
    /// A model for `account`; the providers are discovered at once when it
    /// is connected.
    pub fn new(account: Option<SearchAccount>, connected: bool) -> (Self, Vec<Op>) {
        let mut m = Self {
            account: None,
            connected: false,
            tz: TimeZone::system(),
            providers: HashMap::new(),
            provider_order: Vec::new(),
            reveal_order: Vec::new(),
            results: Vec::new(),
            pending: HashMap::new(),
            next_op: 1,
            search_term: String::new(),
            error: None,
            current_fetch_more_provider: String::new(),
            selected_provider_ids: Vec::new(),
            date: None,
            since: None,
            until: None,
            person_id: String::new(),
            person_name: String::new(),
            detail_provider_id: String::new(),
            selected_stable_key: String::new(),
            aggregate_selected_stable_key: String::new(),
            status: Status::None,
            waiting_for_search_term_edit_end: false,
            providers_loading: false,
            providers_ready: false,
            pending_search: false,
            reveal_window_closed: false,
            external_providers_enabled: false,
            has_partial_failure: false,
            selected_row: None,
            view_mode: ViewMode::Aggregate,
            debounce_at: None,
            reveal_at: None,
        };
        let ops = m.set_account(account, connected);
        (m, ops)
    }

    /// The time zone of the date filters (the system's by default).
    pub fn set_time_zone(&mut self, tz: TimeZone) {
        self.tz = tz;
    }

    /// `setAccountState`.
    pub fn set_account(&mut self, account: Option<SearchAccount>, connected: bool) -> Vec<Op> {
        if self.account == account && self.connected == connected {
            return Vec::new();
        }
        let has_account = account.is_some();
        self.account = account;
        self.connected = has_account && connected;
        if self.connected {
            self.error = None;
            self.discover_providers()
        } else {
            self.error = has_account.then_some(SearchError::Offline);
            Vec::new()
        }
    }

    /// The navigation apps changed (`slotNavigationAppsFetched`).
    pub fn set_apps(&mut self, apps: Vec<NavApp>) {
        if let Some(a) = &mut self.account {
            a.apps = apps;
        }
    }

    pub fn account(&self) -> Option<&SearchAccount> {
        self.account.as_ref()
    }

    /// `AccountState::isConnectedChanged`.
    pub fn set_connected(&mut self, connected: bool) -> Vec<Op> {
        let connected = connected && self.account.is_some();
        let was = self.connected;
        self.connected = connected;
        if was && !connected {
            self.abort_search_jobs();
            self.abort_provider_discovery();
            self.debounce_at = None;
            self.waiting_for_search_term_edit_end = false;
            self.reset_provider_runtime();
            self.providers_ready = false;
            self.rebuild_projection();
            self.error = Some(SearchError::Offline);
            Vec::new()
        } else if !was && connected {
            self.error = None;
            self.pending_search = self.has_search_term();
            self.discover_providers()
        } else {
            Vec::new()
        }
    }

    fn op(&mut self, path: String, pending: Pending) -> Op {
        let id = self.next_op;
        self.next_op += 1;
        self.pending.insert(id, pending);
        Op { id, path }
    }

    // --- Accessors ---

    pub fn results(&self) -> &[SearchResult] {
        &self.results
    }

    pub fn row_count(&self) -> usize {
        self.results.len()
    }

    fn in_flight(&self) -> usize {
        self.pending
            .values()
            .filter(|p| matches!(p, Pending::Search { .. }))
            .count()
    }

    pub fn is_search_in_progress(&self) -> bool {
        self.in_flight() > 0 || (self.providers_loading && self.has_search_term())
    }

    pub fn current_fetch_more_in_progress_provider_id(&self) -> &str {
        &self.current_fetch_more_provider
    }

    pub fn search_term(&self) -> &str {
        &self.search_term
    }

    pub fn error(&self) -> Option<SearchError> {
        self.error
    }

    pub fn waiting_for_search_term_edit_end(&self) -> bool {
        self.waiting_for_search_term_edit_end
    }

    pub fn is_fetch_more_in_progress(&self) -> bool {
        !self.current_fetch_more_provider.is_empty()
    }

    pub fn has_search_term(&self) -> bool {
        !self.search_term.trim().is_empty()
    }

    pub fn has_search_error(&self) -> bool {
        self.error.is_some()
    }

    pub fn is_account_connected(&self) -> bool {
        self.account.is_some() && self.connected
    }

    pub fn can_edit_search(&self) -> bool {
        self.is_account_connected()
    }

    pub fn search_state(&self) -> SearchState {
        if !self.results.is_empty() {
            return SearchState::Results;
        }
        if self.has_search_error() && !self.is_search_in_progress() {
            return SearchState::SearchError;
        }
        if !self.has_search_term() {
            return SearchState::Placeholder;
        }
        if self.waiting_for_search_term_edit_end || self.is_search_in_progress() {
            return SearchState::Skeleton;
        }
        SearchState::NothingFound
    }

    pub fn providers(&self) -> Vec<ProviderInfo> {
        self.provider_order
            .iter()
            .filter_map(|id| self.providers.get(id))
            .map(|p| ProviderInfo {
                id: p.id.clone(),
                name: p.name.clone(),
                icon: self.provider_icon(p, false),
                selected: self.selected_provider_ids.contains(&p.id),
                external: p.external,
            })
            .collect()
    }

    pub fn active_filters(&self) -> Vec<ActiveFilter> {
        let mut out: Vec<ActiveFilter> = self
            .selected_provider_ids
            .iter()
            .filter_map(|id| self.providers.get(id))
            .map(|p| ActiveFilter::Provider {
                id: p.id.clone(),
                label: p.name.clone(),
            })
            .collect();
        if let (Some(d), Some(_), Some(_)) = (self.date, self.since, self.until) {
            out.push(ActiveFilter::Date(d));
        }
        if !self.person_id.is_empty() {
            out.push(ActiveFilter::Person {
                id: self.person_id.clone(),
                label: self.person_name.clone(),
            });
        }
        out
    }

    pub fn providers_ready(&self) -> bool {
        self.providers_ready
    }

    pub fn date_filter_available(&self) -> bool {
        self.providers
            .values()
            .any(|p| p.filters.contains("since") && p.filters.contains("until"))
    }

    pub fn people_filter_available(&self) -> bool {
        self.providers
            .values()
            .any(|p| p.filters.contains("person"))
    }

    pub fn has_external_providers(&self) -> bool {
        self.providers.values().any(|p| p.external)
    }

    pub fn external_providers_enabled(&self) -> bool {
        self.external_providers_enabled
    }

    pub fn show_connected_services_action(&self) -> bool {
        self.view_mode == ViewMode::Aggregate
            && self.selected_provider_ids.is_empty()
            && self.has_search_term()
            && self.has_external_providers()
            && !self.is_search_in_progress()
    }

    pub fn has_partial_failure(&self) -> bool {
        self.has_partial_failure
    }

    pub fn view_mode(&self) -> ViewMode {
        self.view_mode
    }

    pub fn detail_provider_name(&self) -> String {
        self.providers
            .get(&self.detail_provider_id)
            .map(|p| p.name.clone())
            .unwrap_or_default()
    }

    pub fn selected_row(&self) -> Option<usize> {
        self.selected_row
    }

    pub fn accessibility_status(&self) -> &Status {
        &self.status
    }

    /// When `tick` has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        match (self.debounce_at, self.reveal_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    // --- Timers ---

    /// Fires the timers that are due.
    pub fn tick(&mut self, now: Instant) -> Vec<Op> {
        let mut ops = Vec::new();
        if self.debounce_at.is_some_and(|t| t <= now) {
            self.debounce_at = None;
            if self.providers_ready {
                ops.extend(self.start_search(now));
            } else {
                self.pending_search = true;
                if !self.providers_loading {
                    ops.extend(self.discover_providers());
                }
            }
            self.waiting_for_search_term_edit_end = false;
        }
        if self.reveal_at.is_some_and(|t| t <= now) {
            self.reveal_at = None;
            self.close_reveal_window();
        }
        ops
    }

    // --- Searching ---

    /// `setSearchTerm`.
    pub fn set_search_term(&mut self, term: &str, now: Instant) {
        if self.search_term == term {
            return;
        }
        self.search_term = term.to_owned();
        self.schedule_search(now);
    }

    fn discover_providers(&mut self) -> Vec<Op> {
        if self.account.is_none() {
            self.error = Some(SearchError::ProvidersFailed);
            return Vec::new();
        }
        if !self.is_account_connected() {
            self.error = Some(SearchError::Offline);
            return Vec::new();
        }
        self.abort_provider_discovery();
        self.providers_loading = true;
        self.providers_ready = false;
        vec![self.op(PROVIDERS.to_owned(), Pending::Discovery)]
    }

    fn provider_discovery_finished(&mut self, answer: &Value, now: Instant) -> Vec<Op> {
        self.providers_loading = false;
        self.providers.clear();
        self.provider_order.clear();
        if !is_ok(answer) {
            self.selected_provider_ids.clear();
            self.error = Some(SearchError::ProvidersFailed);
            return Vec::new();
        }
        let mut app_order: Vec<String> = Vec::new();
        let mut by_app: HashMap<String, Vec<String>> = HashMap::new();
        let mut discovery_index = 0;
        for p in ocs_data(answer).as_array().into_iter().flatten() {
            let id = p["id"].as_str().unwrap_or_default().to_owned();
            let name = p["name"].as_str().unwrap_or_default().to_owned();
            if id.is_empty() || name.is_empty() {
                continue;
            }
            let mut filters = HashSet::new();
            match &p["filters"] {
                Value::Null => {}
                Value::Array(a) => {
                    filters.extend(a.iter().map(|f| f.as_str().unwrap_or_default().to_owned()))
                }
                Value::Object(o) => filters.extend(o.keys().cloned()),
                _ => {}
            }
            if filters.is_empty() {
                filters.insert("term".to_owned());
            }
            let provider = Provider {
                app_id: p["appId"].as_str().unwrap_or(&id).to_owned(),
                icon: p["icon"].as_str().unwrap_or_default().to_owned(),
                order: p["order"].as_i64().unwrap_or(i32::MAX as i64),
                discovery_index,
                external: match &p["isExternalProvider"] {
                    Value::Bool(b) => *b,
                    v => v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("true")),
                },
                filters,
                id: id.clone(),
                name,
                ..Default::default()
            };
            discovery_index += 1;
            if !by_app.contains_key(&provider.app_id) {
                app_order.push(provider.app_id.clone());
            }
            by_app
                .entry(provider.app_id.clone())
                .or_default()
                .push(id.clone());
            self.providers.insert(id, provider);
        }
        let key = |id: &String| {
            let p = &self.providers[id];
            (p.order, p.discovery_index)
        };
        for ids in by_app.values_mut() {
            ids.sort_by_key(key);
        }
        app_order.sort_by_key(|app| key(&by_app[app][0]));
        for app in &app_order {
            self.provider_order.extend(by_app[app].iter().cloned());
        }
        let providers = &self.providers;
        self.selected_provider_ids
            .retain(|id| providers.contains_key(id));
        self.providers_ready = !self.providers.is_empty();
        self.error = (!self.providers_ready).then_some(SearchError::NoProviders);
        if self.pending_search && self.has_search_term() && self.providers_ready {
            self.pending_search = false;
            return self.start_search(now);
        }
        Vec::new()
    }

    fn schedule_search(&mut self, now: Instant) {
        self.abort_search_jobs();
        self.reveal_at = None;
        self.debounce_at = None;
        self.pending_search = false;
        self.reveal_window_closed = false;
        self.reset_provider_runtime();
        self.error = None;
        if self.view_mode != ViewMode::Aggregate {
            self.view_mode = ViewMode::Aggregate;
            self.detail_provider_id.clear();
        }
        self.aggregate_selected_stable_key.clear();
        self.rebuild_projection();
        if self.has_search_term() {
            self.waiting_for_search_term_edit_end = true;
            self.debounce_at = Some(now + DEBOUNCE);
        } else {
            self.waiting_for_search_term_edit_end = false;
            self.status = Status::Cleared;
        }
    }

    fn start_search(&mut self, now: Instant) -> Vec<Op> {
        if !self.is_account_connected() || !self.has_search_term() || !self.providers_ready {
            return Vec::new();
        }
        self.abort_search_jobs();
        self.reveal_order.clear();
        self.reveal_window_closed = false;
        self.reset_provider_runtime();
        self.error = None;
        let mut count = 0;
        for id in self.provider_order.clone() {
            let applicable = self.provider_is_applicable(&self.providers[&id]);
            if !applicable {
                continue;
            }
            let partial = !self.provider_supports_all_content_filters(&self.providers[&id]);
            let p = self.providers.get_mut(&id).expect("ordered provider");
            p.partial_match = partial;
            p.status = ProviderStatus::Loading;
            count += 1;
        }
        if count == 0 {
            self.rebuild_projection();
            self.update_accessibility_status();
            return Vec::new();
        }
        self.reveal_at = Some(now + REVEAL);
        let mut ops = Vec::new();
        for id in self.provider_order.clone() {
            if self.providers[&id].status == ProviderStatus::Loading {
                ops.extend(self.start_search_for_provider(&id, false));
            }
        }
        self.status = Status::Searching;
        ops
    }

    fn start_search_for_provider(&mut self, id: &str, pagination: bool) -> Option<Op> {
        let provider = self.providers.get(id)?;
        let path = format!(
            "{PROVIDERS}/{}/search?{}",
            utf8_percent_encode(id, QUERY),
            self.query_for_provider(provider, pagination)
        );
        let op = self.op(
            path,
            Pending::Search {
                provider: id.to_owned(),
                pagination,
            },
        );
        if pagination {
            let p = self.providers.get_mut(id).expect("checked above");
            p.paging = true;
            p.load_more_failed = false;
            self.current_fetch_more_provider = id.to_owned();
            self.rebuild_projection();
        }
        Some(op)
    }

    fn provider_search_finished(&mut self, id: &str, pagination: bool, answer: &Value) {
        if !self.providers.contains_key(id) {
            return;
        }
        if pagination && self.current_fetch_more_provider == id {
            self.current_fetch_more_provider.clear();
        }
        let parsed = if is_ok(answer) {
            let p = &self.providers[id];
            let first = if pagination { p.entries.len() } else { 0 };
            Some(self.parse_entries(&ocs_data(answer)["entries"], p, first))
        } else {
            None
        };
        let p = self.providers.get_mut(id).expect("checked above");
        if pagination {
            p.paging = false;
        }
        match parsed {
            None if pagination => p.load_more_failed = true,
            None => p.status = ProviderStatus::Failed,
            Some(entries) => {
                let data = ocs_data(answer);
                let has_more =
                    !entries.is_empty() && data["isPaginated"] == true && !data["cursor"].is_null();
                if pagination {
                    p.entries.extend(entries);
                } else {
                    p.entries = entries;
                    p.status = ProviderStatus::Blocked;
                }
                p.has_more = has_more;
                p.cursor = data["cursor"].clone();
                p.load_more_failed = false;
            }
        }
        if !pagination {
            self.promote_ready_providers();
            self.update_aggregate_state();
        } else {
            self.rebuild_projection();
        }
        self.update_accessibility_status();
    }

    fn parse_entries(
        &self,
        entries: &Value,
        provider: &Provider,
        first: usize,
    ) -> Vec<SearchResult> {
        let account_url = self
            .account
            .as_ref()
            .map(|a| a.url.as_str())
            .unwrap_or_default();
        let apps = self
            .account
            .as_ref()
            .map(|a| a.apps.as_slice())
            .unwrap_or_default();
        let mut out = Vec::new();
        let mut index = first;
        for entry in entries.as_array().into_iter().flatten() {
            if out.len() >= REQUEST_RESULTS_PER_PROVIDER {
                break;
            }
            let Some(o) = entry.as_object().filter(|o| !o.is_empty()) else {
                continue;
            };
            let s = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or_default();
            let title = s("title").to_owned();
            let resource_url = openable_resource_url(s("resourceUrl"), account_url);
            let entry_icon = s("icon");
            let fallback = |dark: bool| {
                let nav = navigation_app_icon_for_result(apps, &provider.id, &title, dark);
                if !nav.is_empty() {
                    nav
                } else if entry_icon.is_empty() {
                    self.provider_icon(provider, dark)
                } else {
                    entry_icon.to_owned()
                }
            };
            let dark = icons_from_thumbnail_and_fallback_icon(
                s("thumbnailUrl"),
                &fallback(true),
                account_url,
                true,
            );
            let light = icons_from_thumbnail_and_fallback_icon(
                s("thumbnailUrl"),
                &fallback(false),
                account_url,
                false,
            );
            out.push(SearchResult {
                subline: s("subline").to_owned(),
                provider_id: provider.id.clone(),
                provider_name: provider.name.clone(),
                provider_icon: self.provider_icon(provider, false),
                stable_key: stable_key_for_result(&provider.id, &resource_url, index),
                rounded: o.get("rounded").and_then(Value::as_bool).unwrap_or(false),
                selectable: true,
                order: provider.order,
                title,
                resource_url,
                dark_icons: dark.0,
                light_icons: light.0,
                dark_icons_is_thumbnail: dark.1,
                light_icons_is_thumbnail: light.1,
                ..Default::default()
            });
            index += 1;
        }
        out
    }

    fn promote_ready_providers(&mut self) {
        let mut unresolved_predecessor = false;
        let mut changed = false;
        for id in self.provider_order.clone() {
            if !self.provider_is_applicable(&self.providers[&id]) {
                continue;
            }
            let p = self.providers.get_mut(&id).expect("ordered provider");
            match p.status {
                ProviderStatus::Loading => unresolved_predecessor = true,
                ProviderStatus::Blocked => {
                    if self.reveal_window_closed || !unresolved_predecessor {
                        p.status = ProviderStatus::Loaded;
                        if !self.reveal_order.contains(&id) {
                            self.reveal_order.push(id);
                        }
                        changed = true;
                    } else {
                        unresolved_predecessor = true;
                    }
                }
                _ => {}
            }
        }
        if changed {
            self.rebuild_projection();
        }
    }

    fn close_reveal_window(&mut self) {
        self.reveal_window_closed = true;
        self.promote_ready_providers();
    }

    fn rebuild_projection(&mut self) {
        if let Some(r) = self.selected_row.and_then(|r| self.results.get(r))
            && r.selectable
        {
            self.selected_stable_key = r.stable_key.clone();
        }
        let mut projection = Vec::new();
        match self.providers.get(&self.detail_provider_id) {
            Some(p) if self.view_mode == ViewMode::ProviderDetail => {
                projection.extend(p.entries.iter().cloned().map(|mut e| {
                    e.partial_match = p.partial_match;
                    e
                }));
                if p.load_more_failed || p.has_more {
                    projection.push(paging_row_for_provider(p));
                }
            }
            _ => {
                let mut filtered: HashSet<&str> = HashSet::new();
                for id in &self.reveal_order {
                    let p = &self.providers[id];
                    if p.partial_match {
                        continue;
                    }
                    filtered.extend(
                        p.entries
                            .iter()
                            .filter(|e| !e.resource_url.is_empty())
                            .map(|e| e.resource_url.as_str()),
                    );
                    append_provider_projection(p, false, &HashSet::new(), &mut projection);
                }
                let mut partial_header_added = false;
                for id in &self.reveal_order {
                    let p = &self.providers[id];
                    if !p.partial_match || p.entries.is_empty() {
                        continue;
                    }
                    let visible = p.entries.iter().any(|e| {
                        e.resource_url.is_empty() || !filtered.contains(e.resource_url.as_str())
                    });
                    if !visible {
                        continue;
                    }
                    if !partial_header_added {
                        projection.push(SearchResult {
                            title: "Partial matches".to_owned(),
                            stable_key: "partial-matches".to_owned(),
                            kind: ResultType::PartialMatchesHeader,
                            ..Default::default()
                        });
                        partial_header_added = true;
                    }
                    append_provider_projection(p, true, &filtered, &mut projection);
                }
            }
        }
        let mut selected = None;
        for (row, r) in projection.iter().enumerate() {
            if !r.selectable {
                continue;
            }
            if selected.is_none() {
                selected = Some(row);
            }
            if !self.selected_stable_key.is_empty() && r.stable_key == self.selected_stable_key {
                selected = Some(row);
                break;
            }
        }
        for (row, r) in projection.iter_mut().enumerate() {
            r.selected = Some(row) == selected;
        }
        self.results = projection;
        self.selected_row = selected;
        self.selected_stable_key = selected
            .map(|r| self.results[r].stable_key.clone())
            .unwrap_or_default();
    }

    fn reset_provider_runtime(&mut self) {
        for p in self.providers.values_mut() {
            p.status = ProviderStatus::Idle;
            p.entries.clear();
            p.cursor = Value::Null;
            p.has_more = false;
            p.load_more_failed = false;
            p.paging = false;
            p.partial_match = false;
        }
        self.reveal_order.clear();
        self.has_partial_failure = false;
        self.current_fetch_more_provider.clear();
    }

    fn abort_search_jobs(&mut self) {
        self.pending
            .retain(|_, p| !matches!(p, Pending::Search { .. }));
    }

    fn abort_provider_discovery(&mut self) {
        self.pending.retain(|_, p| !matches!(p, Pending::Discovery));
        self.providers_loading = false;
    }

    fn update_aggregate_state(&mut self) {
        let (mut applicable, mut failed, mut settled) = (0, 0, 0);
        for id in &self.provider_order {
            let p = &self.providers[id];
            if !self.provider_is_applicable(p) {
                continue;
            }
            applicable += 1;
            match p.status {
                ProviderStatus::Failed => {
                    failed += 1;
                    settled += 1;
                }
                ProviderStatus::Loaded | ProviderStatus::Blocked => settled += 1,
                _ => {}
            }
        }
        self.has_partial_failure = failed > 0 && failed < applicable;
        if applicable > 0 && failed == applicable {
            self.error = Some(SearchError::AllFailed);
        } else if settled == applicable {
            self.error = None;
            self.reveal_at = None;
            self.promote_ready_providers();
        }
    }

    fn update_accessibility_status(&mut self) {
        if self.is_search_in_progress() {
            self.status = Status::Searching;
            return;
        }
        let n = self
            .results
            .iter()
            .filter(|r| r.kind == ResultType::Default)
            .count();
        self.status = if self.view_mode == ViewMode::ProviderDetail {
            Status::ResultsIn(n, self.detail_provider_name())
        } else if n == 0 {
            Status::NoMatching
        } else if self.has_partial_failure {
            Status::ResultsPartial(n)
        } else {
            Status::Results(n)
        };
    }

    fn restart_for_filter_change(&mut self, now: Instant) {
        if self.view_mode != ViewMode::Aggregate {
            self.view_mode = ViewMode::Aggregate;
            self.detail_provider_id.clear();
        }
        if self.has_search_term() {
            self.schedule_search(now);
        }
    }

    fn provider_is_applicable(&self, p: &Provider) -> bool {
        if !self.selected_provider_ids.is_empty() {
            return self.selected_provider_ids.contains(&p.id);
        }
        !p.external || self.external_providers_enabled
    }

    fn provider_supports_all_content_filters(&self, p: &Provider) -> bool {
        let date =
            self.since.is_none() || (p.filters.contains("since") && p.filters.contains("until"));
        let person = self.person_id.is_empty() || p.filters.contains("person");
        date && person
    }

    fn provider_icon(&self, p: &Provider, dark: bool) -> String {
        let Some(account) = &self.account else {
            return normalized_icon(&p.icon, "", dark);
        };
        if let Some(app) = account.apps.iter().find(|a| a.id == p.app_id)
            && !app.icon.is_empty()
        {
            return app.icon.clone();
        }
        normalized_icon(&p.icon, &account.url, dark)
    }

    /// The UTC time of a local date and time, as `Qt::ISODateWithMs`.
    fn iso_utc(&self, d: Date, end_of_day: bool) -> String {
        let dt = if end_of_day {
            d.at(23, 59, 59, 999_000_000)
        } else {
            d.at(0, 0, 0, 0)
        };
        match dt.to_zoned_datetime(self.tz.clone()) {
            Ok(z) => format!("{:.3}", z.timestamp()),
            Err(_) => String::new(),
        }
    }

    fn query_for_provider(&self, p: &Provider, pagination: bool) -> String {
        let limit = REQUEST_RESULTS_PER_PROVIDER.to_string();
        let mut params: Vec<(&str, String)> =
            vec![("term", self.search_term.clone()), ("limit", limit)];
        if let Some(since) = self.since
            && p.filters.contains("since")
        {
            params.push(("since", self.iso_utc(since, false)));
        }
        if let Some(until) = self.until
            && p.filters.contains("until")
        {
            params.push(("until", self.iso_utc(until, true)));
        }
        if !self.person_id.is_empty() && p.filters.contains("person") {
            params.push(("person", self.person_id.clone()));
        }
        if pagination {
            let cursor = match &p.cursor {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(match n.as_i64() {
                    Some(i) => i.to_string(),
                    None => n.to_string(),
                }),
                Value::Bool(b) => Some(b.to_string()),
                _ => None,
            };
            if let Some(c) = cursor {
                params.push(("cursor", c));
            }
        }
        let refs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        query(&refs)
    }

    // --- Answers ---

    /// The answer of the op `id`.
    pub fn on_reply(&mut self, id: u64, answer: &Value, now: Instant) -> Vec<Op> {
        match self.pending.remove(&id) {
            Some(Pending::Discovery) => self.provider_discovery_finished(answer, now),
            Some(Pending::Search {
                provider,
                pagination,
            }) => {
                self.provider_search_finished(&provider, pagination, answer);
                Vec::new()
            }
            None => Vec::new(),
        }
    }

    // --- Actions ---

    /// `resultClicked`: a file result opens its local folder when it is
    /// synced, anything else the browser.
    pub fn result_clicked(
        &self,
        provider_id: &str,
        resource_url: &str,
        folders: &[nc_daemon::ui_event::FolderSnapshot],
    ) -> Option<Open> {
        let dir = query_item(resource_url, "dir");
        let file = query_item(resource_url, "scrollto");
        if contains_ci(provider_id, "file") && !dir.is_empty() && !file.is_empty() {
            let account = self.account.as_ref()?;
            let relative = format!("{dir}/{file}");
            let local = crate::activity::find_file_in_local_folders(
                folders,
                &account.id,
                &parent_path(&relative),
            );
            if let Some(first) = local.into_iter().next() {
                return Some(Open::Local(first));
            }
        }
        Some(Open::Url(resource_url.to_owned()))
    }

    pub fn fetch_more_trigger_clicked(&mut self, provider_id: &str) -> Vec<Op> {
        self.load_more(provider_id)
    }

    pub fn toggle_provider_filter(&mut self, id: &str, now: Instant) {
        if !self.providers.contains_key(id) {
            return;
        }
        if let Some(i) = self.selected_provider_ids.iter().position(|p| p == id) {
            self.selected_provider_ids.remove(i);
        } else {
            self.selected_provider_ids.push(id.to_owned());
        }
        self.restart_for_filter_change(now);
    }

    pub fn clear_type_filters(&mut self, now: Instant) {
        if self.selected_provider_ids.is_empty() {
            return;
        }
        self.selected_provider_ids.clear();
        self.restart_for_filter_change(now);
    }

    /// `setDatePreset`: "today", "7days", "30days", "thisyear", "lastyear".
    pub fn set_date_preset(&mut self, preset: &str, today: Date, now: Instant) {
        let (filter, first, last) = match preset {
            "today" => (DateFilter::Today, today, today),
            "7days" | "last7days" => (
                DateFilter::Last7Days,
                today
                    .checked_sub(jiff::Span::new().days(6))
                    .unwrap_or(today),
                today,
            ),
            "30days" | "last30days" => (
                DateFilter::Last30Days,
                today
                    .checked_sub(jiff::Span::new().days(29))
                    .unwrap_or(today),
                today,
            ),
            "thisyear" => (
                DateFilter::ThisYear,
                today.first_of_year(),
                today.last_of_year(),
            ),
            "lastyear" => {
                let y = Date::new(today.year() - 1, 1, 1).unwrap_or(today);
                (DateFilter::LastYear, y.first_of_year(), y.last_of_year())
            }
            _ => return,
        };
        self.date = Some(filter);
        self.since = Some(first);
        self.until = Some(last);
        self.restart_for_filter_change(now);
    }

    /// `setCustomDateRange`, with ISO dates.
    pub fn set_custom_date_range(&mut self, since: &str, until: &str, now: Instant) -> bool {
        let (Ok(first), Ok(last)) = (since.parse::<Date>(), until.parse::<Date>()) else {
            return false;
        };
        if last < first {
            return false;
        }
        self.date = Some(DateFilter::Custom(first, last));
        self.since = Some(first);
        self.until = Some(last);
        self.restart_for_filter_change(now);
        true
    }

    pub fn clear_date_filter(&mut self, now: Instant) {
        if self.since.is_none() && self.until.is_none() {
            return;
        }
        self.since = None;
        self.until = None;
        self.date = None;
        self.restart_for_filter_change(now);
    }

    pub fn set_person_filter(&mut self, user_id: &str, display_name: &str, now: Instant) {
        if user_id.is_empty() {
            return;
        }
        self.person_id = user_id.to_owned();
        self.person_name = display_name.to_owned();
        self.restart_for_filter_change(now);
    }

    pub fn clear_person_filter(&mut self, now: Instant) {
        if self.person_id.is_empty() {
            return;
        }
        self.person_id.clear();
        self.person_name.clear();
        self.restart_for_filter_change(now);
    }

    /// `removeFilter`: "provider", "date" or "person".
    pub fn remove_filter(&mut self, kind: &str, id: &str, now: Instant) {
        match kind {
            "provider" => {
                let before = self.selected_provider_ids.len();
                self.selected_provider_ids.retain(|p| p != id);
                if self.selected_provider_ids.len() != before {
                    self.restart_for_filter_change(now);
                }
            }
            "date" => self.clear_date_filter(now),
            "person" => self.clear_person_filter(now),
            _ => {}
        }
    }

    pub fn set_external_providers_enabled(&mut self, enabled: bool, now: Instant) {
        if self.external_providers_enabled == enabled {
            return;
        }
        self.external_providers_enabled = enabled;
        if self.has_search_term() {
            self.schedule_search(now);
        }
    }

    pub fn open_provider_detail(&mut self, id: &str) {
        match self.providers.get(id) {
            Some(p) if p.entries.len() > AGGREGATE_RESULTS_PER_PROVIDER || p.has_more => {}
            _ => return,
        }
        self.aggregate_selected_stable_key = std::mem::take(&mut self.selected_stable_key);
        self.detail_provider_id = id.to_owned();
        self.view_mode = ViewMode::ProviderDetail;
        // The aggregate selection is not carried into the detail view.
        self.selected_row = None;
        self.rebuild_projection();
        self.update_accessibility_status();
    }

    pub fn close_provider_detail(&mut self) {
        if self.view_mode == ViewMode::Aggregate {
            return;
        }
        self.view_mode = ViewMode::Aggregate;
        self.detail_provider_id.clear();
        self.selected_stable_key = std::mem::take(&mut self.aggregate_selected_stable_key);
        self.selected_row = None;
        self.rebuild_projection();
        self.update_accessibility_status();
    }

    pub fn load_more(&mut self, id: &str) -> Vec<Op> {
        if self.view_mode != ViewMode::ProviderDetail || self.detail_provider_id != id {
            return Vec::new();
        }
        match self.providers.get(id) {
            Some(p) if !p.paging && (p.has_more || p.load_more_failed) => {}
            _ => return Vec::new(),
        }
        self.start_search_for_provider(id, true)
            .into_iter()
            .collect()
    }

    pub fn retry_load_more(&mut self, id: &str) -> Vec<Op> {
        self.load_more(id)
    }

    pub fn retry_failed_providers(&mut self) -> Vec<Op> {
        if !self.has_search_term() {
            return Vec::new();
        }
        self.reveal_window_closed = true;
        self.error = None;
        let mut ops = Vec::new();
        for id in self.provider_order.clone() {
            let p = &self.providers[&id];
            if p.status == ProviderStatus::Failed && self.provider_is_applicable(p) {
                self.providers.get_mut(&id).expect("ordered").status = ProviderStatus::Loading;
                ops.extend(self.start_search_for_provider(&id, false));
            }
        }
        self.has_partial_failure = false;
        ops
    }

    pub fn retry(&mut self, now: Instant) -> Vec<Op> {
        if !self.providers_ready {
            self.discover_providers()
        } else {
            if self.has_search_term() {
                self.schedule_search(now);
            }
            Vec::new()
        }
    }

    pub fn move_selection(&mut self, direction: SelectionDirection) {
        let rows: Vec<usize> = self
            .results
            .iter()
            .enumerate()
            .filter(|(_, r)| r.selectable)
            .map(|(i, _)| i)
            .collect();
        let (Some(&first), Some(&last)) = (rows.first(), rows.last()) else {
            return;
        };
        let position = self
            .selected_row
            .and_then(|s| rows.iter().position(|r| *r == s));
        let new = match direction {
            SelectionDirection::Previous => match position {
                None | Some(0) => first,
                Some(p) => rows[p - 1],
            },
            SelectionDirection::Next => match position {
                Some(p) if p + 1 < rows.len() => rows[p + 1],
                _ => last,
            },
            SelectionDirection::First => first,
            SelectionDirection::Last => last,
        };
        if Some(new) == self.selected_row {
            return;
        }
        if let Some(r) = self.selected_row.and_then(|r| self.results.get_mut(r)) {
            r.selected = false;
        }
        self.results[new].selected = true;
        self.selected_stable_key = self.results[new].stable_key.clone();
        self.selected_row = Some(new);
    }

    /// Selects a row by a click.
    pub fn select_row(&mut self, row: usize) {
        if self.results.get(row).is_some_and(|r| r.selectable) {
            if let Some(r) = self.selected_row.and_then(|r| self.results.get_mut(r)) {
                r.selected = false;
            }
            self.results[row].selected = true;
            self.selected_stable_key = self.results[row].stable_key.clone();
            self.selected_row = Some(row);
        }
    }

    pub fn activate_selected(
        &self,
        folders: &[nc_daemon::ui_event::FolderSnapshot],
    ) -> Option<Open> {
        let r = self.results.get(self.selected_row?)?;
        if !r.selectable {
            return None;
        }
        self.result_clicked(&r.provider_id, &r.resource_url, folders)
    }
}

/// `pagingRowForProvider`.
fn paging_row_for_provider(p: &Provider) -> SearchResult {
    SearchResult {
        provider_id: p.id.clone(),
        provider_name: p.name.clone(),
        stable_key: format!("paging:{}", p.id),
        loading: p.paging,
        kind: if p.load_more_failed {
            ResultType::RetryFetchMoreTrigger
        } else {
            ResultType::FetchMoreTrigger
        },
        ..Default::default()
    }
}

/// `appendProviderProjection`: a provider header and its first rows.
fn append_provider_projection(
    p: &Provider,
    partial: bool,
    filtered: &HashSet<&str>,
    projection: &mut Vec<SearchResult>,
) {
    let mut visible = Vec::new();
    for e in &p.entries {
        if partial && !e.resource_url.is_empty() && filtered.contains(e.resource_url.as_str()) {
            continue;
        }
        let mut v = e.clone();
        v.partial_match = partial;
        visible.push(v);
        if visible.len() > AGGREGATE_RESULTS_PER_PROVIDER {
            break;
        }
    }
    let Some(first) = visible.first() else {
        return;
    };
    projection.push(SearchResult {
        title: p.name.clone(),
        provider_id: p.id.clone(),
        provider_name: p.name.clone(),
        provider_icon: first.provider_icon.clone(),
        stable_key: format!(
            "header:{}:{}",
            if partial { "partial" } else { "full" },
            p.id
        ),
        partial_match: partial,
        has_overflow: visible.len() > AGGREGATE_RESULTS_PER_PROVIDER || p.has_more,
        kind: ResultType::ProviderHeader,
        ..Default::default()
    });
    visible.truncate(AGGREGATE_RESULTS_PER_PROVIDER);
    projection.extend(visible);
}

/// A person of the person filter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub id: String,
    pub display_name: String,
    pub avatar_url: String,
}

fn avatar_url(account: &SearchAccount, user: &str) -> String {
    format!(
        "{}/index.php/avatar/{}/64",
        account.url.trim_end_matches('/'),
        utf8_percent_encode(user, QUERY)
    )
}

/// `UnifiedSearchPeopleModel`: the people of the person filter.
pub struct PeopleModel {
    account: Option<SearchAccount>,
    connected: bool,
    search_term: String,
    people: Vec<Person>,
    busy: bool,
    /// "People search is unavailable." / "Could not load people."
    error: Option<PeopleError>,
    debounce: Duration,
    debounce_at: Option<Instant>,
    pending: Option<u64>,
    next_op: u64,
}

/// The `errorString` of [`PeopleModel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeopleError {
    Unavailable,
    LoadFailed,
}

impl PeopleModel {
    pub fn new(debounce: Duration) -> Self {
        Self {
            account: None,
            connected: false,
            search_term: String::new(),
            people: Vec::new(),
            busy: false,
            error: None,
            debounce,
            debounce_at: None,
            pending: None,
            next_op: 1,
        }
    }

    pub fn people(&self) -> &[Person] {
        &self.people
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn error(&self) -> Option<PeopleError> {
        self.error
    }

    pub fn search_term(&self) -> &str {
        &self.search_term
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.debounce_at
    }

    pub fn set_account(&mut self, account: Option<SearchAccount>, connected: bool, now: Instant) {
        if self.account == account && self.connected == connected {
            return;
        }
        self.cancel();
        self.people.clear();
        self.connected = account.is_some() && connected;
        self.account = account;
        if self.connected {
            self.error = None;
            self.debounce_at = Some(now);
        } else {
            self.error = Some(PeopleError::Unavailable);
        }
    }

    pub fn set_connected(&mut self, connected: bool, now: Instant) {
        let connected = connected && self.account.is_some();
        if connected == self.connected {
            return;
        }
        self.connected = connected;
        if connected {
            self.error = None;
            self.debounce_at = Some(now);
        } else {
            self.cancel();
            self.people.clear();
            self.error = Some(PeopleError::Unavailable);
        }
    }

    pub fn set_search_term(&mut self, term: &str, now: Instant) {
        if self.search_term == term {
            return;
        }
        self.search_term = term.to_owned();
        self.cancel();
        self.people.clear();
        self.error = None;
        self.debounce_at = Some(now + self.debounce);
    }

    pub fn tick(&mut self, now: Instant) -> Option<Op> {
        if self.debounce_at.is_some_and(|t| t <= now) {
            return self.start_search();
        }
        None
    }

    pub fn retry(&mut self) -> Option<Op> {
        self.start_search()
    }

    fn cancel(&mut self) {
        self.debounce_at = None;
        self.pending = None;
        self.busy = false;
    }

    fn start_search(&mut self) -> Option<Op> {
        self.cancel();
        let account = match &self.account {
            Some(a) if self.connected => a,
            _ => {
                self.error = Some(PeopleError::Unavailable);
                return None;
            }
        };
        if self.search_term.trim().is_empty() {
            self.people.clear();
            if !account.dav_user.is_empty() {
                let name = if account.display_name.is_empty() {
                    &account.dav_user
                } else {
                    &account.display_name
                };
                self.people.push(Person {
                    id: account.dav_user.clone(),
                    display_name: name.clone(),
                    avatar_url: avatar_url(account, &account.dav_user),
                });
            }
            self.error = None;
            return None;
        }
        let per_page = MAXIMUM_PEOPLE_RESULTS.to_string();
        let path = format!(
            "{SHAREES}?{}",
            query(&[
                ("search", &self.search_term),
                ("itemType", "file"),
                ("shareType", "0"),
                ("lookup", "false"),
                ("page", "1"),
                ("perPage", &per_page),
            ])
        );
        let id = self.next_op;
        self.next_op += 1;
        self.pending = Some(id);
        self.busy = true;
        Some(Op { id, path })
    }

    pub fn on_reply(&mut self, id: u64, answer: &Value) {
        if self.pending != Some(id) {
            return;
        }
        self.pending = None;
        self.busy = false;
        let Some(account) = self.account.clone() else {
            return;
        };
        if !is_ok(answer) {
            self.people.clear();
            self.error = Some(PeopleError::LoadFailed);
            return;
        }
        let data = ocs_data(answer);
        let mut people: Vec<Person> = Vec::new();
        let mut seen = HashSet::new();
        for list in [&data["exact"]["users"], &data["users"]] {
            for u in list.as_array().into_iter().flatten() {
                if people.len() >= MAXIMUM_PEOPLE_RESULTS {
                    break;
                }
                let id = u["value"]["shareWith"].as_str().unwrap_or_default();
                if id.is_empty() || !seen.insert(id.to_owned()) {
                    continue;
                }
                people.push(Person {
                    id: id.to_owned(),
                    display_name: u["label"].as_str().unwrap_or(id).to_owned(),
                    avatar_url: avatar_url(&account, id),
                });
            }
        }
        let self_id = &account.dav_user;
        let self_name = if account.display_name.is_empty() {
            self_id
        } else {
            &account.display_name
        };
        let term = self.search_term.to_lowercase();
        let matches = self.search_term.is_empty()
            || self_id.to_lowercase().contains(&term)
            || self_name.to_lowercase().contains(&term);
        if !self_id.is_empty() && !seen.contains(self_id) && matches {
            people.insert(
                0,
                Person {
                    id: self_id.clone(),
                    display_name: self_name.clone(),
                    avatar_url: avatar_url(&account, self_id),
                },
            );
            people.truncate(MAXIMUM_PEOPLE_RESULTS);
        }
        self.people = people;
        self.error = None;
    }
}

#[cfg(test)]
mod tests;
