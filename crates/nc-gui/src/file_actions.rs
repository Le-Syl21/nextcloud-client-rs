// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `FileActionsModel` (`src/gui/integration/fileactionsmodel.cpp`,
//! v35.0.5) without the window: an action the server offers for a file and
//! what its reply means.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;

/// One row of the model: `name`, `url`, `method`, `params`, `actionIcon`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileAction {
    pub name: String,
    pub url: String,
    pub method: String,
    pub params: Vec<(String, String)>,
    pub icon: String,
}

/// `responseLabel` and `responseUrl`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Response {
    pub label: String,
    pub url: String,
}

/// `QUrlQuery` keeps these as they are.
const QUERY: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'/');

impl FileAction {
    /// An action of the daemon's `file-actions` answer.
    pub fn from_json(v: &Value) -> Self {
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        Self {
            name: text("name"),
            url: text("url"),
            method: text("method"),
            params: v["params"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|p| {
                            Some((p[0].as_str()?.to_owned(), p[1].as_str()?.to_owned()))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            icon: text("icon"),
        }
    }

    /// `createRequest`: the `JsonApiJob` path (relative to the account URL)
    /// with the parameters as its query.
    pub fn request_path(&self) -> String {
        let mut path = self.url.trim_start_matches('/').to_owned();
        for (i, (name, value)) in self.params.iter().enumerate() {
            path.push(if i == 0 && !path.contains('?') {
                '?'
            } else {
                '&'
            });
            path.push_str(&utf8_percent_encode(name, QUERY).to_string());
            path.push('=');
            path.push_str(&utf8_percent_encode(value, QUERY).to_string());
        }
        path
    }
}

/// `processRequest(json, statusCode)`: what the window shows once the
/// action's request finished. `None` when upstream keeps the previous
/// response (no folder for the file).
pub fn process_request(
    file_action: &str,
    status_code: i64,
    json: &Value,
    account_url: &str,
    remote_folder_path: &str,
) -> Option<Response> {
    if status_code != 200 {
        return Some(Response {
            label: format!(
                "{file_action} did not succeed, please try again later. If you need help, contact your server administrator."
            ),
            url: account_url.to_owned(),
        });
    }
    let ocs_data = &json["ocs"]["data"];
    let root = match &json["root"] {
        Value::Object(m) if !m.is_empty() => &json["root"],
        _ => &ocs_data["root"],
    };
    let tooltip = ocs_data["tooltip"].as_str().unwrap_or_default();
    let success_message = if tooltip.is_empty() {
        format!("{file_action} done.")
    } else {
        tooltip.to_owned()
    };
    if remote_folder_path.is_empty() {
        return None;
    }
    let generic = Response {
        label: success_message,
        url: remote_folder_path.to_owned(),
    };
    let Some(rows) = root["rows"].as_array().filter(|r| !r.is_empty()) else {
        return Some(generic);
    };
    for row in rows {
        for child in row["children"].as_array().into_iter().flatten() {
            let text = |k: &str| child[k].as_str().unwrap_or_default();
            let (element, label, url) = (text("element"), text("text"), text("url"));
            if element.is_empty() || label.is_empty() || url.is_empty() {
                continue;
            }
            if element == "URL" {
                // `QUrl::fromUserInput(url).isRelative()`
                let relative = !url.contains("://") && url.starts_with('/');
                return Some(Response {
                    label: label.to_owned(),
                    url: if relative {
                        format!("{account_url}{url}")
                    } else {
                        url.to_owned()
                    },
                });
            }
            log::warn!(target: "nextcloud.gui.fileactions", "Unsupported file action response element {element}");
        }
    }
    Some(generic)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_path_carries_the_parameters() {
        let a = FileAction {
            url: "/ocs/v2.php/apps/declarativetest/newDeckBoard".into(),
            params: vec![
                ("fileId".into(), "42".into()),
                ("filePath".into(), "a b/c.md".into()),
            ],
            ..Default::default()
        };
        assert_eq!(
            a.request_path(),
            "ocs/v2.php/apps/declarativetest/newDeckBoard?fileId=42&filePath=a%20b/c.md"
        );
    }

    #[test]
    fn responses_of_process_request() {
        let url = "https://nc.example";
        let folder = "https://nc.example/Photos";
        // an error status
        let r = process_request("Convert", 404, &json!({}), url, folder).unwrap();
        assert!(r.label.starts_with("Convert did not succeed"));
        assert_eq!(r.url, url);
        // no root: the generic response, or the tooltip
        let r =
            process_request("Convert", 200, &json!({"ocs": {"data": {}}}), url, folder).unwrap();
        assert_eq!(
            r,
            Response {
                label: "Convert done.".into(),
                url: folder.into()
            }
        );
        let r = process_request(
            "Convert",
            200,
            &json!({"ocs": {"data": {"tooltip": "Board created"}}}),
            url,
            folder,
        )
        .unwrap();
        assert_eq!(r.label, "Board created");
        // a URL child, relative to the account
        let doc = json!({"ocs": {"data": {"root": {"rows": [{"children": [
            {"element": "Text", "text": "x", "url": "/y"},
            {"element": "URL", "text": "Open the board", "url": "/apps/deck/board/1"}
        ]}]}}}});
        let r = process_request("Convert", 200, &doc, url, folder).unwrap();
        assert_eq!(
            r,
            Response {
                label: "Open the board".into(),
                url: "https://nc.example/apps/deck/board/1".into()
            }
        );
        // no folder: unchanged
        assert!(process_request("Convert", 200, &doc, url, "").is_none());
    }
}
