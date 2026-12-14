// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The protocol side of the Explorer context menu handler
//! (`shell_integration/windows/NCContextMenu/NCClientInterface.cpp` and
//! `NCUtil`, v35.0.5): the socket API lines it sends to the client over
//! `\\.\pipe\nc-client-<USERNAME>` and how it reads the answer. The COM
//! object is in `com.rs`.

/// `CONTEXT_MENU_GUID`, ours (the official client's stays its own).
pub const CONTEXT_MENU_CLSID: &str = "{9365518D-67FF-43BB-A8FF-16CCC1DB6FB2}";
/// `CONTEXT_MENU_REGKEY_NAME`: `<APPLICATION_SHORTNAME>ContextMenuHandler`.
pub const CONTEXT_MENU_REGKEY_NAME: &str = "nc-clientContextMenuHandler";
/// `CONTEXT_MENU_DESCRIPTION`.
pub const CONTEXT_MENU_DESCRIPTION: &str = "nc-client context menu handler";
/// The file types the handler is registered for
/// (`RegisterShellExtContextMenuHandler(L"AllFileSystemObjects", …)`).
pub const CONTEXT_MENU_FILE_TYPE: &str = "AllFileSystemObjects";

/// `CommunicationSocket::DefaultPipePath()`:
/// `\\.\pipe\<UTIL_PIPE_APP_NAME>-<user>`.
pub fn default_pipe_path(user: &str) -> String {
    format!(r"\\.\pipe\{}-{user}", crate::APPLICATION)
}

/// One entry of the menu (`ContextMenuInfo::MenuItem`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuItem {
    pub command: String,
    pub flags: String,
    pub title: String,
}

impl MenuItem {
    /// `item.flags.find(L'd') != npos`.
    pub fn disabled(&self) -> bool {
        self.flags.contains('d')
    }
}

/// `NCClientInterface::ContextMenuInfo`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextMenuInfo {
    pub watched_directories: Vec<String>,
    pub context_menu_title: String,
    pub menu_items: Vec<MenuItem>,
}

/// What `FetchInfo` sends: the menu's title, then the items of the
/// selected files (joined by U+001E, as `Initialize` does).
pub fn fetch_request(files: &[String]) -> String {
    format!(
        "GET_STRINGS:CONTEXT_MENU_TITLE\nGET_MENU_ITEMS:{}\n",
        files.join("\u{1e}")
    )
}

/// `NCClientInterface::SendRequest(verb, path)`.
pub fn command_request(verb: &str, files: &[String]) -> String {
    format!("{verb}:{}\n", files.join("\u{1e}"))
}

/// `StringUtil::extractChunks` (two chunks after the first colon).
fn two_chunks(line: &str) -> Option<(&str, &str)> {
    let (_, rest) = line.split_once(':')?;
    rest.split_once(':')
}

/// `StringUtil::extractChunks` (three chunks after the first colon; the
/// last keeps any further colon).
fn three_chunks(line: &str) -> Option<(&str, &str, &str)> {
    let (second, rest) = two_chunks(line)?;
    let (third, fourth) = rest.split_once(':').unwrap_or((rest, rest));
    Some((second, third, fourth))
}

/// What one line of the answer means to `FetchInfo`'s loop.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// `GET_MENU_ITEMS:BEGIN`: the client answers, wait longer.
    Begin,
    /// `GET_MENU_ITEMS:END`: done.
    End,
    Other,
}

/// `FetchInfo`'s handling of one line read from the pipe.
pub fn read_line(info: &mut ContextMenuInfo, line: &str) -> Line {
    let line = line.trim_end_matches(['\r', '\n']);
    if let Some(path) = line.strip_prefix("REGISTER_PATH:") {
        info.watched_directories.push(path.to_owned());
    } else if line.starts_with("STRING:") {
        if let Some(("CONTEXT_MENU_TITLE", value)) = two_chunks(line) {
            info.context_menu_title = value.to_owned();
        }
    } else if line.starts_with("MENU_ITEM:") {
        if let Some((command, flags, title)) = three_chunks(line) {
            info.menu_items.push(MenuItem {
                command: command.to_owned(),
                flags: flags.to_owned(),
                title: title.to_owned(),
            });
        }
    } else if line.starts_with("GET_MENU_ITEMS:BEGIN") {
        return Line::Begin;
    } else if line.starts_with("GET_MENU_ITEMS:END") {
        return Line::End;
    }
    Line::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_answer_of_the_client() {
        let mut info = ContextMenuInfo::default();
        let answer = "REGISTER_PATH:C:/Users/u/Nextcloud\n\
            GET_STRINGS:BEGIN\n\
            STRING:CONTEXT_MENU_TITLE:nc-client\n\
            GET_STRINGS:END\n\
            GET_MENU_ITEMS:BEGIN\n\
            MENU_ITEM:ACTIVITY::Activity\n\
            MENU_ITEM:DISABLED:d:Resharing this file is not allowed\n\
            MENU_ITEM:SHARE::Share options: more\n\
            GET_MENU_ITEMS:END\n";
        let mut seen = Vec::new();
        for line in answer.lines() {
            let l = read_line(&mut info, line);
            if l != Line::Other {
                seen.push(l);
            }
        }
        assert_eq!(seen, [Line::Begin, Line::End]);
        assert_eq!(info.watched_directories, ["C:/Users/u/Nextcloud"]);
        assert_eq!(info.context_menu_title, "nc-client");
        assert_eq!(info.menu_items.len(), 3);
        assert!(info.menu_items[1].disabled());
        assert!(!info.menu_items[0].disabled());
        assert_eq!(info.menu_items[2].title, "Share options: more");
        assert_eq!(
            fetch_request(&["C:\\a".into(), "C:\\b".into()]),
            "GET_STRINGS:CONTEXT_MENU_TITLE\nGET_MENU_ITEMS:C:\\a\u{1e}C:\\b\n"
        );
        assert_eq!(command_request("SHARE", &["C:\\a".into()]), "SHARE:C:\\a\n");
        assert_eq!(default_pipe_path("bob"), r"\\.\pipe\nc-client-bob");
    }
}
