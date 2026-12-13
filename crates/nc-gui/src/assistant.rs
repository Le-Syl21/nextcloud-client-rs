// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The Assistant window's models (`src/gui/assistant/`, v35.0.5), without
//! I/O: `AssistantController` with its task-type, task, conversation and
//! message models, `AssistantUtils`, and the requests of
//! `AssistantClient` and `OcsAssistantConnector` as [`Op`]s.
//!
//! The caller sends the queued ops ([`Controller::take_ops`]) as `ocs`
//! requests and gives the answers back ([`Controller::on_reply`]); the two
//! poll timers (tasks every 2 s, a chat answer every 4 s) run in
//! [`Controller::tick`]. Each user action starts a new request
//! generation (`beginRequest`): the answers of an older one are dropped.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use rust_i18n::t;
use serde_json::{Value, json};

/// The chat task type (`core:text2text:chat`).
pub const CHAT_TASK_TYPE: &str = "core:text2text:chat";

const TASK_BASE: &str = "ocs/v2.php/taskprocessing";
const CHAT_BASE: &str = "ocs/v2.php/apps/assistant/chat";
const TASK_POLL: Duration = Duration::from_secs(2);
const CHAT_POLL: Duration = Duration::from_secs(4);
const MAX_TASK_POLLS: u32 = 60;
const MAX_CHAT_POLLS: u32 = 30;
const CHAT_PENDING: i64 = 417;

/// `OcsAssistantConnector::scheduleTask`'s system prompt of a chat task.
const SYSTEM_PROMPT: &str = "This is a conversation in a specific language between the user and you, Nextcloud Assistant. \
You are a kind, polite and helpful AI that helps the user to the best of its abilities. \
If you do not understand something, you will ask for clarification. Detect the language \
that the user is using. Make sure to use the same language in your response. Do not mention \
the language explicitly.";

// --- AssistantUtils -------------------------------------------------------

/// `jsonInteger`: a number, or a string holding one.
pub fn json_integer(v: &Value, fallback: i64) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(fallback),
        Value::String(s) => s.parse().unwrap_or(fallback),
        _ => fallback,
    }
}

/// `statusString`.
pub fn status_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n
            .as_f64()
            .map(|f| (f as i64).to_string())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// `textFromValue`: a string, or the first text under `input`, `output`,
/// `text`, `answer` or `content`.
pub fn text_from_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => {
            for key in ["input", "output", "text", "answer", "content"] {
                match o.get(key) {
                    Some(Value::String(s)) => return s.clone(),
                    Some(nested @ Value::Object(_)) => {
                        let text = text_from_value(nested);
                        if !text.is_empty() {
                            return text;
                        }
                    }
                    _ => {}
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

/// `dateText` (local time, short).
pub fn date_text(timestamp: i64) -> String {
    if timestamp <= 0 {
        return String::new();
    }
    jiff::Timestamp::from_second(timestamp)
        .map(|t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// `taskStillRunning`.
pub fn task_still_running(status: &Value) -> bool {
    !matches!(
        status_string(status).as_str(),
        "3" | "4" | "STATUS_FAILED" | "STATUS_SUCCESSFUL"
    )
}

// --- the models -----------------------------------------------------------

/// `AssistantTaskTypeModel`'s item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskType {
    pub id: String,
    pub name: String,
    pub description: String,
    pub is_chat: bool,
}

/// `AssistantTaskTypeModel::replaceFromResponse`: the chat type, the
/// translations and the single text → text types; chat first, then by
/// name.
pub fn task_types_from(v: &Value) -> Vec<TaskType> {
    let Some(types) = v["ocs"]["data"]["types"].as_object() else {
        return Vec::new();
    };
    let single_text = |input: &Value, output: &Value| {
        let one = |shape: &Value| {
            shape
                .as_object()
                .filter(|o| o.len() == 1)
                .and_then(|o| o.values().next())
                .and_then(|f| f["type"].as_str())
                == Some("Text")
        };
        one(input) && one(output)
    };
    let mut items: Vec<TaskType> = types
        .iter()
        .filter_map(|(id, t)| {
            let is_chat = id == CHAT_TASK_TYPE;
            let translate = id.to_lowercase().contains("translate");
            if !is_chat && !translate && !single_text(&t["inputShape"], &t["outputShape"]) {
                log::warn!(target: "nextcloud.gui.assistant.tasktypes", "Ignoring unsupported Assistant task type: {id}");
                return None;
            }
            let mut name = t["name"].as_str().unwrap_or_default().to_owned();
            if name.is_empty() {
                name = if is_chat {
                    t!("assistant_chat").into_owned()
                } else {
                    id.clone()
                };
            }
            Some(TaskType {
                id: id.clone(),
                name,
                description: t["description"].as_str().unwrap_or_default().to_owned(),
                is_chat,
            })
        })
        .collect();
    items.sort_by(|a, b| {
        b.is_chat
            .cmp(&a.is_chat)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    items
}

/// `AssistantTaskModel`'s item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub id: i64,
    pub task_type: String,
    pub app_id: String,
    pub input: String,
    pub output: String,
    pub status: String,
    pub status_text: String,
    pub date_text: String,
    pub running: bool,
}

/// `AssistantTaskModel::replaceFromResponse`: the Assistant's tasks of
/// `task_type` (`tasks`, or a single `task`).
pub fn tasks_from(v: &Value, task_type: &str) -> Vec<Task> {
    let data = &v["ocs"]["data"];
    let list: Vec<Value> = match (&data["tasks"], &data["task"]) {
        (Value::Array(a), _) => a.clone(),
        (_, t @ Value::Object(_)) => vec![t.clone()],
        _ => Vec::new(),
    };
    list.iter()
        .filter_map(|task| {
            let app_id = task["appId"].as_str().unwrap_or_default().to_owned();
            if !app_id.is_empty() && app_id != "assistant" {
                return None;
            }
            let ty = task["type"].as_str().unwrap_or_default();
            if ty != task_type {
                return None;
            }
            let status = status_string(&task["status"]);
            let status_text = match status.as_str() {
                "1" | "STATUS_SCHEDULED" => t!("assistant_status_scheduled"),
                "2" | "STATUS_RUNNING" => t!("assistant_status_running"),
                "3" | "STATUS_SUCCESSFUL" => t!("assistant_status_completed"),
                "4" | "STATUS_FAILED" => t!("assistant_status_failed"),
                _ => t!("assistant_status_unknown"),
            }
            .into_owned();
            let timestamp = json_integer(
                &task["lastUpdated"],
                json_integer(
                    &task["completionExpectedAt"],
                    json_integer(&task["scheduledAt"], 0),
                ),
            );
            Some(Task {
                id: json_integer(&task["id"], 0),
                task_type: ty.to_owned(),
                app_id,
                input: text_from_value(&task["input"]),
                output: text_from_value(&task["output"]),
                running: task_still_running(&task["status"]),
                status,
                status_text,
                date_text: date_text(timestamp),
            })
        })
        .collect()
}

/// `AssistantConversationModel`'s item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversation {
    pub id: i64,
    pub title: String,
    pub timestamp: i64,
    pub selected: bool,
}

fn conversation_from(c: &Value, selected: i64) -> Conversation {
    let id = json_integer(&c["id"], 0);
    let timestamp = json_integer(&c["timestamp"], 0);
    let mut title = c["title"].as_str().unwrap_or_default().to_owned();
    if title.is_empty() {
        title = date_text(timestamp);
    }
    Conversation {
        id,
        title,
        timestamp,
        selected: id == selected,
    }
}

/// `AssistantMessageModel`'s item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: i64,
    pub session_id: i64,
    /// `user` (the server's `human`) or `assistant`.
    pub role: String,
    pub text: String,
    pub timestamp: i64,
    pub date_text: String,
}

/// `AssistantMessageModel::itemFromJson`.
pub fn message_from(m: &Value) -> Message {
    let timestamp = json_integer(&m["timestamp"], 0);
    let mut role = m["role"].as_str().unwrap_or_default().to_owned();
    if role == "human" {
        role = "user".to_owned();
    }
    Message {
        id: json_integer(&m["id"], 0),
        session_id: json_integer(&m["session_id"], json_integer(&m["sessionId"], 0)),
        role,
        text: m["content"].as_str().unwrap_or_default().to_owned(),
        timestamp,
        date_text: date_text(timestamp),
    }
}

// --- the requests ---------------------------------------------------------

/// What a request is (one running per kind, as the client's jobs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpKind {
    TaskTypes,
    Tasks,
    Schedule,
    Delete,
    ChatConversations,
    ChatMessages,
    CreateConversation,
    CreateMessage,
    Generate,
    CheckGeneration,
    CheckSession,
}

/// A request to send as `ocs`.
#[derive(Clone, Debug, PartialEq)]
pub struct Op {
    pub kind: OpKind,
    pub generation: u64,
    pub method: &'static str,
    pub path: String,
    pub body: Option<Value>,
}

fn query(v: &str) -> String {
    url::form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

/// `chatDataFromResponse`: the `ocs.data` of a wrapped answer, else the
/// answer itself.
fn chat_data(v: &Value) -> Value {
    match &v["ocs"]["data"] {
        d @ (Value::Array(_) | Value::Object(_)) => d.clone(),
        _ => v.clone(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatReply {
    Success,
    Pending,
    Failure,
}

/// `statusSuccess`.
fn status_success(status: i64) -> bool {
    status == 100 || (200..300).contains(&status)
}

/// `chatReplyStatus`.
fn chat_reply(json: &Value, status: i64) -> ChatReply {
    if status == CHAT_PENDING {
        ChatReply::Pending
    } else if status_success(status) || (status == 0 && !json.is_null()) {
        ChatReply::Success
    } else {
        ChatReply::Failure
    }
}

// --- AssistantController --------------------------------------------------

/// `AssistantController`.
#[derive(Debug)]
pub struct Controller {
    /// `ncAssistantEnabled()` of the account.
    pub enabled: bool,
    pub task_types: Vec<TaskType>,
    pub tasks: Vec<Task>,
    pub conversations: Vec<Conversation>,
    pub messages: Vec<Message>,
    pub question: String,
    pub response: String,
    pub error: String,
    pub request_in_progress: bool,
    pub thinking: bool,
    pub show_retry_response_generation: bool,
    task_type: String,
    task_type_name: String,
    task_type_description: String,
    selected_conversation: i64,
    selected_conversation_title: String,
    generation: u64,
    task_id: i64,
    chat_message_task_id: i64,
    pending_question: String,
    pending_chat_message: String,
    task_polls: u32,
    chat_polls: u32,
    task_timer: Option<Instant>,
    chat_timer: Option<Instant>,
    ops: Vec<Op>,
    running: BTreeSet<String>,
    /// `QDateTime::currentSecsSinceEpoch` (tests set it).
    pub now_secs: fn() -> i64,
}

fn now_secs() -> i64 {
    jiff::Timestamp::now().as_second()
}

impl Controller {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            task_types: Vec::new(),
            tasks: Vec::new(),
            conversations: Vec::new(),
            messages: Vec::new(),
            question: String::new(),
            response: String::new(),
            error: String::new(),
            request_in_progress: false,
            thinking: false,
            show_retry_response_generation: false,
            task_type: CHAT_TASK_TYPE.to_owned(),
            task_type_name: String::new(),
            task_type_description: String::new(),
            selected_conversation: -1,
            selected_conversation_title: String::new(),
            generation: 0,
            task_id: -1,
            chat_message_task_id: -1,
            pending_question: String::new(),
            pending_chat_message: String::new(),
            task_polls: 0,
            chat_polls: 0,
            task_timer: None,
            chat_timer: None,
            ops: Vec::new(),
            running: BTreeSet::new(),
            now_secs,
        }
    }

    pub fn selected_task_type_id(&self) -> &str {
        &self.task_type
    }

    pub fn selected_task_type_name(&self) -> &str {
        &self.task_type_name
    }

    pub fn selected_task_type_description(&self) -> &str {
        &self.task_type_description
    }

    pub fn selected_task_type_is_chat(&self) -> bool {
        self.task_type == CHAT_TASK_TYPE
    }

    pub fn selected_conversation_id(&self) -> i64 {
        self.selected_conversation
    }

    pub fn selected_conversation_title(&self) -> &str {
        &self.selected_conversation_title
    }

    /// The requests to send.
    pub fn take_ops(&mut self) -> Vec<Op> {
        std::mem::take(&mut self.ops)
    }

    /// The current request generation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// When [`Self::tick`] has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        match (self.task_timer, self.chat_timer) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    // `AssistantClient`: one job per kind at a time.
    fn send(
        &mut self,
        kind: OpKind,
        generation: u64,
        method: &'static str,
        path: String,
        body: Option<Value>,
    ) {
        let key = format!("{kind:?}");
        if !self.running.insert(key) {
            log::debug!(target: "nextcloud.gui.assistant", "{kind:?} job already running.");
            return;
        }
        self.ops.push(Op {
            kind,
            generation,
            method,
            path,
            body,
        });
    }

    fn fetch_task_types(&mut self, g: u64) {
        self.send(
            OpKind::TaskTypes,
            g,
            "GET",
            format!("{TASK_BASE}/tasktypes"),
            None,
        );
    }

    fn fetch_tasks(&mut self, g: u64) {
        let path = format!("{TASK_BASE}/tasks?taskType={}", query(&self.task_type));
        self.send(OpKind::Tasks, g, "GET", path, None);
    }

    fn schedule_task(&mut self, input: &str, g: u64) {
        let mut inner = json!({ "input": input });
        if self.task_type == CHAT_TASK_TYPE {
            inner["system_prompt"] = SYSTEM_PROMPT.into();
            let first = json!({"role": "human", "content": input}).to_string();
            inner["history"] = json!([first]);
        }
        let body = json!({
            "input": inner,
            "type": self.task_type,
            "appId": "assistant",
            "customId": "",
        });
        self.send(
            OpKind::Schedule,
            g,
            "POST",
            format!("{TASK_BASE}/schedule"),
            Some(body),
        );
    }

    /// `cancelRequests`: the running jobs are forgotten.
    fn cancel_requests(&mut self) {
        self.running.clear();
        self.ops.clear();
    }

    /// `beginRequest`.
    fn begin_request(&mut self) -> u64 {
        self.generation += 1;
        self.cancel_requests();
        self.task_timer = None;
        self.chat_timer = None;
        self.task_id = -1;
        self.chat_message_task_id = -1;
        self.task_polls = 0;
        self.chat_polls = 0;
        self.pending_question.clear();
        self.pending_chat_message.clear();
        self.thinking = false;
        self.show_retry_response_generation = false;
        self.generation
    }

    fn not_available(&mut self) -> bool {
        if !self.enabled {
            self.error = t!("assistant_not_available").into_owned();
            return true;
        }
        false
    }

    /// `loadData`.
    pub fn load_data(&mut self) {
        if self.not_available() {
            return;
        }
        self.error.clear();
        self.request_in_progress = true;
        let g = self.begin_request();
        self.fetch_task_types(g);
    }

    /// `selectTaskType`.
    pub fn select_task_type(&mut self, id: &str) {
        let g = self.begin_request();
        if self.task_type == id {
            if self.selected_task_type_is_chat() {
                self.load_chat_conversations(g);
            } else {
                self.refresh_tasks_in(g);
            }
            return;
        }
        self.task_type = id.to_owned();
        self.update_selected_type_metadata();
        self.response.clear();
        self.error.clear();
        if self.selected_task_type_is_chat() {
            self.tasks.clear();
            self.load_chat_conversations(g);
            return;
        }
        self.messages.clear();
        self.refresh_tasks_in(g);
    }

    /// `refreshTasks()`.
    pub fn refresh_tasks(&mut self) {
        let g = self.begin_request();
        self.refresh_tasks_in(g);
    }

    /// `deleteTask`.
    pub fn delete_task(&mut self, task_id: i64) {
        if task_id <= 0 {
            return;
        }
        self.request_in_progress = true;
        let g = self.begin_request();
        self.send(
            OpKind::Delete,
            g,
            "DELETE",
            format!("{TASK_BASE}/task/{task_id}"),
            None,
        );
    }

    /// `retryTask`.
    pub fn retry_task(&mut self, task_id: i64) {
        let input = self
            .tasks
            .iter()
            .find(|t| t.id == task_id)
            .map(|t| t.input.clone())
            .unwrap_or_default();
        if !input.trim().is_empty() {
            let g = self.begin_request();
            self.schedule_selected_task(&input, g);
        }
    }

    fn select_in_list(&mut self, id: i64) {
        for c in &mut self.conversations {
            c.selected = c.id == id;
        }
    }

    fn title_of(&self, id: i64) -> String {
        self.conversations
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.title.clone())
            .unwrap_or_default()
    }

    /// `selectChatConversation`.
    pub fn select_chat_conversation(&mut self, id: i64) {
        let g = self.begin_request();
        self.error.clear();
        self.selected_conversation = id;
        self.select_in_list(id);
        self.selected_conversation_title = self.title_of(id);
        self.messages.clear();
        self.show_retry_response_generation = false;
        self.thinking = false;
        if id > 0 {
            self.load_chat_messages(id, g);
        }
    }

    /// `startNewChat`.
    pub fn start_new_chat(&mut self) {
        self.begin_request();
        self.selected_conversation = -1;
        self.selected_conversation_title.clear();
        self.select_in_list(-1);
        self.messages.clear();
        self.response.clear();
        self.error.clear();
        self.request_in_progress = false;
    }

    /// `retryResponseGeneration`.
    pub fn retry_response_generation(&mut self) {
        if self.selected_conversation > 0 {
            let g = self.begin_request();
            self.start_chat_generation(self.selected_conversation, g);
        }
    }

    /// `submitQuestion`.
    pub fn submit_question(&mut self, question: &str) {
        let q = question.trim();
        if q.is_empty() || self.not_available() {
            return;
        }
        if self.request_in_progress {
            self.error = t!("assistant_busy").into_owned();
            return;
        }
        self.question = q.to_owned();
        self.error.clear();
        self.response.clear();
        let g = self.begin_request();
        if self.task_type.is_empty() {
            self.pending_question = q.to_owned();
            self.request_in_progress = true;
            self.fetch_task_types(g);
            return;
        }
        if self.selected_task_type_is_chat() {
            self.submit_chat_message(q, g);
        } else {
            self.schedule_selected_task(q, g);
        }
    }

    /// `clear`.
    pub fn clear(&mut self) {
        self.begin_request();
        self.selected_conversation = -1;
        self.selected_conversation_title.clear();
        self.select_in_list(-1);
        self.question.clear();
        self.response.clear();
        self.error.clear();
        self.messages.clear();
        self.request_in_progress = false;
    }

    fn refresh_tasks_in(&mut self, g: u64) {
        if self.task_type.is_empty() || self.selected_task_type_is_chat() {
            return;
        }
        self.request_in_progress = true;
        self.fetch_tasks(g);
    }

    /// The poll timers (`pollTasks`, `pollChatGeneration`).
    pub fn tick(&mut self, now: Instant) {
        if self.task_timer.is_some_and(|t| now >= t) {
            self.task_timer = Some(now + TASK_POLL);
            self.poll_tasks();
        }
        if self.chat_timer.is_some_and(|t| now >= t) {
            self.chat_timer = Some(now + CHAT_POLL);
            self.poll_chat_generation();
        }
    }

    /// `pollTasks`.
    pub fn poll_tasks(&mut self) {
        if self.task_type.is_empty() {
            self.task_timer = None;
            return;
        }
        if self.task_polls >= MAX_TASK_POLLS {
            self.begin_request();
            self.request_in_progress = false;
            if self.response.is_empty() {
                self.response = t!("assistant_no_response").into_owned();
            }
            return;
        }
        self.task_polls += 1;
        self.fetch_tasks(self.generation);
    }

    /// `pollChatGeneration`.
    pub fn poll_chat_generation(&mut self) {
        if self.chat_message_task_id <= 0 || self.selected_conversation <= 0 {
            self.chat_timer = None;
            return;
        }
        if self.chat_polls >= MAX_CHAT_POLLS {
            self.begin_request();
            self.request_in_progress = false;
            self.show_retry_response_generation = self.last_message_is_human();
            self.error = t!("assistant_no_response").into_owned();
            return;
        }
        self.chat_polls += 1;
        let path = format!(
            "{CHAT_BASE}/check_generation?taskId={}&sessionId={}",
            self.chat_message_task_id, self.selected_conversation
        );
        self.send(OpKind::CheckGeneration, self.generation, "GET", path, None);
    }

    fn last_message_is_human(&self) -> bool {
        self.messages.last().is_some_and(|m| m.role == "user")
    }

    /// An answer: `json` is the server's body (`{"ocs": …}` or a bare
    /// value), `status` the OCS or HTTP status code (`JsonApiJob`).
    pub fn on_reply(&mut self, kind: OpKind, generation: u64, json: &Value, status: i64) {
        if generation == self.generation {
            self.running.remove(&format!("{kind:?}"));
        }
        if generation != self.generation {
            return;
        }
        let g = generation;
        match kind {
            OpKind::TaskTypes => self.task_types_fetched(g, json, status),
            OpKind::Tasks => self.tasks_fetched(json, status),
            OpKind::Schedule => self.task_scheduled(g, json, status),
            OpKind::Delete => {
                if !status_success(status) {
                    return self.request_failed("deleteTask", status);
                }
                self.refresh_tasks_in(g);
            }
            OpKind::ChatConversations => self.chat_conversations_fetched(json, status),
            OpKind::ChatMessages => self.chat_messages_fetched(g, json, status),
            OpKind::CreateConversation => self.chat_conversation_created(g, json, status),
            OpKind::CreateMessage => self.chat_message_created(g, json, status),
            OpKind::Generate => self.chat_generation_started(json, status),
            OpKind::CheckGeneration => self.chat_generation_checked(json, status),
            OpKind::CheckSession => self.chat_session_checked(json, status),
        }
    }

    fn task_types_fetched(&mut self, g: u64, json: &Value, status: i64) {
        if !status_success(status) {
            return self.request_failed("taskTypes", status);
        }
        self.task_types = task_types_from(json);
        if self.task_types.is_empty() {
            self.task_type.clear();
            self.update_selected_type_metadata();
            self.tasks.clear();
            self.conversations.clear();
            self.messages.clear();
            self.selected_conversation = -1;
            self.selected_conversation_title.clear();
            self.error = t!("assistant_no_types").into_owned();
            self.request_in_progress = false;
            return;
        }
        if !self.task_types.iter().any(|t| t.id == self.task_type) {
            self.task_type = self.task_types[0].id.clone();
        }
        self.update_selected_type_metadata();
        if !self.pending_question.is_empty() {
            let q = std::mem::take(&mut self.pending_question);
            if self.selected_task_type_is_chat() {
                self.submit_chat_message(&q, g);
            } else {
                self.schedule_selected_task(&q, g);
            }
            return;
        }
        if self.selected_task_type_is_chat() {
            self.load_chat_conversations(g);
        } else {
            self.refresh_tasks_in(g);
        }
    }

    fn tasks_fetched(&mut self, json: &Value, status: i64) {
        if !status_success(status) {
            return self.request_failed("tasks", status);
        }
        self.tasks = tasks_from(json, &self.task_type);
        if self.task_id > 0 {
            let state = self
                .tasks
                .iter()
                .find(|t| t.id == self.task_id)
                .map(|t| t.running);
            let keep_polling = state.unwrap_or(true);
            if state == Some(false) {
                self.task_id = -1;
            }
            if keep_polling {
                if self.task_timer.is_none() {
                    self.task_polls = 0;
                    self.task_timer = Some(Instant::now() + TASK_POLL);
                }
                return;
            }
        }
        self.task_timer = None;
        self.response.clear();
        self.request_in_progress = false;
    }

    fn task_scheduled(&mut self, g: u64, json: &Value, status: i64) {
        if !status_success(status) {
            return self.request_failed("schedule", status);
        }
        self.task_id = json_integer(&json["ocs"]["data"]["task"]["id"], 0);
        if self.task_id <= 0 {
            return self.request_failed("schedule", status);
        }
        self.response = t!("assistant_scheduled").into_owned();
        self.task_polls = 0;
        self.fetch_tasks(g);
    }

    fn chat_conversations_fetched(&mut self, json: &Value, status: i64) {
        let r = chat_data(json);
        if chat_reply(&r, status) != ChatReply::Success {
            return self.request_failed("chatConversations", status);
        }
        let selected = self.selected_conversation;
        self.conversations = r
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| conversation_from(c, selected))
            .collect();
        if selected > 0 && !self.conversations.iter().any(|c| c.id == selected) {
            self.selected_conversation = -1;
            self.selected_conversation_title.clear();
            self.messages.clear();
            self.show_retry_response_generation = false;
        }
        self.request_in_progress = false;
    }

    fn chat_messages_fetched(&mut self, g: u64, json: &Value, status: i64) {
        let r = chat_data(json);
        if chat_reply(&r, status) != ChatReply::Success {
            return self.request_failed("chatMessages", status);
        }
        self.messages = r
            .as_array()
            .into_iter()
            .flatten()
            .map(message_from)
            .collect();
        if self.selected_conversation > 0 {
            let path = format!(
                "{CHAT_BASE}/check_session?sessionId={}",
                self.selected_conversation
            );
            self.send(OpKind::CheckSession, g, "GET", path, None);
            return;
        }
        self.request_in_progress = false;
    }

    fn chat_conversation_created(&mut self, g: u64, json: &Value, status: i64) {
        let r = chat_data(json);
        if chat_reply(&r, status) != ChatReply::Success {
            return self.request_failed("createChatConversation", status);
        }
        let session = &r["session"];
        let id = json_integer(&session["id"], 0);
        if id <= 0 {
            return self.request_failed("createChatConversation", status);
        }
        self.selected_conversation = id;
        self.conversations.insert(0, conversation_from(session, id));
        self.selected_conversation_title = self.title_of(id);
        let pending = std::mem::take(&mut self.pending_chat_message);
        if pending.is_empty() {
            self.request_in_progress = false;
        } else {
            self.submit_chat_message(&pending, g);
        }
    }

    fn chat_message_created(&mut self, g: u64, json: &Value, status: i64) {
        let r = chat_data(json);
        if chat_reply(&r, status) != ChatReply::Success {
            return self.request_failed("createChatMessage", status);
        }
        self.messages.push(message_from(&r));
        self.start_chat_generation(self.selected_conversation, g);
    }

    fn chat_generation_started(&mut self, json: &Value, status: i64) {
        let r = chat_data(json);
        if chat_reply(&r, status) != ChatReply::Success {
            return self.request_failed("generateChatSession", status);
        }
        self.chat_message_task_id = json_integer(&r["taskId"], 0);
        if self.chat_message_task_id <= 0 {
            return self.request_failed("generateChatSession", status);
        }
        self.thinking = true;
        self.chat_polls = 0;
        if self.chat_timer.is_none() {
            self.chat_timer = Some(Instant::now() + CHAT_POLL);
        }
    }

    fn chat_generation_checked(&mut self, json: &Value, status: i64) {
        let r = chat_data(json);
        match chat_reply(&r, status) {
            ChatReply::Failure => return self.request_failed("checkChatGeneration", status),
            ChatReply::Pending => return,
            ChatReply::Success => {}
        }
        if r["role"] != "assistant" || !r["content"].is_string() {
            self.request_failed("checkChatGenerationResponse", status);
            self.show_retry_response_generation = self.last_message_is_human();
            return;
        }
        self.messages.push(message_from(&r));
        self.chat_message_task_id = -1;
        self.chat_timer = None;
        self.thinking = false;
        self.request_in_progress = false;
    }

    fn chat_session_checked(&mut self, json: &Value, status: i64) {
        let r = chat_data(json);
        if chat_reply(&r, status) != ChatReply::Success {
            return self.request_failed("checkChatSession", status);
        }
        let title = r["sessionTitle"].as_str().unwrap_or_default();
        if !title.is_empty() && self.selected_conversation_title != title {
            self.selected_conversation_title = title.to_owned();
            let id = self.selected_conversation;
            if let Some(c) = self.conversations.iter_mut().find(|c| c.id == id) {
                c.title = title.to_owned();
            }
        }
        self.chat_message_task_id =
            json_integer(&r["messageTaskId"], json_integer(&r["taskId"], 0));
        if self.chat_message_task_id > 0 {
            self.thinking = true;
            self.request_in_progress = true;
            self.chat_polls = 0;
            if self.chat_timer.is_none() {
                self.chat_timer = Some(Instant::now() + CHAT_POLL);
            }
            return;
        }
        self.show_retry_response_generation = self.last_message_is_human();
        self.request_in_progress = false;
    }

    fn submit_chat_message(&mut self, message: &str, g: u64) {
        self.show_retry_response_generation = false;
        self.request_in_progress = true;
        let now = (self.now_secs)();
        if self.selected_conversation <= 0 {
            self.pending_chat_message = message.to_owned();
            let mut body = json!({ "timestamp": now });
            if !message.is_empty() {
                body["title"] = message.into();
            }
            self.send(
                OpKind::CreateConversation,
                g,
                "PUT",
                format!("{CHAT_BASE}/new_session"),
                Some(body),
            );
            return;
        }
        let body = json!({
            "sessionId": self.selected_conversation,
            "role": "human",
            "content": message,
            "timestamp": now,
            "firstHumanMessage": self.messages.is_empty(),
        });
        self.send(
            OpKind::CreateMessage,
            g,
            "PUT",
            format!("{CHAT_BASE}/new_message"),
            Some(body),
        );
    }

    fn schedule_selected_task(&mut self, input: &str, g: u64) {
        let input = input.trim();
        if input.is_empty() || self.task_type.is_empty() {
            return;
        }
        self.question = input.to_owned();
        self.response = t!("assistant_scheduling").into_owned();
        self.error.clear();
        self.request_in_progress = true;
        self.schedule_task(input, g);
    }

    fn update_selected_type_metadata(&mut self) {
        let t = self.task_types.iter().find(|t| t.id == self.task_type);
        self.task_type_name = t.map(|t| t.name.clone()).unwrap_or_default();
        self.task_type_description = t.map(|t| t.description.clone()).unwrap_or_default();
    }

    fn load_chat_conversations(&mut self, g: u64) {
        self.request_in_progress = true;
        self.send(
            OpKind::ChatConversations,
            g,
            "GET",
            format!("{CHAT_BASE}/sessions"),
            None,
        );
    }

    fn load_chat_messages(&mut self, id: i64, g: u64) {
        self.request_in_progress = true;
        self.send(
            OpKind::ChatMessages,
            g,
            "GET",
            format!("{CHAT_BASE}/messages?sessionId={id}"),
            None,
        );
    }

    fn start_chat_generation(&mut self, id: i64, g: u64) {
        self.error.clear();
        self.request_in_progress = true;
        self.thinking = true;
        self.show_retry_response_generation = false;
        self.send(
            OpKind::Generate,
            g,
            "GET",
            format!("{CHAT_BASE}/generate?sessionId={id}"),
            None,
        );
    }

    /// `requestFailed`.
    fn request_failed(&mut self, context: &str, status: i64) {
        self.begin_request();
        self.request_in_progress = false;
        self.error = t!("assistant_failed", status = status).into_owned();
        log::warn!(target: "nextcloud.gui.assistant", "Assistant request error: {context} {status}");
    }
}

/// The status code of an `ocs` answer of the daemon (`JsonApiJob`'s:
/// the OCS status, else the HTTP status).
pub fn answer_status(v: &Value) -> i64 {
    match v["ocs_status"].as_i64() {
        Some(s) if s != 0 => s,
        _ => v["http_status"].as_i64().unwrap_or(0),
    }
}

#[cfg(test)]
mod tests;
