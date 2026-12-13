// SPDX-FileCopyrightText: 2021 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! User status: `UserStatus`, `UserStatusConnector` and
//! `OcsUserStatusConnector` (src/libsync), `UserStatusSelectorModel`
//! (src/gui), without I/O.
//!
//! A connector queues its signals ([`ConnectorEvent`]) instead of emitting
//! them; the model takes them after each call ([`SelectorModel::process`]),
//! as Qt's direct connections would deliver them. [`OcsConnector`] returns
//! the OCS requests to send and turns their answers into those events.

use std::collections::{HashMap, VecDeque};

use jiff::{Timestamp, ZonedDateTime};
use nc_daemon::ui_event::UserStatusCaps;
use serde_json::{Value, json};

/// `/ocs/v2.php/apps/user_status/api/v1`.
pub const BASE: &str = "ocs/v2.php/apps/user_status/api/v1";

/// `UserStatus::OnlineStatus`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnlineStatus {
    #[default]
    Online,
    DoNotDisturb,
    Away,
    Busy,
    Offline,
    Invisible,
}

impl OnlineStatus {
    /// `stringToUserOnlineStatus`: anything unknown is online.
    pub fn parse(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "dnd" => Self::DoNotDisturb,
            "away" => Self::Away,
            "busy" => Self::Busy,
            "offline" => Self::Offline,
            "invisible" => Self::Invisible,
            _ => Self::Online,
        }
    }

    /// `onlineStatusToString`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::DoNotDisturb => "dnd",
            Self::Away => "away",
            Self::Busy => "busy",
            Self::Offline => "offline",
            Self::Invisible => "invisible",
        }
    }
}

/// `ClearAt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClearAt {
    /// Seconds from now.
    Period(i64),
    /// "day" or "week".
    EndOf(String),
    /// Seconds since the epoch.
    Timestamp(i64),
}

/// `UserStatus`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserStatus {
    pub id: String,
    pub message: String,
    pub icon: String,
    pub state: OnlineStatus,
    pub message_predefined: bool,
    pub clear_at: Option<ClearAt>,
}

/// `UserStatusConnector::Error`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectorError {
    CouldNotFetchUserStatus,
    CouldNotFetchPredefinedUserStatuses,
    UserStatusNotSupported,
    EmojisNotSupported,
    CouldNotSetUserStatus,
    CouldNotClearMessage,
}

/// The signals of `UserStatusConnector`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectorEvent {
    UserStatusFetched(UserStatus),
    PredefinedStatusesFetched(Vec<UserStatus>),
    UserStatusSet,
    ServerUserStatusChanged,
    MessageCleared,
    Error(ConnectorError),
}

/// `UserStatusConnector`.
pub trait Connector {
    fn fetch_user_status(&mut self);
    fn fetch_predefined_statuses(&mut self);
    /// False when the request is refused (another one is running).
    fn set_user_status(&mut self, status: &UserStatus) -> bool;
    fn clear_message(&mut self);
    fn user_status(&self) -> UserStatus;
    fn supports_busy_status(&self) -> bool;
    /// The signals emitted since the last call.
    fn take_events(&mut self) -> Vec<ConnectorEvent>;
}

/// An OCS request to send.
#[derive(Clone, Debug, PartialEq)]
pub struct Op {
    pub id: u64,
    pub method: &'static str,
    pub path: String,
    pub body: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Job {
    GetUserStatus,
    GetPredefined,
    SetOnlineStatus,
    SetMessage,
    ClearMessage,
}

/// `OcsUserStatusConnector`.
pub struct OcsConnector {
    caps: UserStatusCaps,
    user_status: UserStatus,
    pending: HashMap<u64, Job>,
    ops: Vec<Op>,
    events: Vec<ConnectorEvent>,
    next_op: u64,
    /// The current local time (tests set it).
    pub clock: fn() -> ZonedDateTime,
}

fn ocs_data(answer: &Value) -> &Value {
    &answer["data"]["ocs"]["data"]
}

/// `jsonExtractUserStatus`.
fn extract_user_status(o: &Value) -> UserStatus {
    let s = |k: &str| o[k].as_str().unwrap_or_default().trim().to_owned();
    UserStatus {
        id: o["messageId"].as_str().unwrap_or_default().to_owned(),
        message: s("message"),
        icon: s("icon"),
        state: OnlineStatus::parse(o["status"].as_str().unwrap_or_default()),
        message_predefined: o["messageIsPredefined"].as_bool().unwrap_or(false),
        clear_at: o["clearAt"].as_i64().map(ClearAt::Timestamp),
    }
}

/// `jsonToUserStatus(QJsonDocument)`: the status of a `user_status`
/// answer; online when there is none.
pub fn parse_user_status(answer: &Value) -> UserStatus {
    match ocs_data(answer) {
        o @ Value::Object(_) => extract_user_status(o),
        _ => UserStatus::default(),
    }
}

/// `jsonToPredefinedStatuses`.
pub fn parse_predefined_statuses(answer: &Value) -> Vec<UserStatus> {
    ocs_data(answer)
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e.is_object())
        .map(|o| {
            let clear_at = match &o["clearAt"] {
                c @ Value::Object(_) => match c["type"].as_str().unwrap_or("period") {
                    "period" => Some(ClearAt::Period(c["time"].as_i64().unwrap_or(0))),
                    "end-of" => Some(ClearAt::EndOf(
                        c["time"].as_str().unwrap_or("day").to_owned(),
                    )),
                    // "Can not handle clear type value": a period of 0.
                    _ => Some(ClearAt::Period(0)),
                },
                _ => None,
            };
            UserStatus {
                id: o["id"].as_str().unwrap_or("no-id").to_owned(),
                message: o["message"].as_str().unwrap_or("No message").to_owned(),
                icon: o["icon"].as_str().unwrap_or("no-icon").to_owned(),
                state: OnlineStatus::Online,
                message_predefined: true,
                clear_at,
            }
        })
        .collect()
}

/// `clearAtToTimestamp`: seconds since the epoch.
pub fn clear_at_to_timestamp(clear_at: &ClearAt, now: &ZonedDateTime) -> i64 {
    let start_of = |days: i64| {
        now.date()
            .checked_add(jiff::Span::new().days(days))
            .ok()
            .and_then(|d| d.to_zoned_datetime(now.time_zone().clone()).ok())
            .map(|z| z.timestamp().as_second())
            .unwrap_or_else(|| now.timestamp().as_second())
    };
    match clear_at {
        ClearAt::Period(p) => now.timestamp().as_second() + p,
        ClearAt::EndOf(e) if e == "day" => start_of(1),
        ClearAt::EndOf(e) if e == "week" => {
            // Qt::Sunday (7) - dayOfWeek (Monday = 1): the next Monday.
            let days = 7 - i64::from(now.weekday().to_monday_one_offset());
            start_of(days + 1)
        }
        ClearAt::EndOf(_) => now.timestamp().as_second(),
        ClearAt::Timestamp(t) => *t,
    }
}

impl OcsConnector {
    pub fn new(caps: UserStatusCaps) -> Self {
        Self {
            caps,
            user_status: UserStatus::default(),
            pending: HashMap::new(),
            ops: Vec::new(),
            events: Vec::new(),
            next_op: 1,
            clock: ZonedDateTime::now,
        }
    }

    /// The requests to send.
    pub fn take_ops(&mut self) -> Vec<Op> {
        std::mem::take(&mut self.ops)
    }

    fn running(&self, job: Job) -> bool {
        self.pending.values().any(|j| *j == job)
    }

    fn start(&mut self, job: Job, method: &'static str, path: String, body: Option<Value>) {
        let id = self.next_op;
        self.next_op += 1;
        self.pending.insert(id, job);
        self.ops.push(Op {
            id,
            method,
            path,
            body,
        });
    }

    fn start_fetch_user_status(&mut self) {
        if !self.running(Job::GetUserStatus) {
            self.start(
                Job::GetUserStatus,
                "GET",
                format!("{BASE}/user_status"),
                None,
            );
        }
    }

    fn set_online_status(&mut self, state: OnlineStatus) {
        self.start(
            Job::SetOnlineStatus,
            "PUT",
            format!("{BASE}/user_status/status"),
            Some(json!({"statusType": state.as_str()})),
        );
    }

    fn clear_at_value(&self, clear_at: &Option<ClearAt>) -> Value {
        match clear_at {
            Some(c) => json!(clear_at_to_timestamp(c, &(self.clock)())),
            None => Value::Null,
        }
    }

    fn set_message(&mut self, status: &UserStatus) {
        if status.message_predefined {
            let body =
                json!({"messageId": status.id, "clearAt": self.clear_at_value(&status.clear_at)});
            self.start(
                Job::SetMessage,
                "PUT",
                format!("{BASE}/user_status/message/predefined"),
                Some(body),
            );
            return;
        }
        if !self.caps.emoji {
            self.events
                .push(ConnectorEvent::Error(ConnectorError::EmojisNotSupported));
            return;
        }
        let icon = if status.icon.is_empty() {
            Value::Null
        } else {
            json!(status.icon)
        };
        let body = json!({"statusIcon": icon, "message": status.message,
            "clearAt": self.clear_at_value(&status.clear_at)});
        self.start(
            Job::SetMessage,
            "PUT",
            format!("{BASE}/user_status/message/custom"),
            Some(body),
        );
    }

    /// The answer of the op `id`.
    pub fn on_reply(&mut self, id: u64, answer: &Value) {
        let Some(job) = self.pending.remove(&id) else {
            return;
        };
        let ok = answer["ok"] == true;
        let err = |e| ConnectorEvent::Error(e);
        match job {
            Job::GetUserStatus if !ok => self
                .events
                .push(err(ConnectorError::CouldNotFetchUserStatus)),
            Job::GetUserStatus => {
                let old = self.user_status.state;
                self.user_status = parse_user_status(answer);
                self.events
                    .push(ConnectorEvent::UserStatusFetched(self.user_status.clone()));
                if old != self.user_status.state {
                    self.events.push(ConnectorEvent::ServerUserStatusChanged);
                }
            }
            Job::GetPredefined if !ok => self
                .events
                .push(err(ConnectorError::CouldNotFetchPredefinedUserStatuses)),
            Job::GetPredefined => {
                if ocs_data(answer).is_array() {
                    self.events.push(ConnectorEvent::PredefinedStatusesFetched(
                        parse_predefined_statuses(answer),
                    ));
                }
            }
            Job::SetOnlineStatus if !ok => {
                self.events.push(err(ConnectorError::CouldNotSetUserStatus))
            }
            Job::SetOnlineStatus => {
                let old = self.user_status.state;
                self.user_status.state = parse_user_status(answer).state;
                self.events.push(ConnectorEvent::UserStatusSet);
                if old != self.user_status.state {
                    self.events.push(ConnectorEvent::ServerUserStatusChanged);
                }
            }
            Job::SetMessage if !ok => self.events.push(err(ConnectorError::CouldNotSetUserStatus)),
            Job::SetMessage => {
                // The answer of a predefined message lacks the message.
                self.fetch_user_status();
                self.events.push(ConnectorEvent::UserStatusSet);
            }
            Job::ClearMessage if !ok => self.events.push(err(ConnectorError::CouldNotClearMessage)),
            Job::ClearMessage => {
                let state = self.user_status.state;
                self.user_status = UserStatus {
                    state,
                    ..Default::default()
                };
                self.events.push(ConnectorEvent::MessageCleared);
            }
        }
    }
}

impl Connector for OcsConnector {
    fn fetch_user_status(&mut self) {
        if !self.caps.enabled {
            self.events.push(ConnectorEvent::Error(
                ConnectorError::UserStatusNotSupported,
            ));
            return;
        }
        self.start_fetch_user_status();
    }

    fn fetch_predefined_statuses(&mut self) {
        if !self.caps.enabled {
            self.events.push(ConnectorEvent::Error(
                ConnectorError::UserStatusNotSupported,
            ));
            return;
        }
        if !self.running(Job::GetPredefined) {
            self.start(
                Job::GetPredefined,
                "GET",
                format!("{BASE}/predefined_statuses"),
                None,
            );
        }
    }

    fn set_user_status(&mut self, status: &UserStatus) -> bool {
        if !self.caps.enabled {
            self.events.push(ConnectorEvent::Error(
                ConnectorError::UserStatusNotSupported,
            ));
            return false;
        }
        if self.running(Job::SetOnlineStatus) || self.running(Job::SetMessage) {
            return false;
        }
        if status.state != self.user_status.state {
            self.set_online_status(status.state);
        }
        self.set_message(status);
        true
    }

    fn clear_message(&mut self) {
        self.start(
            Job::ClearMessage,
            "DELETE",
            format!("{BASE}/user_status/message"),
            None,
        );
    }

    fn user_status(&self) -> UserStatus {
        self.user_status.clone()
    }

    fn supports_busy_status(&self) -> bool {
        self.caps.busy
    }

    fn take_events(&mut self) -> Vec<ConnectorEvent> {
        std::mem::take(&mut self.events)
    }
}

/// `UserStatusSelectorModel::ClearStageType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClearStageType {
    DontClear,
    HalfHour,
    OneHour,
    FourHour,
    Today,
    Week,
}

/// `_clearStages`.
pub const CLEAR_STAGES: [ClearStageType; 6] = [
    ClearStageType::DontClear,
    ClearStageType::HalfHour,
    ClearStageType::OneHour,
    ClearStageType::FourHour,
    ClearStageType::Today,
    ClearStageType::Week,
];

/// `clearStageTypeToDateTime`.
pub fn clear_stage_to_clear_at(stage: ClearStageType) -> Option<ClearAt> {
    match stage {
        ClearStageType::DontClear => None,
        ClearStageType::HalfHour => Some(ClearAt::Period(60 * 30)),
        ClearStageType::OneHour => Some(ClearAt::Period(60 * 60)),
        ClearStageType::FourHour => Some(ClearAt::Period(60 * 60 * 4)),
        ClearStageType::Today => Some(ClearAt::EndOf("day".into())),
        ClearStageType::Week => Some(ClearAt::EndOf("week".into())),
    }
}

/// What `clearAtReadable` says, translated by the GUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClearAtText {
    DontClear,
    LessThanAMinute,
    Minutes(i64),
    Hours(i64),
    Days(i64),
    Today,
    ThisWeek,
}

/// `timeDifferenceToString`, rounded up.
fn time_difference(secs: i64) -> ClearAtText {
    let up = |d: i64| (secs + d - 1).div_euclid(d);
    if secs < 60 {
        ClearAtText::LessThanAMinute
    } else if secs < 60 * 60 {
        ClearAtText::Minutes(up(60))
    } else if secs < 60 * 60 * 24 {
        ClearAtText::Hours(up(60 * 60))
    } else {
        ClearAtText::Days(up(60 * 60 * 24))
    }
}

/// `clearAtReadable`.
pub fn clear_at_readable(clear_at: &Option<ClearAt>, now: Timestamp) -> ClearAtText {
    match clear_at {
        None => ClearAtText::DontClear,
        Some(ClearAt::Period(p)) => time_difference(*p),
        Some(ClearAt::Timestamp(t)) => time_difference(t - now.as_second()),
        Some(ClearAt::EndOf(e)) if e == "week" => ClearAtText::ThisWeek,
        Some(ClearAt::EndOf(_)) => ClearAtText::Today,
    }
}

/// The `errorMessage` of the model, translated by the GUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelError {
    CouldNotFetchPredefined,
    CouldNotFetchStatus,
    NotSupported,
    EmojisNotSupported,
    CouldNotSet,
    CouldNotClear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SetOperation {
    OnlineStatus,
    Message,
}

/// `UserStatusSelectorModel`.
pub struct SelectorModel<C: Connector> {
    connector: Option<C>,
    user_status: UserStatus,
    predefined: Vec<UserStatus>,
    loaded: bool,
    error: Option<ModelError>,
    finish_on_online_status_set: bool,
    operations: VecDeque<SetOperation>,
    /// How many times `finished` was emitted.
    pub finished: usize,
    /// The server's online status changed (`serverUserStatusChanged`).
    pub server_status_changed: bool,
}

impl<C: Connector> SelectorModel<C> {
    /// The model of a connector: the status and the predefined statuses
    /// are fetched at once.
    pub fn new(connector: Option<C>) -> Self {
        let mut m = Self::with_status(UserStatus::default());
        m.connector = connector;
        if let Some(c) = &mut m.connector {
            c.fetch_user_status();
            c.fetch_predefined_statuses();
        }
        m.process();
        m
    }

    /// A model showing a status, without a connector.
    pub fn with_status(status: UserStatus) -> Self {
        Self {
            connector: None,
            user_status: status,
            predefined: Vec::new(),
            loaded: false,
            error: None,
            finish_on_online_status_set: true,
            operations: VecDeque::new(),
            finished: 0,
            server_status_changed: false,
        }
    }

    pub fn connector(&self) -> Option<&C> {
        self.connector.as_ref()
    }

    pub fn connector_mut(&mut self) -> Option<&mut C> {
        self.connector.as_mut()
    }

    /// Handles the connector's signals.
    pub fn process(&mut self) {
        loop {
            let events = match &mut self.connector {
                Some(c) => c.take_events(),
                None => return,
            };
            if events.is_empty() {
                return;
            }
            for e in events {
                self.on_event(e);
            }
        }
    }

    fn on_event(&mut self, e: ConnectorEvent) {
        match e {
            ConnectorEvent::UserStatusFetched(s) => {
                self.user_status = s;
                self.loaded = true;
            }
            ConnectorEvent::PredefinedStatusesFetched(p) => self.predefined = p,
            ConnectorEvent::UserStatusSet => self.on_user_status_set(),
            ConnectorEvent::ServerUserStatusChanged => self.server_status_changed = true,
            ConnectorEvent::MessageCleared => self.finished += 1,
            ConnectorEvent::Error(e) => self.on_error(e),
        }
    }

    fn on_user_status_set(&mut self) {
        let operation = match self.operations.pop_front() {
            Some(o) => o,
            None if !self.finish_on_online_status_set => return,
            None => SetOperation::Message,
        };
        if operation == SetOperation::OnlineStatus && !self.finish_on_online_status_set {
            return;
        }
        self.finished += 1;
    }

    fn on_error(&mut self, e: ConnectorError) {
        self.error = Some(match e {
            ConnectorError::CouldNotFetchPredefinedUserStatuses => {
                ModelError::CouldNotFetchPredefined
            }
            ConnectorError::CouldNotFetchUserStatus => {
                self.user_status = UserStatus::default();
                self.loaded = false;
                ModelError::CouldNotFetchStatus
            }
            ConnectorError::UserStatusNotSupported => {
                self.user_status = UserStatus::default();
                self.loaded = false;
                ModelError::NotSupported
            }
            ConnectorError::EmojisNotSupported => ModelError::EmojisNotSupported,
            ConnectorError::CouldNotSetUserStatus => {
                self.operations.pop_front();
                ModelError::CouldNotSet
            }
            ConnectorError::CouldNotClearMessage => ModelError::CouldNotClear,
        });
    }

    pub fn error(&self) -> Option<ModelError> {
        self.error
    }

    pub fn user_status_loaded(&self) -> bool {
        self.loaded
    }

    pub fn finish_on_online_status_set(&self) -> bool {
        self.finish_on_online_status_set
    }

    pub fn set_finish_on_online_status_set(&mut self, v: bool) {
        self.finish_on_online_status_set = v;
    }

    pub fn user_status(&self) -> &UserStatus {
        &self.user_status
    }

    pub fn online_status(&self) -> OnlineStatus {
        self.user_status.state
    }

    pub fn user_status_message(&self) -> &str {
        &self.user_status.message
    }

    pub fn user_status_emoji(&self) -> &str {
        &self.user_status.icon
    }

    pub fn predefined_statuses(&self) -> &[UserStatus] {
        &self.predefined
    }

    pub fn busy_status_supported(&self) -> bool {
        self.connector
            .as_ref()
            .is_some_and(Connector::supports_busy_status)
    }

    /// `setOnlineStatus`: sent at once.
    pub fn set_online_status(&mut self, status: OnlineStatus) {
        if !self.loaded || self.connector.is_none() || status == self.user_status.state {
            return;
        }
        self.user_status.state = status;
        self.set(SetOperation::OnlineStatus);
    }

    pub fn set_user_status_message(&mut self, message: &str) {
        if !self.loaded {
            return;
        }
        self.user_status.message = message.to_owned();
        self.user_status.message_predefined = false;
    }

    pub fn set_user_status_emoji(&mut self, emoji: &str) {
        if !self.loaded {
            return;
        }
        self.user_status.icon = emoji.to_owned();
        self.user_status.message_predefined = false;
    }

    pub fn set_predefined_status(&mut self, predefined: &UserStatus) {
        if !self.loaded {
            return;
        }
        self.user_status.message_predefined = true;
        self.user_status.id = predefined.id.clone();
        self.user_status.message = predefined.message.clone();
        self.user_status.icon = predefined.icon.clone();
        self.user_status.clear_at = predefined.clear_at.clone();
    }

    pub fn set_clear_at(&mut self, stage: ClearStageType) {
        if !self.loaded {
            return;
        }
        self.user_status.clear_at = clear_stage_to_clear_at(stage);
    }

    /// `setUserStatus()`: "Apply".
    pub fn set_user_status(&mut self) {
        if !self.loaded || self.connector.is_none() {
            return;
        }
        self.error = None;
        self.set(SetOperation::Message);
    }

    fn set(&mut self, operation: SetOperation) {
        self.operations.push_back(operation);
        let status = self.user_status.clone();
        let accepted = self
            .connector
            .as_mut()
            .is_some_and(|c| c.set_user_status(&status));
        if !accepted && let Some(i) = self.operations.iter().rposition(|o| *o == operation) {
            self.operations.remove(i);
        }
        self.process();
    }

    /// `clearUserStatus()`: "Clear".
    pub fn clear_user_status(&mut self) {
        if !self.loaded || self.connector.is_none() {
            return;
        }
        self.error = None;
        if let Some(c) = &mut self.connector {
            c.clear_message();
        }
        self.process();
    }

    /// `clearAtDisplayString`.
    pub fn clear_at_display_string(&self, now: Timestamp) -> ClearAtText {
        clear_at_readable(&self.user_status.clear_at, now)
    }
}

#[cfg(test)]
mod tests;
