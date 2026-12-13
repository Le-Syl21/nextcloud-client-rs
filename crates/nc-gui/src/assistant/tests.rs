// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! testassistantmodels.cpp and testassistantcontroller.cpp (v35.0.5); the
//! fake client is the controller's queue of [`Op`]s.

use serde_json::{Value, json};

use super::*;

fn ocs(data: Value) -> Value {
    json!({"ocs": {"data": data}})
}

fn message(id: i64, conversation: i64, role: &str, content: &str) -> Value {
    json!({"id": id, "sessionId": conversation, "role": role, "content": content, "timestamp": 1})
}

fn human_messages(conversation: i64, enveloped: bool) -> Value {
    let list = json!([message(1, conversation, "human", "Question")]);
    if enveloped { ocs(list) } else { list }
}

fn chat_task_types() -> Value {
    ocs(json!({"types": {CHAT_TASK_TYPE: {"name": "Chat", "description": "A conversation"}}}))
}

fn conversation(id: i64, title: &str) -> Value {
    json!({"id": id, "title": title, "timestamp": 1})
}

/// The controller and its fake client.
struct Fixture {
    c: Controller,
    sent: Vec<Op>,
}

impl Fixture {
    fn new() -> Self {
        rust_i18n::set_locale("en");
        let mut c = Controller::new(true);
        c.now_secs = || 1_700_000_000;
        Self {
            c,
            sent: Vec::new(),
        }
    }

    fn pump(&mut self) {
        self.sent.extend(self.c.take_ops());
    }

    fn count(&mut self, kind: OpKind) -> usize {
        self.pump();
        self.sent.iter().filter(|o| o.kind == kind).count()
    }

    fn last(&mut self, kind: OpKind) -> Op {
        self.pump();
        self.sent
            .iter()
            .rev()
            .find(|o| o.kind == kind)
            .cloned()
            .unwrap()
    }

    /// Delivers the answer of the last op of `kind`, with its generation.
    fn deliver(&mut self, kind: OpKind, json: Value, status: i64) {
        let g = self.last(kind.clone()).generation;
        self.deliver_at(kind, g, json, status);
    }

    fn deliver_at(&mut self, kind: OpKind, g: u64, json: Value, status: i64) {
        self.c.on_reply(kind, g, &json, status);
        self.pump();
    }
}

#[test]
fn task_types_filter_sort_and_expose_metadata() {
    rust_i18n::set_locale("en");
    let text = |k: &str| json!({k: {"type": "Text"}});
    let types = task_types_from(&ocs(json!({"types": {
        "core:text2text:summarize": {"name": "Summarize", "description": "Shorten text",
            "inputShape": text("input"), "outputShape": text("output")},
        "core:text2text:chat": {},
        "core:text2text:translate": {"name": "Translate"},
        "core:audio2text:transcribe": {"inputShape": {"audio": {"type": "Audio"}}, "outputShape": text("output")},
    }})));
    let ids: Vec<&str> = types.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "core:text2text:chat",
            "core:text2text:summarize",
            "core:text2text:translate"
        ]
    );
    assert_eq!(types[0].name, "Chat");
    assert!(types[0].is_chat);
    assert_eq!(types[1].name, "Summarize");
    assert_eq!(types[1].description, "Shorten text");
    assert!(task_types_from(&ocs(json!({}))).is_empty());
}

#[test]
fn tasks_filter_flatten_and_map_statuses() {
    rust_i18n::set_locale("en");
    let ty = "core:text2text:summarize";
    let task = |id: i64, ty: &str, status: &str, app: &str| {
        json!({"id": id, "type": ty, "appId": app, "status": status,
               "input": {"input": "Question"}, "output": {"output": "Answer"}})
    };
    let tasks = tasks_from(
        &ocs(json!({"tasks": [
            task(1, ty, "STATUS_SCHEDULED", "assistant"),
            task(2, ty, "STATUS_RUNNING", "assistant"),
            task(3, ty, "STATUS_SUCCESSFUL", "assistant"),
            task(4, ty, "STATUS_FAILED", "assistant"),
            task(5, ty, "unexpected", "assistant"),
            task(6, "core:text2text:other", "STATUS_SUCCESSFUL", "assistant"),
            task(7, ty, "STATUS_SUCCESSFUL", "other-app"),
        ]})),
        ty,
    );
    assert_eq!(tasks.len(), 5);
    assert_eq!(
        (tasks[0].input.as_str(), tasks[0].output.as_str()),
        ("Question", "Answer")
    );
    let texts: Vec<&str> = tasks.iter().map(|t| t.status_text.as_str()).collect();
    assert_eq!(
        texts,
        ["Scheduled", "In progress", "Completed", "Failed", "Unknown"]
    );
    assert!(tasks[1].running);
    assert!(!tasks[2].running);
    let one = tasks_from(&ocs(json!({"task": task(8, ty, "3", "")})), ty);
    assert_eq!((one.len(), one[0].id, one[0].running), (1, 8, false));
}

#[test]
fn conversations_select_rename_prepend() {
    let mut f = Fixture::new();
    f.c.conversations = [conversation(41, "First"), json!({"id": 42, "timestamp": 1})]
        .iter()
        .map(|c| conversation_from(c, 41))
        .collect();
    assert!(f.c.conversations[0].selected);
    assert!(
        !f.c.conversations[1].title.is_empty(),
        "the date as a title"
    );
    f.c.select_in_list(42);
    assert!(!f.c.conversations[0].selected && f.c.conversations[1].selected);
    assert_eq!(f.c.title_of(41), "First");
}

#[test]
fn messages_normalize_roles_and_session_keys() {
    let a = message_from(
        &json!({"id": 1, "session_id": 41, "role": "human", "content": "Question", "timestamp": 1}),
    );
    let b = message_from(
        &json!({"id": 2, "sessionId": 41, "role": "assistant", "content": "Answer", "timestamp": 1}),
    );
    assert_eq!((a.role.as_str(), a.session_id), ("user", 41));
    assert_eq!(
        (b.role.as_str(), b.session_id, b.text.as_str()),
        ("assistant", 41, "Answer")
    );
    assert!(!b.date_text.is_empty());
    assert_eq!(json_integer(&json!("12"), -1), 12);
    assert_eq!(json_integer(&json!(null), -1), -1);
    assert_eq!(
        text_from_value(&json!({"output": {"text": "deep"}})),
        "deep"
    );
}

#[test]
fn load_data_loads_chat_type_and_wrapped_conversations() {
    let mut f = Fixture::new();
    f.c.load_data();
    assert_eq!(f.count(OpKind::TaskTypes), 1);
    assert!(f.c.request_in_progress);
    f.deliver(OpKind::TaskTypes, chat_task_types(), 100);
    assert_eq!(f.c.task_types.len(), 1);
    assert_eq!(f.c.selected_task_type_id(), CHAT_TASK_TYPE);
    assert_eq!(f.c.selected_task_type_name(), "Chat");
    assert_eq!(f.count(OpKind::ChatConversations), 1);
    f.deliver(
        OpKind::ChatConversations,
        ocs(json!([conversation(42, "Conversation")])),
        200,
    );
    assert_eq!(f.c.conversations.len(), 1);
    assert!(!f.c.request_in_progress);
    assert!(f.c.error.is_empty());
}

#[test]
fn load_data_rejects_malformed_task_types() {
    let mut f = Fixture::new();
    f.c.load_data();
    f.deliver(OpKind::TaskTypes, ocs(json!({})), 100);
    assert!(f.c.task_types.is_empty());
    assert!(f.c.selected_task_type_id().is_empty());
    assert!(!f.c.request_in_progress);
    assert!(!f.c.error.is_empty());
    assert_eq!(f.count(OpKind::ChatConversations), 0);
    f.c.submit_question("Question");
    assert_eq!(f.count(OpKind::TaskTypes), 2);
    f.deliver(OpKind::TaskTypes, ocs(json!({})), 100);
    assert!(f.c.selected_task_type_id().is_empty());
    assert_eq!(f.count(OpKind::CreateConversation), 0);
    assert_eq!(f.count(OpKind::Schedule), 0);
    assert!(!f.c.request_in_progress);
}

#[test]
fn wrapped_messages_update_conversation_state() {
    let mut f = Fixture::new();
    f.c.load_data();
    f.deliver(OpKind::TaskTypes, chat_task_types(), 100);
    f.deliver(
        OpKind::ChatConversations,
        ocs(json!([conversation(42, "Original title")])),
        200,
    );
    f.c.select_chat_conversation(42);
    f.deliver(OpKind::ChatMessages, human_messages(42, true), 200);
    assert_eq!(f.c.messages.len(), 1);
    assert_eq!(f.count(OpKind::CheckSession), 1);
    f.deliver(
        OpKind::CheckSession,
        ocs(json!({"sessionTitle": "Renamed conversation"})),
        200,
    );
    assert_eq!(f.c.selected_conversation_title(), "Renamed conversation");
    assert!(!f.c.request_in_progress);
    assert!(f.c.show_retry_response_generation);
    f.c.start_new_chat();
    f.c.select_chat_conversation(42);
    assert_eq!(f.c.selected_conversation_title(), "Renamed conversation");
}

#[test]
fn reload_clears_conversation_missing_from_server() {
    let mut f = Fixture::new();
    f.c.load_data();
    f.deliver(OpKind::TaskTypes, chat_task_types(), 100);
    f.deliver(
        OpKind::ChatConversations,
        ocs(json!([conversation(42, "Conversation")])),
        200,
    );
    f.c.select_chat_conversation(42);
    f.deliver(OpKind::ChatMessages, human_messages(42, true), 200);
    f.deliver(OpKind::CheckSession, ocs(json!({})), 200);
    assert_eq!(
        (f.c.messages.len(), f.c.selected_conversation_id()),
        (1, 42)
    );
    f.c.load_data();
    f.deliver(OpKind::TaskTypes, chat_task_types(), 100);
    f.deliver(OpKind::ChatConversations, ocs(json!([])), 200);
    assert_eq!(f.c.selected_conversation_id(), -1);
    assert!(f.c.selected_conversation_title().is_empty());
    assert!(f.c.messages.is_empty());
    assert!(!f.c.show_retry_response_generation);
}

#[test]
fn selecting_conversation_clears_previous_error() {
    let mut f = Fixture::new();
    f.c.select_chat_conversation(41);
    f.deliver(OpKind::ChatMessages, Value::Null, 500);
    assert!(!f.c.error.is_empty());
    f.c.select_chat_conversation(42);
    assert!(f.c.error.is_empty());
    assert_eq!(
        f.last(OpKind::ChatMessages).path,
        "ocs/v2.php/apps/assistant/chat/messages?sessionId=42"
    );
}

#[test]
fn wrapped_responses_complete_new_chat_workflow() {
    let mut f = Fixture::new();
    f.c.submit_question(" Question ");
    assert_eq!(f.count(OpKind::CreateConversation), 1);
    let create = f.last(OpKind::CreateConversation);
    assert_eq!(
        (create.method, create.path.as_str()),
        ("PUT", "ocs/v2.php/apps/assistant/chat/new_session")
    );
    assert_eq!(
        create.body,
        Some(json!({"timestamp": 1_700_000_000, "title": "Question"}))
    );
    f.deliver(
        OpKind::CreateConversation,
        ocs(json!({"session": conversation(42, "Question")})),
        200,
    );
    assert_eq!(f.c.selected_conversation_id(), 42);
    assert_eq!(f.count(OpKind::CreateMessage), 1);
    assert_eq!(
        f.last(OpKind::CreateMessage).body,
        Some(
            json!({"sessionId": 42, "role": "human", "content": "Question",
                    "timestamp": 1_700_000_000, "firstHumanMessage": true})
        )
    );
    f.deliver(
        OpKind::CreateMessage,
        ocs(message(1, 42, "human", "Question")),
        200,
    );
    assert_eq!(f.c.messages.len(), 1);
    assert_eq!(f.count(OpKind::Generate), 1);
    assert_eq!(
        f.last(OpKind::Generate).path,
        "ocs/v2.php/apps/assistant/chat/generate?sessionId=42"
    );
    f.deliver(OpKind::Generate, ocs(json!({"taskId": 99})), 200);
    assert!(f.c.request_in_progress && f.c.thinking);
    // the 4 s timer: check_generation
    f.c.tick(Instant::now() + Duration::from_secs(5));
    assert_eq!(
        f.last(OpKind::CheckGeneration).path,
        "ocs/v2.php/apps/assistant/chat/check_generation?taskId=99&sessionId=42"
    );
    f.deliver(
        OpKind::CheckGeneration,
        ocs(message(2, 42, "assistant", "Answer")),
        200,
    );
    assert_eq!(f.c.messages.len(), 2);
    assert_eq!(f.c.messages[1].text, "Answer");
    assert!(!f.c.request_in_progress && !f.c.thinking);
    assert!(f.c.error.is_empty());
    assert!(f.c.next_deadline().is_none());
}

#[test]
fn non_chat_task_workflow_schedules_and_loads_result() {
    let mut f = Fixture::new();
    let ty = "core:text2text:text_generation";
    f.c.select_task_type(ty);
    assert_eq!(f.count(OpKind::Tasks), 1);
    assert_eq!(
        f.last(OpKind::Tasks).path,
        "ocs/v2.php/taskprocessing/tasks?taskType=core%3Atext2text%3Atext_generation"
    );
    f.deliver(OpKind::Tasks, ocs(json!({"tasks": []})), 100);
    f.c.submit_question(" Summarize this ");
    assert_eq!(f.count(OpKind::Schedule), 1);
    let schedule = f.last(OpKind::Schedule);
    assert_eq!(schedule.method, "POST");
    assert_eq!(
        schedule.body,
        Some(
            json!({"input": {"input": "Summarize this"}, "type": ty, "appId": "assistant", "customId": ""})
        )
    );
    f.deliver(OpKind::Schedule, ocs(json!({"task": {"id": 7}})), 100);
    assert_eq!(f.c.response, "Assistant task scheduled.");
    assert_eq!(f.count(OpKind::Tasks), 2);
    let done = json!({"id": 7, "type": ty, "appId": "assistant", "input": {"input": "Summarize this"},
        "output": {"output": "Done"}, "status": "STATUS_SUCCESSFUL"});
    f.deliver(OpKind::Tasks, ocs(json!({"tasks": [done]})), 100);
    assert_eq!(f.c.tasks.len(), 1);
    assert_eq!(f.c.tasks[0].output, "Done");
    assert!(!f.c.request_in_progress);
    assert!(f.c.error.is_empty());
    // retry and delete
    f.c.retry_task(7);
    assert_eq!(f.count(OpKind::Schedule), 2);
    f.c.delete_task(7);
    assert_eq!(
        f.last(OpKind::Delete).path,
        "ocs/v2.php/taskprocessing/task/7"
    );
    f.deliver(OpKind::Delete, Value::Null, 100);
    assert_eq!(f.count(OpKind::Tasks), 3, "the list is reloaded");
}

#[test]
fn running_task_is_polled_until_done() {
    let mut f = Fixture::new();
    let ty = "core:text2text:summary";
    f.c.select_task_type(ty);
    f.deliver(OpKind::Tasks, ocs(json!({"tasks": []})), 100);
    f.c.submit_question("x");
    f.deliver(OpKind::Schedule, ocs(json!({"task": {"id": 7}})), 100);
    let running = json!({"id": 7, "type": ty, "status": "STATUS_RUNNING"});
    f.deliver(OpKind::Tasks, ocs(json!({"tasks": [running]})), 100);
    assert!(f.c.request_in_progress);
    let at = f.c.next_deadline().unwrap();
    f.c.tick(at);
    assert_eq!(f.count(OpKind::Tasks), 3);
}

#[test]
fn clear_rejects_late_message_reply() {
    let mut f = Fixture::new();
    f.c.select_chat_conversation(41);
    let cleared = f.last(OpKind::ChatMessages).generation;
    f.c.clear();
    f.deliver_at(
        OpKind::ChatMessages,
        cleared,
        human_messages(41, false),
        200,
    );
    assert!(f.c.messages.is_empty());
    assert_eq!(f.count(OpKind::CheckSession), 0);
    assert_eq!(f.c.selected_conversation_id(), -1);
}

#[test]
fn newer_conversation_rejects_superseded_reply() {
    let mut f = Fixture::new();
    f.c.select_chat_conversation(41);
    let superseded = f.last(OpKind::ChatMessages).generation;
    f.c.select_chat_conversation(42);
    let current = f.last(OpKind::ChatMessages).generation;
    f.deliver_at(
        OpKind::ChatMessages,
        superseded,
        human_messages(41, false),
        200,
    );
    assert!(f.c.messages.is_empty());
    assert_eq!(f.count(OpKind::CheckSession), 0);
    f.deliver_at(
        OpKind::ChatMessages,
        current,
        human_messages(42, false),
        200,
    );
    assert_eq!(f.c.messages.len(), 1);
    let check = f.last(OpKind::CheckSession);
    assert_eq!(
        check.path,
        "ocs/v2.php/apps/assistant/chat/check_session?sessionId=42"
    );
    assert_eq!(check.generation, current);
}

/// Up to `messageTaskId` (a session check with a running generation).
fn generating() -> Fixture {
    let mut f = Fixture::new();
    f.c.select_chat_conversation(42);
    f.deliver(OpKind::ChatMessages, human_messages(42, false), 200);
    f.deliver(OpKind::CheckSession, json!({"messageTaskId": 99}), 200);
    f
}

#[test]
fn chat_generation_polling_stops_at_limit() {
    let mut f = generating();
    for _ in 0..31 {
        f.c.poll_chat_generation();
        f.pump();
        if let Some(op) = f
            .sent
            .last()
            .filter(|o| o.kind == OpKind::CheckGeneration)
            .cloned()
        {
            f.c.on_reply(op.kind, op.generation, &Value::Null, 417);
        }
    }
    assert_eq!(f.count(OpKind::CheckGeneration), 30);
    assert!(!f.c.request_in_progress && !f.c.thinking);
    assert!(f.c.show_retry_response_generation);
    assert!(!f.c.error.is_empty());
    f.c.retry_response_generation();
    assert_eq!(f.count(OpKind::Generate), 1);
}

#[test]
fn pending_chat_generation_keeps_request_active() {
    let mut f = generating();
    f.c.poll_chat_generation();
    f.deliver(OpKind::CheckGeneration, Value::Null, 417);
    assert!(f.c.request_in_progress && f.c.thinking);
    assert!(f.c.error.is_empty());
}

#[test]
fn unexpected_chat_generation_status_fails_request() {
    let mut f = generating();
    f.c.poll_chat_generation();
    f.deliver(OpKind::CheckGeneration, Value::Null, 418);
    assert!(!f.c.request_in_progress && !f.c.thinking);
    assert_eq!(f.c.error, "Assistant request failed (418).");
}

#[test]
fn successful_generation_requires_assistant_message() {
    for response in [
        ocs(json!({})),
        ocs(message(2, 42, "human", "Not an assistant response")),
        ocs(json!({"id": 2, "role": "assistant"})),
    ] {
        let mut f = generating();
        f.c.poll_chat_generation();
        f.deliver(OpKind::CheckGeneration, response.clone(), 200);
        assert_eq!(f.c.messages.len(), 1, "{response}");
        assert!(!f.c.request_in_progress && !f.c.thinking);
        assert!(f.c.show_retry_response_generation);
        assert!(!f.c.error.is_empty());
    }
}

#[test]
fn not_enabled_and_busy() {
    let mut f = Fixture::new();
    f.c.enabled = false;
    f.c.load_data();
    assert_eq!(f.c.error, "Assistant is not available for this account.");
    assert_eq!(f.count(OpKind::TaskTypes), 0);
    f.c.enabled = true;
    f.c.submit_question("one");
    f.c.submit_question("two");
    assert_eq!(f.c.error, "Assistant is already processing a request.");
    assert_eq!(
        answer_status(&json!({"ocs_status": 100, "http_status": 200})),
        100
    );
    assert_eq!(
        answer_status(&json!({"ocs_status": 0, "http_status": 417})),
        417
    );
}
