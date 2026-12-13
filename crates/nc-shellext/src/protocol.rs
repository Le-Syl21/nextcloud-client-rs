// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The shell extensions' protocol with the engine (`shellextensionutils`,
//! `customstateprovideripc`, `thumbnailprovideripc` and the parsing of
//! `ShellExtensionsServer`, v35.0.5): one compact JSON request per
//! connection, `{"version": "2.0", "<kind>Request": {...}}`, one JSON reply,
//! then the server closes the connection.
//!
//! Upstream's `QLocalServer` is named `<application>:VfsShellExtensionsServer`;
//! ours adds the user's string SID ([`server_name`]): every user's engine
//! has its own.

use std::io::{Read, Write};

use base64::Engine as _;
use serde_json::{Value, json};

pub const VERSION: &str = "2.0";
pub const CUSTOM_STATE_PROVIDER_REQUEST_KEY: &str = "customStateProviderRequest";
pub const CUSTOM_STATE_DATA_KEY: &str = "customStateData";
pub const CUSTOM_STATE_STATES_KEY: &str = "states";
pub const FILE_PATH_KEY: &str = "filePath";
pub const THUMBNAIL_PROVIDER_REQUEST_KEY: &str = "thumbnailProviderRequest";
pub const THUMBNAIL_PROVIDER_REQUEST_FILE_SIZE_KEY: &str = "fileSize";
pub const THUMBNAIL_PROVIDER_DATA_KEY: &str = "thumbnailData";

/// `CUSTOM_STATE_ICON_LOCKED_INDEX - CUSTOM_STATE_ICON_INDEX_OFFSET`: the
/// state value of a locked file, and the index of its icon in the DLL.
pub const STATE_LOCKED: i64 = 0;
/// The state value of a shared file (`..._SHARED_INDEX - ..._OFFSET`).
pub const STATE_SHARED: i64 = 1;

/// The largest request the server reads.
pub const MAX_REQUEST: usize = 64 * 1024;

/// `serverNameForApplicationName`, with the user's SID.
pub fn server_name(application: &str, user: &str) -> String {
    format!("{application}-{user}:VfsShellExtensionsServer")
}

/// The pipe of [`server_name`].
pub fn pipe_path(application: &str, user: &str) -> String {
    format!(r"\\.\pipe\{}", server_name(application, user))
}

/// `Protocol::createJsonMessage`: the message with the protocol version.
pub fn create_json_message(mut message: Value) -> Vec<u8> {
    if !message.is_object() {
        message = json!({});
    }
    message["version"] = json!(VERSION);
    serde_json::to_vec(&message).unwrap_or_default()
}

/// `Protocol::validateProtocolVersion`.
pub fn validate_protocol_version(message: &Value) -> bool {
    message["version"] == VERSION
}

/// `CustomStateProvider::GetItemProperties`' filter: not the journal or
/// the sync log.
pub fn is_item_path_valid(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    match path.split('\\').rfind(|p| !p.is_empty()) {
        Some(name) => !name.starts_with(".sync_") && !name.starts_with(".owncloudsync.log"),
        None => true,
    }
}

/// The custom states request of a file.
pub fn custom_states_request(path: &str) -> Vec<u8> {
    create_json_message(json!({
        CUSTOM_STATE_PROVIDER_REQUEST_KEY: {FILE_PATH_KEY: path}
    }))
}

/// The thumbnail request of a file (`fetchThumbnailForFile`).
pub fn thumbnail_request(path: &str, width: u32, height: u32) -> Vec<u8> {
    create_json_message(json!({
        THUMBNAIL_PROVIDER_REQUEST_KEY: {
            FILE_PATH_KEY: path,
            THUMBNAIL_PROVIDER_REQUEST_FILE_SIZE_KEY: {"width": width, "height": height},
        }
    }))
}

/// The states of a custom states reply (`fetchCustomStatesForFile`); none
/// for a reply of another version or without data.
pub fn parse_custom_states(reply: &[u8]) -> Vec<i64> {
    let Ok(message) = serde_json::from_slice::<Value>(reply) else {
        return Vec::new();
    };
    if !validate_protocol_version(&message) {
        return Vec::new();
    }
    message[CUSTOM_STATE_DATA_KEY][CUSTOM_STATE_STATES_KEY]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default()
}

/// The image of a thumbnail reply (`fetchThumbnailForFile`): empty when
/// there is none.
pub fn parse_thumbnail(reply: &[u8]) -> Vec<u8> {
    let Ok(message) = serde_json::from_slice::<Value>(reply) else {
        return Vec::new();
    };
    if !validate_protocol_version(&message) {
        return Vec::new();
    }
    message[THUMBNAIL_PROVIDER_DATA_KEY]
        .as_str()
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        .unwrap_or_default()
}

/// A request, as the server parses it (`slotNewConnection`,
/// `parseCustomStateRequest`, `parseThumbnailRequest`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellRequest {
    CustomStates {
        path: String,
    },
    Thumbnail {
        path: String,
        width: u32,
        height: u32,
    },
}

/// The request of a message; `None` (an empty reply) for a message of
/// another version, without a path, or a thumbnail without a size. The
/// path gets `/` separators (`QDir::fromNativeSeparators`).
pub fn parse_request(message: &[u8]) -> Option<ShellRequest> {
    let message = serde_json::from_slice::<Value>(message).ok()?;
    if !validate_protocol_version(&message) {
        return None;
    }
    let path_of = |v: &Value| {
        v[FILE_PATH_KEY]
            .as_str()
            .map(|p| p.replace('\\', "/"))
            .filter(|p| !p.is_empty())
    };
    let thumbnail = &message[THUMBNAIL_PROVIDER_REQUEST_KEY];
    if thumbnail.is_object() {
        let path = path_of(thumbnail)?;
        let size = &thumbnail[THUMBNAIL_PROVIDER_REQUEST_FILE_SIZE_KEY];
        if !size.as_object().is_some_and(|s| !s.is_empty()) {
            return None;
        }
        let dim = |k: &str| {
            size[k]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0)
        };
        return Some(ShellRequest::Thumbnail {
            path,
            width: dim("width"),
            height: dim("height"),
        });
    }
    let states = &message[CUSTOM_STATE_PROVIDER_REQUEST_KEY];
    if states.is_object() {
        return Some(ShellRequest::CustomStates {
            path: path_of(states)?,
        });
    }
    None
}

/// Whether `buffer` holds a whole JSON value (the server reads until it
/// does).
pub fn is_complete(buffer: &[u8]) -> bool {
    serde_json::from_slice::<Value>(buffer).is_ok()
}

/// `sendEmptyDataAndCloseSession`'s message.
pub fn empty_reply() -> Vec<u8> {
    create_json_message(json!({}))
}

/// The reply with the states of a file (`composeMessageReplyFromRecord`).
pub fn custom_states_reply(locked: bool, shared: bool) -> Vec<u8> {
    let mut states = Vec::new();
    if locked {
        states.push(STATE_LOCKED);
    }
    if shared {
        states.push(STATE_SHARED);
    }
    create_json_message(json!({
        CUSTOM_STATE_DATA_KEY: {CUSTOM_STATE_STATES_KEY: states}
    }))
}

/// The reply with a thumbnail image.
pub fn thumbnail_reply(image: &[u8]) -> Vec<u8> {
    create_json_message(json!({
        THUMBNAIL_PROVIDER_DATA_KEY: base64::engine::general_purpose::STANDARD.encode(image)
    }))
}

/// The client side of one exchange: writes the request, then reads the
/// reply until the server closes the connection.
pub fn exchange(stream: &mut (impl Read + Write), request: &[u8]) -> std::io::Result<Vec<u8>> {
    stream.write_all(request)?;
    stream.flush()?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply)?;
    Ok(reply)
}

#[cfg(test)]
mod tests;
