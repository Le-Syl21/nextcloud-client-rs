// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

use serde_json::json;

use super::*;
use crate::activity::parse_notifications;

/// An `ocs` answer as the daemon gives it.
fn answer(data: Value) -> Value {
    json!({"ok": true, "http_status": 200, "data": {"ocs": {"meta": {}, "data": data}}})
}

#[test]
fn talk_notifications_get_a_reply_action() {
    rust_i18n::set_locale("en");
    let v = answer(json!([
        {"notification_id": 1, "object_type": "chat", "object_id": "abc123/42",
         "subject": "User 2 mentioned you", "message": "hi",
         "subjectRichParameters": {"user": {"type": "user", "id": "user2", "name": "User 2"}},
         "actions": [{"label": "View chat", "link": "https://x/call/abc123", "type": "WEB", "primary": false}]},
        // server < 24: the token only
        {"notification_id": 2, "object_type": "chat", "object_id": "abc123", "actions": []},
        {"notification_id": 3, "object_type": "call", "object_id": "def456",
         "subjectRichParameters": {"user": {"type": "user", "id": "user2", "name": "User 2"}},
         "actions": [{"label": "Answer call", "link": "https://x/call/def456", "type": "WEB", "primary": true}]},
        {"notification_id": 4, "object_type": "files", "object_id": "7", "actions": []},
    ]));
    let items = parse_notifications("a", &v);
    let talk = |i: usize| items[i].talk.clone();
    assert_eq!(
        talk(0),
        Some(TalkData {
            token: "abc123".into(),
            message_id: "42".into()
        })
    );
    assert_eq!(
        talk(1),
        Some(TalkData {
            token: "abc123".into(),
            message_id: String::new()
        })
    );
    assert_eq!(
        talk(2),
        Some(TalkData {
            token: "def456".into(),
            message_id: String::new()
        })
    );
    assert_eq!(talk(3), None);
    // chat: Reply is primary and first
    assert_eq!(
        items[0]
            .actions
            .iter()
            .map(|a| (a.verb.as_str(), a.primary))
            .collect::<Vec<_>>(),
        [("REPLY", true), ("WEB", false)]
    );
    assert_eq!(items[0].actions[0].label, "Reply");
    // a call from a user: the server's "Answer call" stays first
    assert_eq!(
        items[2]
            .actions
            .iter()
            .map(|a| (a.verb.as_str(), a.primary))
            .collect::<Vec<_>>(),
        [("WEB", true), ("REPLY", false)]
    );
    assert!(items[3].actions.is_empty());
}

/// testtalkreply.cpp: the reply with and without `replyTo`, and the
/// message read back from the server's answer.
#[test]
fn reply_request_and_answer() {
    let (path, body) = reply_request("abc123", "test message 3", "");
    assert_eq!(path, "ocs/v2.php/apps/spreed/api/v1/chat/abc123");
    assert_eq!(body, json!({"message": "test message 3"}));
    let (_, body) = reply_request("abc123", "test message 2", "11");
    assert_eq!(body, json!({"message": "test message 2", "replyTo": 11}));
    let sent = answer(
        json!({"id": 12, "token": "abc123", "message": "test message 2",
        "parent": {"id": 10, "message": "test message 1"}}),
    );
    assert_eq!(reply_sent(&sent).as_deref(), Some("test message 2"));
    assert_eq!(reply_sent(&json!({"ok": false})), None);
}

#[test]
fn incoming_calls_are_recent_and_wanted() {
    let v = answer(json!([
        {"notification_id": 1, "object_type": "call", "object_id": "t1", "datetime": "2026-12-13T10:00:00+00:00"},
        {"notification_id": 2, "object_type": "call", "object_id": "t2", "datetime": "2026-12-13T09:57:00+00:00"},
        {"notification_id": 3, "object_type": "call", "object_id": "t3", "datetime": "2026-12-13T10:00:00+00:00", "shouldNotify": false},
        {"notification_id": 4, "object_type": "chat", "object_id": "t4/1", "datetime": "2026-12-13T10:00:00+00:00"},
    ]));
    let items = parse_notifications("a", &v);
    let now = crate::activity::parse_time("2026-12-13T10:01:00+00:00");
    let ids: Vec<i64> = incoming_calls(&items, now).iter().map(|i| i.id).collect();
    assert_eq!(ids, [1]);
}

#[test]
fn call_state_as_call_state_checker() {
    assert_eq!(server_major("31.0.2.1"), 31);
    assert_eq!(server_major(""), 0);
    assert_eq!(
        call_state_path("t", 31),
        "ocs/v2.php/apps/spreed/api/v4/call/t"
    );
    assert_eq!(
        call_state_path("t", 21),
        "ocs/v2.php/apps/spreed/api/v1/call/t"
    );
    // abandoned
    assert!(call_over(&answer(json!([])), "me", 31));
    // others only: keep ringing
    assert!(!call_over(&answer(json!([{"actorId": "bob"}])), "me", 31));
    // joined (v4: actorId, v1: userId)
    assert!(call_over(
        &answer(json!([{"actorId": "bob"}, {"actorId": "me"}])),
        "me",
        31
    ));
    assert!(call_over(&answer(json!([{"userId": "me"}])), "me", 21));
    assert!(!call_over(&answer(json!([{"userId": "me"}])), "me", 31));
    // a failed request changes nothing
    assert!(!call_over(
        &json!({"ok": false, "http_status": 404}),
        "me",
        31
    ));
}

#[test]
fn call_dialog_timers() {
    let v = answer(
        json!([{"notification_id": 9, "object_type": "call", "object_id": "tok",
        "subject": "Bob would like to talk with you", "link": "https://x/call/tok",
        "actions": [{"label": "Answer call", "link": "https://x/call/tok#answer", "type": "WEB", "primary": true}]}]),
    );
    let items = parse_notifications("a", &v);
    let t0 = Instant::now();
    let mut d = CallDialog::new(&items[0], t0).unwrap();
    assert_eq!(
        (d.token.as_str(), d.answer_link.as_str()),
        ("tok", "https://x/call/tok#answer")
    );
    assert_eq!(d.tick(t0 + Duration::from_secs(4)), CallTick::Nothing);
    assert_eq!(d.tick(t0 + Duration::from_secs(5)), CallTick::Check);
    // the check still runs: no second one
    assert_eq!(d.tick(t0 + Duration::from_secs(10)), CallTick::Nothing);
    d.checking = false;
    assert_eq!(d.tick(t0 + Duration::from_secs(15)), CallTick::Check);
    assert_eq!(d.next_deadline(), t0 + Duration::from_secs(20));
    assert_eq!(d.tick(t0 + Duration::from_secs(60)), CallTick::TimedOut);
    let mut files = items[0].clone();
    files.talk = None;
    assert!(CallDialog::new(&files, t0).is_none());
}
