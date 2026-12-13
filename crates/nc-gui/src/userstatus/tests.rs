// SPDX-FileCopyrightText: 2021 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! test/testsetuserstatusdialog.cpp (`FakeUserStatusConnector`), and the
//! requests and answers of `OcsUserStatusConnector`.

use serde_json::json;

use super::*;

/// `FakeUserStatusConnector`.
#[derive(Default)]
struct Fake {
    user_status: UserStatus,
    predefined: Vec<UserStatus>,
    set_by_caller: UserStatus,
    set_calls: usize,
    message_cleared: bool,
    could_not_fetch_predefined: bool,
    could_not_fetch_user_status: bool,
    could_not_set: bool,
    not_supported: bool,
    emojis_not_supported: bool,
    could_not_clear: bool,
    reject: bool,
    defer_set_signal: bool,
    events: Vec<ConnectorEvent>,
}

impl Connector for Fake {
    fn fetch_user_status(&mut self) {
        let e = if self.could_not_fetch_user_status {
            ConnectorEvent::Error(ConnectorError::CouldNotFetchUserStatus)
        } else if self.not_supported {
            ConnectorEvent::Error(ConnectorError::UserStatusNotSupported)
        } else if self.emojis_not_supported {
            ConnectorEvent::Error(ConnectorError::EmojisNotSupported)
        } else {
            ConnectorEvent::UserStatusFetched(self.user_status.clone())
        };
        self.events.push(e);
    }

    fn fetch_predefined_statuses(&mut self) {
        self.events.push(if self.could_not_fetch_predefined {
            ConnectorEvent::Error(ConnectorError::CouldNotFetchPredefinedUserStatuses)
        } else {
            ConnectorEvent::PredefinedStatusesFetched(self.predefined.clone())
        });
    }

    fn set_user_status(&mut self, status: &UserStatus) -> bool {
        self.set_calls += 1;
        if self.reject {
            return false;
        }
        if self.could_not_set {
            self.events
                .push(ConnectorEvent::Error(ConnectorError::CouldNotSetUserStatus));
            return false;
        }
        self.set_by_caller = status.clone();
        if !self.defer_set_signal {
            self.events.push(ConnectorEvent::UserStatusSet);
        }
        true
    }

    fn clear_message(&mut self) {
        if self.could_not_clear {
            self.events
                .push(ConnectorEvent::Error(ConnectorError::CouldNotClearMessage));
        } else {
            self.message_cleared = true;
            self.events.push(ConnectorEvent::MessageCleared);
        }
    }

    fn user_status(&self) -> UserStatus {
        UserStatus::default()
    }

    fn supports_busy_status(&self) -> bool {
        true
    }

    fn take_events(&mut self) -> Vec<ConnectorEvent> {
        std::mem::take(&mut self.events)
    }
}

type Model = SelectorModel<Fake>;

fn fake(m: &mut Model) -> &mut Fake {
    m.connector_mut().unwrap()
}

fn emit(m: &mut Model, e: ConnectorEvent) {
    fake(m).events.push(e);
    m.process();
}

/// `createDateTime()`: 2021-07-27 12:00 UTC.
fn date_time() -> Timestamp {
    "2021-07-27T12:00:00Z".parse().unwrap()
}

/// `createFakePredefinedStatuses`.
fn predefined(now: Timestamp) -> Vec<UserStatus> {
    vec![UserStatus {
        id: "fake-id".into(),
        message: "Predefined status".into(),
        icon: "🏖".into(),
        state: OnlineStatus::Online,
        message_predefined: true,
        clear_at: Some(ClearAt::Timestamp(now.as_second() + 60 * 60)),
    }]
}

fn model_with(f: Fake) -> Model {
    SelectorModel::new(Some(f))
}

fn model() -> Model {
    model_with(Fake::default())
}

#[test]
fn ctor_fetch_status_and_predefined_statuses() {
    let now = Timestamp::now();
    let status = UserStatus {
        id: "fake-id".into(),
        message: "Some status".into(),
        icon: "❤".into(),
        state: OnlineStatus::DoNotDisturb,
        message_predefined: false,
        clear_at: Some(ClearAt::Timestamp(now.as_second() + 24 * 3600)),
    };
    let predefined = predefined(date_time());
    let m = model_with(Fake {
        user_status: status.clone(),
        predefined: predefined.clone(),
        ..Default::default()
    });
    assert!(m.user_status_loaded());
    assert_eq!(m.user_status_message(), "Some status");
    assert_eq!(m.user_status_emoji(), "❤");
    assert_eq!(m.online_status(), OnlineStatus::DoNotDisturb);
    assert_eq!(m.clear_at_display_string(now), ClearAtText::Days(1));
    assert_eq!(m.predefined_statuses(), predefined.as_slice());
}

#[test]
fn ctor_no_status_set_show_sensible_defaults() {
    let m: Model = SelectorModel::new(None);
    assert!(!m.user_status_loaded());
    assert_eq!(m.user_status_message(), "");
    assert_eq!(m.user_status_emoji(), "");
    assert_eq!(
        m.clear_at_display_string(Timestamp::now()),
        ClearAtText::DontClear
    );
}

#[test]
fn ctor_fetch_status_but_no_status_set_show_sensible_defaults() {
    let m = model_with(Fake {
        user_status: UserStatus {
            state: OnlineStatus::Offline,
            ..Default::default()
        },
        ..Default::default()
    });
    assert!(m.user_status_loaded());
    assert_eq!(m.online_status(), OnlineStatus::Offline);
    assert_eq!(m.user_status_message(), "");
    assert_eq!(m.user_status_emoji(), "");
    assert_eq!(
        m.clear_at_display_string(Timestamp::now()),
        ClearAtText::DontClear
    );
}

#[test]
fn set_online_status_changes_the_status() {
    let mut m = model();
    m.set_online_status(OnlineStatus::Invisible);
    assert_eq!(m.online_status(), OnlineStatus::Invisible);
    assert_eq!(fake(&mut m).set_calls, 1);
}

#[test]
fn set_online_status_default_emits_finished() {
    let mut m = model();
    m.set_online_status(OnlineStatus::Away);
    assert_eq!(fake(&mut m).set_calls, 1);
    assert_eq!(m.finished, 1);
}

#[test]
fn set_online_status_finish_on_online_status_set_false_does_not_emit_finished() {
    let mut m = model();
    m.set_finish_on_online_status_set(false);
    m.set_online_status(OnlineStatus::Away);
    assert_eq!(fake(&mut m).set_calls, 1);
    assert_eq!(fake(&mut m).set_by_caller.state, OnlineStatus::Away);
    assert_eq!(m.finished, 0);
}

#[test]
fn set_online_status_finish_on_online_status_set_false_ignores_extra_finished_signal() {
    let mut m = model();
    m.set_finish_on_online_status_set(false);
    m.set_online_status(OnlineStatus::Away);
    emit(&mut m, ConnectorEvent::UserStatusSet);
    assert_eq!(m.finished, 0);
}

#[test]
fn set_user_status_rejected_save_after_online_status_does_not_finish_on_online_status_completion() {
    let mut m = model_with(Fake {
        defer_set_signal: true,
        ..Default::default()
    });
    m.set_finish_on_online_status_set(false);
    m.set_online_status(OnlineStatus::Away);
    fake(&mut m).reject = true;
    m.set_user_status_message("Some status");
    m.set_user_status();
    assert_eq!(fake(&mut m).set_calls, 2);
    emit(&mut m, ConnectorEvent::UserStatusSet);
    emit(&mut m, ConnectorEvent::UserStatusSet);
    assert_eq!(m.finished, 0);
    fake(&mut m).reject = false;
    fake(&mut m).defer_set_signal = false;
    m.set_user_status();
    assert_eq!(fake(&mut m).set_calls, 3);
    assert_eq!(m.finished, 1);
}

#[test]
fn set_user_status_finish_on_online_status_set_false_still_emits_finished() {
    let mut m = model();
    m.set_finish_on_online_status_set(false);
    m.set_user_status_message("Some status");
    m.set_user_status();
    assert_eq!(m.finished, 1);
}

#[test]
fn clear_user_status_finish_on_online_status_set_false_still_emits_finished() {
    let mut m = model();
    m.set_finish_on_online_status_set(false);
    m.clear_user_status();
    assert!(fake(&mut m).message_cleared);
    assert_eq!(m.finished, 1);
}

#[test]
fn set_online_status_error_does_not_emit_finished() {
    let mut m = model_with(Fake {
        could_not_set: true,
        ..Default::default()
    });
    m.set_finish_on_online_status_set(false);
    m.set_online_status(OnlineStatus::Away);
    assert_eq!(fake(&mut m).set_calls, 1);
    assert_eq!(m.error(), Some(ModelError::CouldNotSet));
    assert_eq!(m.finished, 0);
}

#[test]
fn set_user_status_set_custom_message_user_status_set_correct() {
    let mut m = model();
    m.set_online_status(OnlineStatus::Online);
    m.set_user_status_message("Some status");
    m.set_user_status_emoji("❤");
    m.set_clear_at(ClearStageType::HalfHour);
    m.set_user_status();
    assert_eq!(m.finished, 1);
    let set = fake(&mut m).set_by_caller.clone();
    assert_eq!(set.icon, "❤");
    assert_eq!(set.message, "Some status");
    assert_eq!(set.state, OnlineStatus::Online);
    assert!(!set.message_predefined);
    assert_eq!(set.clear_at, Some(ClearAt::Period(60 * 30)));
}

#[test]
fn set_user_status_message_predefined_status_was_set_user_status_set_correct() {
    let mut m = model_with(Fake {
        predefined: predefined(date_time()),
        ..Default::default()
    });
    let p = m.predefined_statuses()[0].clone();
    m.set_predefined_status(&p);
    m.set_online_status(OnlineStatus::Online);
    m.set_user_status_message("Some status");
    m.set_clear_at(ClearStageType::HalfHour);
    m.set_user_status();
    assert_eq!(m.finished, 1);
    let set = fake(&mut m).set_by_caller.clone();
    assert_eq!(set.message, "Some status");
    assert_eq!(set.state, OnlineStatus::Online);
    assert!(!set.message_predefined);
    assert_eq!(set.clear_at, Some(ClearAt::Period(60 * 30)));
}

#[test]
fn set_user_status_emoji_predefined_status_was_set_user_status_set_correct() {
    let mut m = model_with(Fake {
        predefined: predefined(date_time()),
        ..Default::default()
    });
    let p = m.predefined_statuses()[0].clone();
    m.set_predefined_status(&p);
    m.set_online_status(OnlineStatus::Online);
    m.set_user_status_emoji("❤");
    m.set_clear_at(ClearStageType::HalfHour);
    m.set_user_status();
    assert_eq!(m.finished, 1);
    let set = fake(&mut m).set_by_caller.clone();
    assert_eq!(set.icon, "❤");
    assert_eq!(set.state, OnlineStatus::Online);
    assert!(!set.message_predefined);
    assert_eq!(set.clear_at, Some(ClearAt::Period(60 * 30)));
}

#[test]
fn set_predefined_status_sets_the_user_status() {
    let now = date_time();
    let predefined = predefined(now);
    let mut m = model_with(Fake {
        predefined: predefined.clone(),
        ..Default::default()
    });
    m.set_predefined_status(&m.predefined_statuses()[0].clone());
    assert_eq!(m.user_status_message(), predefined[0].message);
    assert_eq!(m.user_status_emoji(), predefined[0].icon);
    assert_eq!(m.online_status(), predefined[0].state);
    assert_eq!(m.clear_at_display_string(now), ClearAtText::Hours(1));
}

#[test]
fn set_clear_at_stages() {
    let now = Timestamp::now();
    for (stage, text) in [
        (ClearStageType::DontClear, ClearAtText::DontClear),
        (ClearStageType::HalfHour, ClearAtText::Minutes(30)),
        (ClearStageType::OneHour, ClearAtText::Hours(1)),
        (ClearStageType::FourHour, ClearAtText::Hours(4)),
        (ClearStageType::Today, ClearAtText::Today),
        (ClearStageType::Week, ClearAtText::ThisWeek),
    ] {
        let mut m = model();
        m.set_clear_at(stage);
        assert_eq!(m.clear_at_display_string(now), text, "{stage:?}");
    }
}

#[test]
fn clear_at_stages() {
    let m = model();
    assert_eq!(
        m.clear_at_display_string(Timestamp::now()),
        ClearAtText::DontClear
    );
    assert_eq!(CLEAR_STAGES.len(), 6);
    assert_eq!(CLEAR_STAGES[0], ClearStageType::DontClear);
    assert_eq!(CLEAR_STAGES[5], ClearStageType::Week);
}

#[test]
fn clear_at_timestamp() {
    let now = date_time();
    for (secs, text) in [
        (30, ClearAtText::LessThanAMinute),
        (60, ClearAtText::Minutes(1)),
        (60 * 30, ClearAtText::Minutes(30)),
        (60 * 60, ClearAtText::Hours(1)),
        (60 * 60 * 4, ClearAtText::Hours(4)),
        (24 * 3600, ClearAtText::Days(1)),
        (7 * 24 * 3600, ClearAtText::Days(7)),
    ] {
        let m: Model = SelectorModel::with_status(UserStatus {
            clear_at: Some(ClearAt::Timestamp(now.as_second() + secs)),
            ..Default::default()
        });
        assert_eq!(m.clear_at_display_string(now), text, "{secs}");
    }
}

#[test]
fn clear_at_end_of() {
    for (end, text) in [("day", ClearAtText::Today), ("week", ClearAtText::ThisWeek)] {
        let m: Model = SelectorModel::with_status(UserStatus {
            clear_at: Some(ClearAt::EndOf(end.into())),
            ..Default::default()
        });
        assert_eq!(m.clear_at_display_string(Timestamp::now()), text);
    }
}

#[test]
fn clear_at_after_period() {
    for (p, text) in [
        (60 * 30, ClearAtText::Minutes(30)),
        (3600, ClearAtText::Hours(1)),
    ] {
        let m: Model = SelectorModel::with_status(UserStatus {
            clear_at: Some(ClearAt::Period(p)),
            ..Default::default()
        });
        assert_eq!(m.clear_at_display_string(Timestamp::now()), text);
    }
}

#[test]
fn clear_user_status() {
    let mut m = model();
    m.clear_user_status();
    assert!(fake(&mut m).message_cleared);
}

#[test]
fn error_could_not_fetch_predefined_statuses() {
    let m = model_with(Fake {
        could_not_fetch_predefined: true,
        ..Default::default()
    });
    assert_eq!(m.error(), Some(ModelError::CouldNotFetchPredefined));
}

#[test]
fn error_could_not_fetch_user_status() {
    let m = model_with(Fake {
        could_not_fetch_user_status: true,
        ..Default::default()
    });
    assert!(!m.user_status_loaded());
    assert_eq!(m.error(), Some(ModelError::CouldNotFetchStatus));
}

#[test]
fn error_could_not_fetch_user_status_clears_status_and_disables_writes() {
    let mut m = model_with(Fake {
        user_status: UserStatus {
            id: "fake-id".into(),
            message: "Old message".into(),
            icon: "old-icon".into(),
            state: OnlineStatus::DoNotDisturb,
            ..Default::default()
        },
        ..Default::default()
    });
    assert!(m.user_status_loaded());
    assert_eq!(m.user_status_message(), "Old message");
    assert_eq!(m.user_status_emoji(), "old-icon");
    emit(
        &mut m,
        ConnectorEvent::Error(ConnectorError::CouldNotFetchUserStatus),
    );
    assert!(!m.user_status_loaded());
    assert_eq!(m.user_status_message(), "");
    assert_eq!(m.user_status_emoji(), "");
    assert_eq!(
        m.clear_at_display_string(Timestamp::now()),
        ClearAtText::DontClear
    );
    m.set_user_status_message("Should not be saved");
    m.set_user_status();
    assert_eq!(fake(&mut m).set_calls, 0);
}

#[test]
fn error_user_status_not_supported() {
    let m = model_with(Fake {
        not_supported: true,
        ..Default::default()
    });
    assert_eq!(m.error(), Some(ModelError::NotSupported));
}

#[test]
fn error_could_set_user_status() {
    let mut m = model_with(Fake {
        could_not_set: true,
        ..Default::default()
    });
    m.set_user_status();
    assert_eq!(m.error(), Some(ModelError::CouldNotSet));
}

#[test]
fn error_emojis_not_supported() {
    let m = model_with(Fake {
        emojis_not_supported: true,
        ..Default::default()
    });
    assert_eq!(m.error(), Some(ModelError::EmojisNotSupported));
}

#[test]
fn error_could_not_clear_message() {
    let mut m = model_with(Fake {
        could_not_clear: true,
        ..Default::default()
    });
    m.clear_user_status();
    assert_eq!(m.error(), Some(ModelError::CouldNotClear));
}

#[test]
fn error_set_user_status_clears_error_message() {
    let mut m = model();
    fake(&mut m).could_not_set = true;
    m.set_user_status();
    assert!(m.error().is_some());
    fake(&mut m).could_not_set = false;
    m.set_user_status();
    assert!(m.error().is_none());
}

#[test]
fn error_clear_user_status_clears_error_message() {
    let mut m = model();
    fake(&mut m).could_not_set = true;
    m.set_user_status();
    assert!(m.error().is_some());
    fake(&mut m).could_not_set = false;
    m.clear_user_status();
    assert!(m.error().is_none());
}

// --- OcsUserStatusConnector ---

fn ok(data: Value) -> Value {
    json!({"ok": true, "data": {"ocs": {"meta": {"statuscode": 200}, "data": data}}})
}

fn caps() -> UserStatusCaps {
    UserStatusCaps {
        enabled: true,
        emoji: true,
        busy: true,
    }
}

/// 2021-07-27 (a Tuesday) 12:00 in Paris.
fn paris_noon() -> ZonedDateTime {
    "2021-07-27T12:00:00+02:00[Europe/Paris]".parse().unwrap()
}

#[test]
fn ocs_connector_fetches_and_sets_the_status() {
    let mut m = SelectorModel::new(Some(OcsConnector::new(caps())));
    let ops = m.connector_mut().unwrap().take_ops();
    let paths: Vec<(&str, &str)> = ops.iter().map(|o| (o.method, o.path.as_str())).collect();
    assert_eq!(
        paths,
        [
            ("GET", "ocs/v2.php/apps/user_status/api/v1/user_status"),
            (
                "GET",
                "ocs/v2.php/apps/user_status/api/v1/predefined_statuses"
            ),
        ]
    );
    m.connector_mut().unwrap().on_reply(
        ops[0].id,
        &ok(
            json!({"userId": "admin", "message": " Lunch ", "messageId": null, "icon": "🍔",
            "clearAt": 1627387200, "status": "away", "messageIsPredefined": false}),
        ),
    );
    m.connector_mut().unwrap().on_reply(
        ops[1].id,
        &ok(json!([
            {"id": "meeting", "icon": "📅", "message": "In a meeting", "clearAt": {"type": "period", "time": 3600}},
            {"id": "vacationing", "icon": "🌴", "message": "Vacationing", "clearAt": null},
            {"id": "remote-work", "icon": "🏡", "message": "Working remotely", "clearAt": {"type": "end-of", "time": "day"}},
        ])),
    );
    m.process();
    assert!(m.user_status_loaded());
    assert!(m.server_status_changed);
    assert_eq!(m.online_status(), OnlineStatus::Away);
    assert_eq!(m.user_status_message(), "Lunch");
    assert_eq!(
        m.user_status().clear_at,
        Some(ClearAt::Timestamp(1627387200))
    );
    let p = m.predefined_statuses().to_vec();
    assert_eq!(p.len(), 3);
    assert_eq!(p[0].clear_at, Some(ClearAt::Period(3600)));
    assert_eq!(p[1].clear_at, None);
    assert_eq!(p[2].clear_at, Some(ClearAt::EndOf("day".into())));
    assert!(p.iter().all(|s| s.message_predefined));

    // A predefined message "today", and the online status.
    m.connector_mut().unwrap().clock = paris_noon;
    m.set_predefined_status(&p[2]);
    m.set_online_status(OnlineStatus::DoNotDisturb);
    let ops = m.connector_mut().unwrap().take_ops();
    assert_eq!(ops.len(), 2);
    assert_eq!(ops[0].method, "PUT");
    assert_eq!(ops[0].path, format!("{BASE}/user_status/status"));
    assert_eq!(ops[0].body, Some(json!({"statusType": "dnd"})));
    assert_eq!(
        ops[1].path,
        format!("{BASE}/user_status/message/predefined")
    );
    // Midnight in Paris.
    assert_eq!(
        ops[1].body,
        Some(json!({"messageId": "remote-work", "clearAt": 1627423200}))
    );
    // Another save while these run is refused.
    m.set_user_status();
    assert!(m.connector_mut().unwrap().take_ops().is_empty());
    m.connector_mut()
        .unwrap()
        .on_reply(ops[0].id, &ok(json!({"status": "dnd"})));
    m.process();
    assert_eq!(m.finished, 1);
    m.connector_mut()
        .unwrap()
        .on_reply(ops[1].id, &ok(json!({})));
    m.process();
    assert_eq!(m.finished, 2);
    // The message is fetched again.
    let ops = m.connector_mut().unwrap().take_ops();
    assert_eq!(ops[0].path, format!("{BASE}/user_status"));
}

#[test]
fn ocs_connector_custom_message_and_clear() {
    let mut c = OcsConnector::new(caps());
    c.clock = paris_noon;
    let status = UserStatus {
        message: "Focus".into(),
        clear_at: Some(ClearAt::EndOf("week".into())),
        ..Default::default()
    };
    assert!(c.set_user_status(&status));
    let ops = c.take_ops();
    assert_eq!(ops.len(), 1, "the online status is unchanged");
    assert_eq!(ops[0].path, format!("{BASE}/user_status/message/custom"));
    // The next Monday at midnight in Paris.
    assert_eq!(
        ops[0].body,
        Some(json!({"statusIcon": null, "message": "Focus", "clearAt": 1627855200}))
    );
    c.on_reply(ops[0].id, &json!({"ok": false, "http_status": 400}));
    assert_eq!(
        c.take_events(),
        [ConnectorEvent::Error(ConnectorError::CouldNotSetUserStatus)]
    );
    c.clear_message();
    let ops = c.take_ops();
    assert_eq!(
        (ops[0].method, ops[0].path.as_str()),
        (
            "DELETE",
            "ocs/v2.php/apps/user_status/api/v1/user_status/message"
        )
    );
    c.on_reply(ops[0].id, &ok(json!([])));
    assert_eq!(c.take_events(), [ConnectorEvent::MessageCleared]);
}

#[test]
fn ocs_connector_without_the_capability() {
    let mut c = OcsConnector::new(UserStatusCaps::default());
    c.fetch_user_status();
    assert!(!c.set_user_status(&UserStatus::default()));
    assert!(c.take_ops().is_empty());
    assert_eq!(
        c.take_events(),
        [
            ConnectorEvent::Error(ConnectorError::UserStatusNotSupported),
            ConnectorEvent::Error(ConnectorError::UserStatusNotSupported)
        ]
    );
    // Without emoji support a custom message is refused.
    let mut c = OcsConnector::new(UserStatusCaps {
        enabled: true,
        emoji: false,
        busy: false,
    });
    assert!(c.set_user_status(&UserStatus::default()));
    assert!(c.take_ops().is_empty());
    assert_eq!(
        c.take_events(),
        [ConnectorEvent::Error(ConnectorError::EmojisNotSupported)]
    );
}

#[test]
fn online_status_strings() {
    for s in ["online", "dnd", "away", "busy", "offline", "invisible"] {
        assert_eq!(OnlineStatus::parse(s).as_str(), s);
    }
    assert_eq!(OnlineStatus::parse("DND"), OnlineStatus::DoNotDisturb);
    assert_eq!(OnlineStatus::parse("?"), OnlineStatus::Online);
    assert_eq!(parse_user_status(&ok(json!([]))), UserStatus::default());
}
