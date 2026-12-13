// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! Talk in the notifications (v35.0.5), without I/O:
//!
//! - `ServerNotificationHandler::slotNotificationsReceived`: a `chat`,
//!   `call` or `room` notification carries its conversation token and,
//!   for a chat message, the message id (`object_id` is
//!   `token/messageId`); it gets a "Reply" action;
//! - `TalkReply::sendReplyMessage`: the reply is posted to
//!   `spreed/api/v1/chat/<token>`, and the answer's message shows under
//!   the notification (`messageSent`);
//! - `User::slotBuildIncomingCallDialogs` and the calls younger than 2
//!   minutes: the call dialog;
//! - `CallStateChecker`: while the dialog is open, the call is checked
//!   every 5 s; the dialog closes when nobody is left in the call, when
//!   this user joined it, or after a minute.

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::activity::Item;

/// The Talk OCS base.
pub const SPREED: &str = "ocs/v2.php/apps/spreed";

/// `CallStateChecker`'s timers.
pub const STATUS_CHECK_INTERVAL: Duration = Duration::from_secs(5);
pub const NOTIFICATION_TIMEOUT: Duration = Duration::from_secs(60);

/// A call older than this does not ring (`secsTo(now) < 120`).
pub const CALL_MAX_AGE_SECS: i64 = 120;

/// `Activity::TalkNotificationData`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TalkData {
    pub token: String,
    /// Empty when the server does not give it (server < 24, calls, rooms).
    pub message_id: String,
}

/// `isChatActivity` (`ActivityItem.qml`).
pub fn is_talk(object_type: &str) -> bool {
    matches!(object_type, "chat" | "call" | "room")
}

/// The Talk data of a notification (`object_type`, `object_id`).
pub fn talk_data(object_type: &str, object_id: &str) -> Option<TalkData> {
    if !is_talk(object_type) {
        return None;
    }
    let token = object_id.split('/').next().unwrap_or_default().to_owned();
    let message_id = if object_type == "chat" && object_id.contains('/') {
        object_id.rsplit('/').next().unwrap_or_default().to_owned()
    } else {
        String::new()
    };
    Some(TalkData { token, message_id })
}

/// The "Reply" action is primary, but for a call with a caller ("callback
/// then it is the primary action": the server's own action comes first).
pub fn reply_is_primary(object_type: &str, has_user: bool) -> bool {
    !(object_type == "call" && has_user)
}

/// The reply request: path and body (`message`, `replyTo`).
pub fn reply_request(token: &str, message: &str, reply_to: &str) -> (String, Value) {
    let mut body = serde_json::json!({ "message": message });
    if let Ok(id) = reply_to.parse::<i64>() {
        body["replyTo"] = id.into();
    }
    (format!("{SPREED}/api/v1/chat/{token}"), body)
}

/// The message the server posted (`ocs.data.message`), from the answer
/// of an `ocs` request.
pub fn reply_sent(v: &Value) -> Option<String> {
    v["data"]["ocs"]["data"]["message"]
        .as_str()
        .map(str::to_owned)
}

/// The calls to ring for (`newIncomingCallsList`, then `_shouldNotify`).
pub fn incoming_calls(items: &[Item], now: i64) -> Vec<&Item> {
    items
        .iter()
        .filter(|i| {
            i.object_type == "call"
                && i.talk.is_some()
                && now - i.time < CALL_MAX_AGE_SECS
                && !i.quiet
        })
        .collect()
}

/// The major version of a server version string ("31.0.2.1" → 31).
pub fn server_major(version: &str) -> u32 {
    version
        .split('.')
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0)
}

/// `startCallStateCheck`'s path: `api/v4` from server 22 on.
pub fn call_state_path(token: &str, server_major: u32) -> String {
    let api = if server_major >= 22 { "v4" } else { "v1" };
    format!("{SPREED}/api/{api}/call/{token}")
}

/// `slotCallStateReceived`: true when the dialog must close (nobody in
/// the call, or this user in it).
pub fn call_over(v: &Value, own_id: &str, server_major: u32) -> bool {
    if v["ok"] != true {
        // `statusCode != 200`: the dialog stays
        return false;
    }
    let Some(participants) = v["data"]["ocs"]["data"].as_array() else {
        // a failed request changes nothing
        return false;
    };
    if participants.is_empty() {
        return true;
    }
    let key = if server_major >= 22 {
        "actorId"
    } else {
        "userId"
    };
    participants.iter().any(|p| p[key] == own_id)
}

/// What a call dialog's timers ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallTick {
    Nothing,
    /// Check the call's state now.
    Check,
    /// `slotNotificationTimerElapsed`: close the dialog.
    TimedOut,
}

/// An open call dialog (`CallNotificationDialog.qml` with its
/// `CallStateChecker`).
#[derive(Clone, Debug, PartialEq)]
pub struct CallDialog {
    pub account: String,
    pub id: i64,
    pub subject: String,
    pub token: String,
    /// The "Answer call" link (the `WEB` action), else the notification's.
    pub answer_link: String,
    pub answer_label: String,
    started: Instant,
    next_check: Instant,
    /// A check is running: no second one (`if (_stateCheckJob) return`).
    pub checking: bool,
}

impl CallDialog {
    pub fn new(item: &Item, now: Instant) -> Option<Self> {
        let talk = item.talk.as_ref()?;
        let web = item.actions.iter().find(|a| a.verb == "WEB");
        Some(Self {
            account: item.account.clone(),
            id: item.id,
            subject: item.subject.clone(),
            token: talk.token.clone(),
            answer_link: web.map_or_else(|| item.link.clone(), |a| a.link.clone()),
            answer_label: web.map(|a| a.label.clone()).unwrap_or_default(),
            started: now,
            next_check: now + STATUS_CHECK_INTERVAL,
            checking: false,
        })
    }

    pub fn tick(&mut self, now: Instant) -> CallTick {
        if now >= self.started + NOTIFICATION_TIMEOUT {
            return CallTick::TimedOut;
        }
        if now < self.next_check {
            return CallTick::Nothing;
        }
        self.next_check = now + STATUS_CHECK_INTERVAL;
        if self.checking {
            return CallTick::Nothing;
        }
        self.checking = true;
        CallTick::Check
    }

    /// When the next timer fires.
    pub fn next_deadline(&self) -> Instant {
        self.next_check.min(self.started + NOTIFICATION_TIMEOUT)
    }
}

#[cfg(test)]
mod tests;
