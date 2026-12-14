// SPDX-FileCopyrightText: 2022 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// Port of upstream `src/gui/filedetails/sharemodel.cpp`, `shareemodel.cpp`,
// `sortedsharemodel.cpp`, `src/gui/sharemanager.cpp`, `sharee.cpp` and
// `ocssharejob.cpp` / `ocsshareejob.cpp` (nextcloud/desktop v35.0.5), with
// upstream `test/testsharemodel.cpp`, `testshareemodel.cpp` and
// `testsortedsharemodel.cpp` (and their fake server, `sharetestutils.cpp`).
//
// The models do no I/O: each action returns the OCS requests to send
// ([`Op`]), and the answers come back through `on_reply`. The engine sends
// them (`Request::Ocs`). Sharing an end-to-end encrypted top-level folder
// with a user first adds the user to the folder's metadata
// (`ShareManager::createE2EeShareJob`: [`ModelEvent::E2eeFolderUser`], run
// by the engine), then creates the share; secure file drop links are not
// offered.

//! The share dialog's models: the shares of a file and the sharee search.

use std::cmp::Ordering;
use std::collections::HashMap;

use jiff::civil::Date;
use nc_daemon::share_info::{ShareInfo, SharedItemType};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};

/// `OcsShareJob::_pathForSharesRequest`.
pub const OCS_SHARES: &str = "ocs/v2.php/apps/files_sharing/api/v1/shares";
/// `OcsShareeJob`'s path.
pub const OCS_SHAREES: &str = "ocs/v2.php/apps/files_sharing/api/v1/sharees";

/// `SharePermission`.
pub mod perm {
    pub const READ: i32 = 1;
    pub const UPDATE: i32 = 1 << 1;
    pub const CREATE: i32 = 1 << 2;
    pub const DELETE: i32 = 1 << 3;
    pub const SHARE: i32 = 1 << 4;
    pub const ALL: i32 = 31;
}

/// `Share::ShareType` (and `Sharee::Type`, kept in sync with it).
pub mod share_type {
    pub const SECURE_FILE_DROP_PLACEHOLDER_LINK: i32 = -3;
    pub const INTERNAL_LINK: i32 = -2;
    pub const PLACEHOLDER_LINK: i32 = -1;
    pub const USER: i32 = 0;
    pub const GROUP: i32 = 1;
    pub const LINK: i32 = 3;
    pub const EMAIL: i32 = 4;
    pub const REMOTE: i32 = 6;
    pub const TEAM: i32 = 7;
    pub const ROOM: i32 = 10;
    /// `Sharee::LookupServerSearch`: the "Search globally" entry.
    pub const LOOKUP_SERVER_SEARCH: i32 = 999;
    /// `Sharee::LookupServerSearchResults`.
    pub const LOOKUP_SERVER_SEARCH_RESULTS: i32 = 1000;
}

use share_type as st;

const PLACEHOLDER_LINK_SHARE_ID: &str = "__placeholderLinkShareId__";
const INTERNAL_LINK_SHARE_ID: &str = "__internalLinkShareId__";

/// Query values: everything but the unreserved characters is encoded.
pub(crate) const QUERY: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub(crate) fn query(params: &[(&str, &str)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{k}={}", utf8_percent_encode(v, QUERY)))
        .collect::<Vec<_>>()
        .join("&")
}

/// `Sharee`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sharee {
    pub share_with: String,
    pub display_name: String,
    /// A [`share_type`].
    pub kind: i32,
}

impl Sharee {
    pub fn new(share_with: &str, display_name: &str, kind: i32) -> Self {
        Self {
            share_with: share_with.to_owned(),
            display_name: display_name.to_owned(),
            kind,
        }
    }

    /// `format()`: the display name and what kind of sharee it is.
    pub fn format(&self) -> String {
        let suffix = match self.kind {
            st::GROUP => " (group)",
            st::EMAIL => " (email)",
            st::REMOTE => " (remote)",
            st::TEAM => " (team)",
            st::ROOM => " (conversation)",
            _ => "",
        };
        format!("{}{suffix}", self.display_name)
    }

    /// `ShareeModel::AutoCompleterStringMatchRole`.
    pub fn auto_completer_string_match(&self) -> String {
        format!("{} ({})", self.display_name, self.share_with)
    }
}

/// Which upstream class a share is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// `Share` (placeholders, the internal link, unknown types).
    Plain,
    /// `LinkShare`.
    Link,
    /// `UserGroupShare`.
    UserGroup,
}

/// `Share`, `LinkShare` and `UserGroupShare`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    pub id: String,
    pub uid_owner: String,
    pub uid_file_owner: String,
    pub owner_display_name: String,
    pub path: String,
    pub share_type: i32,
    pub password_set: bool,
    pub permissions: i32,
    pub share_with: Option<Sharee>,
    pub variant: Variant,
    pub note: String,
    pub expire_date: Option<Date>,
    pub token: String,
    pub url: String,
    pub label: String,
    pub hide_download: bool,
}

impl Share {
    fn plain(id: &str, info: &ShareInfo, share_type: i32) -> Self {
        Self {
            id: id.to_owned(),
            uid_owner: info.account.clone(),
            uid_file_owner: info.account.clone(),
            owner_display_name: String::new(),
            path: info.share_path.clone(),
            share_type,
            password_set: false,
            permissions: 0,
            share_with: None,
            variant: Variant::Plain,
            note: String::new(),
            expire_date: None,
            token: String::new(),
            url: String::new(),
            label: String::new(),
            hide_download: false,
        }
    }

    /// `Share::isShareTypeUserGroupEmailRoomOrRemote()`.
    pub fn is_user_group_email_room_or_remote(share_type: i32) -> bool {
        matches!(
            share_type,
            st::USER | st::GROUP | st::EMAIL | st::ROOM | st::REMOTE
        )
    }

    /// `LinkShare::getDirectDownloadLink()`.
    pub fn direct_download_link(&self) -> String {
        format!("{}/download", self.url)
    }
}

/// `toVariant().toString()` of a JSON value ("id" used to be an integer).
fn variant_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn string(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn int(v: &Value) -> i32 {
    match v {
        Value::Number(n) => n.as_i64().unwrap_or_default() as i32,
        Value::String(s) => s.trim().parse().unwrap_or_default(),
        Value::Bool(b) => i32::from(*b),
        _ => 0,
    }
}

/// `QDateTime::fromString(s, "yyyy-MM-dd hh:mm:ss").date()`.
fn expiration(v: &Value) -> Option<Date> {
    let s = v.as_str()?;
    let date = s.split(' ').next()?;
    date.parse::<Date>().ok()
}

/// `ShareManager::parseUserGroupShare()`, `parseLinkShare()` and
/// `parseShare()`.
pub fn parse_share(data: &Value, account_url: &str) -> Share {
    let share_type = int(&data["share_type"]);
    let mut share = Share {
        id: variant_string(&data["id"]),
        uid_owner: variant_string(&data["uid_owner"]),
        uid_file_owner: variant_string(&data["uid_file_owner"]),
        owner_display_name: variant_string(&data["displayname_owner"]),
        path: string(&data["path"]),
        share_type,
        password_set: !string(&data["password"]).is_empty(),
        permissions: int(&data["permissions"]),
        share_with: Some(Sharee::new(
            &string(&data["share_with"]),
            &string(&data["share_with_displayname"]),
            share_type,
        )),
        variant: Variant::Plain,
        note: String::new(),
        expire_date: None,
        token: String::new(),
        url: String::new(),
        label: String::new(),
        hide_download: false,
    };
    if share_type == st::LINK {
        share.variant = Variant::Link;
        share.share_with = None;
        share.token = string(&data["token"]);
        // From ownCloud server 8.2 the url field is always set for public shares
        share.url = if data.get("url").is_some() {
            string(&data["url"])
        } else {
            format!(
                "{}/index.php/s/{}",
                account_url.trim_end_matches('/'),
                share.token
            )
        };
        share.expire_date = expiration(&data["expiration"]);
        share.note = string(&data["note"]);
        share.label = string(&data["label"]);
        share.hide_download = int(&data["hide_download"]) == 1;
        // has password?
        share.password_set = data["share_with"].is_string();
    } else if Share::is_user_group_email_room_or_remote(share_type) {
        share.variant = Variant::UserGroup;
        share.expire_date = expiration(&data["expiration"]);
        share.note = string(&data["note"]);
    }
    share
}

/// `ShareManager::parseShares()`: the shares of an OCS answer's data.
pub fn parse_shares(data: &Value, account_url: &str) -> Vec<Share> {
    data.as_array()
        .into_iter()
        .flatten()
        .map(|d| parse_share(d, account_url))
        .collect()
}

/// `ShareModel::SharePermissionsMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionMode {
    ViewOnly,
    UploadAndEditing,
    FileDropOnly,
}

/// The icon of a share (`iconUrlForShare`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareIcon {
    /// `external.svg`.
    InternalLink,
    /// `public.svg`.
    Link,
    Email,
    /// `wizard-talk.svg`.
    Room,
    User,
    /// `wizard-groupware.svg`.
    Group,
    None,
}

/// What an answer is for: the slot the job's `shareJobFinished` reaches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tag {
    /// `ShareManager::fetchShares` → `slotSharesFetched`.
    Shares,
    /// `ShareManager::fetchSharedWithMe` → `slotSharedWithMeFetched`.
    SharedWithMe,
    /// `createLinkShare` → `slotLinkShareCreated`.
    LinkCreated,
    /// `createShare`'s first step: the shares of the item shared with us.
    CreateShareLookup {
        share_type: i32,
        share_with: String,
        permissions: i32,
        password: String,
    },
    /// `createShare` → `slotShareCreated`.
    ShareCreated,
    Permissions {
        id: String,
        value: i32,
    },
    Password {
        id: String,
        value: String,
    },
    Note {
        id: String,
        value: String,
    },
    Label {
        id: String,
        value: String,
    },
    ExpireDate {
        id: String,
        value: Option<Date>,
    },
    HideDownload {
        id: String,
        value: bool,
    },
    Deleted {
        id: String,
    },
    /// `OcsShareeJob::getSharees`.
    Sharees,
}

/// An OCS request to send (`Request::Ocs`).
#[derive(Clone, Debug, PartialEq)]
pub struct Op {
    pub tag: Tag,
    pub method: &'static str,
    /// From the account URL, with the query (`format=json` is added by the
    /// engine).
    pub path: String,
    pub body: Option<Value>,
}

impl Op {
    fn get(tag: Tag, path: String) -> Self {
        Self {
            tag,
            method: "GET",
            path,
            body: None,
        }
    }

    fn put(id: &str, tag: Tag, body: Value) -> Self {
        Self {
            tag,
            method: "PUT",
            path: format!("{OCS_SHARES}/{id}"),
            body: Some(body),
        }
    }
}

/// The model's signals the dialog shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelEvent {
    /// `serverError(code, message)`.
    ServerError { code: i32, message: String },
    /// `requestPasswordForLinkShare()`.
    RequestPasswordForLinkShare,
    /// `requestPasswordForEmailSharee(sharee)`.
    RequestPasswordForEmailSharee(Sharee),
    /// `passwordSetError(shareId, code, message)`.
    PasswordSetError {
        id: String,
        code: i32,
        message: String,
    },
    /// `ShareManager::createE2EeShareJob` / `slotDeleteE2EeShare`: the user
    /// must first be added to (removed from) the encrypted folder's
    /// metadata (`UpdateE2eeFolderUsersMetadataJob`); once done, the
    /// share model goes on with [`ShareModel::after_e2ee_folder_user`].
    E2eeFolderUser {
        user: String,
        remove: bool,
        then: E2eeThen,
    },
}

/// What follows the metadata step of an encrypted folder's share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum E2eeThen {
    /// `slotCreateE2eeShareJobFinised`: create the share.
    Create { sharee: Sharee, password: String },
    /// Delete the share with this id.
    Delete(String),
}

/// The error code and message of a failed answer (`OcsJob::ocsError`).
fn error_of(answer: &Value) -> Option<(i32, String)> {
    if answer["ok"] == true {
        return None;
    }
    let code = answer["ocs_status"]
        .as_i64()
        .filter(|c| *c != 0)
        .or_else(|| answer["http_status"].as_i64())
        .unwrap_or_default() as i32;
    let message = answer["message"]
        .as_str()
        .filter(|m| !m.is_empty())
        .or_else(|| answer["error"].as_str())
        .unwrap_or_default()
        .to_owned();
    Some((code, message))
}

/// The `ocs.data` of an answer.
fn data_of(answer: &Value) -> &Value {
    &answer["data"]["ocs"]["data"]
}

/// `ShareModel::generatePassword()`: 24 random printable ASCII characters,
/// with at least a lowercase and an uppercase letter, a digit and a
/// special character.
pub fn generate_password() -> String {
    const ASCII_MIN: u8 = 33;
    const ASCII_MAX: u8 = 126;
    const NUM_CHARS: usize = 24;
    const LOWER: &str = "abcdefghijklmnopqrstuvwxyz";
    const UPPER: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    const NUMBERS: &str = "0123456789";
    const SPECIAL: &str = r#"ªº\/|"'*+-_´¨{}·#$%&()=[]<>;:@~"#;
    let mut bytes = [0u8; NUM_CHARS];
    if getrandom::fill(&mut bytes).is_err() {
        for b in &mut bytes {
            *b = fastrand::u8(..);
        }
    }
    let range = ASCII_MAX - ASCII_MIN;
    let mut passwd: Vec<char> = bytes
        .iter()
        .map(|b| char::from((b % (range + 1)) + ASCII_MIN))
        .collect();
    for chars in [LOWER, UPPER, NUMBERS, SPECIAL] {
        if passwd.iter().any(|c| chars.contains(*c)) {
            continue;
        }
        // add random required character at random position
        let set: Vec<char> = chars.chars().collect();
        let at = fastrand::usize(..passwd.len());
        passwd.insert(at, set[fastrand::usize(..set.len())]);
    }
    passwd.into_iter().collect()
}

/// `ShareModel`: the shares of one file.
#[derive(Clone, Debug)]
pub struct ShareModel {
    pub info: ShareInfo,
    shares: Vec<Share>,
    /// `fetchOngoing`: the share list is being fetched.
    pub fetch_ongoing: bool,
    /// `hasInitialShareFetchCompleted`.
    pub initial_fetch_completed: bool,
    /// `_shareIdRecentlySetPasswords`: shown while the dialog is open.
    recent_passwords: HashMap<String, String>,
    /// `_sharePermissionsChangeInProgress`.
    pub permissions_change_in_progress: bool,
    /// `_hideDownloadEnabledChangeInProgress`.
    pub hide_download_change_in_progress: bool,
    /// `displayShareOwner`: the file was shared with us.
    pub display_share_owner: bool,
    pub share_owner_display_name: String,
    /// The user id of the owner (for the avatar).
    pub share_owner_uid: String,
    /// `sharedWithMeExpires`: the days until the share with us expires.
    pub shared_with_me_expires_in_days: Option<i64>,
    /// `_manager` exists (the file can be shared).
    manager: bool,
    /// `Theme::linkSharing()`.
    pub theme_link_sharing: bool,
    /// `Theme::userGroupSharing()`.
    pub theme_user_group_sharing: bool,
    pub events: Vec<ModelEvent>,
    today: Date,
}

impl ShareModel {
    /// `setAccountState` + `setLocalPath` → `updateData()`, once the engine
    /// answered `share-info` (with its `PROPFIND`).
    pub fn new(info: ShareInfo, today: Date) -> (Self, Vec<Op>) {
        let mut model = Self {
            info,
            shares: Vec::new(),
            fetch_ongoing: false,
            initial_fetch_completed: false,
            recent_passwords: HashMap::new(),
            permissions_change_in_progress: false,
            hide_download_change_in_progress: false,
            display_share_owner: false,
            share_owner_display_name: String::new(),
            share_owner_uid: String::new(),
            shared_with_me_expires_in_days: None,
            manager: false,
            theme_link_sharing: true,
            theme_user_group_sharing: true,
            events: Vec::new(),
            today,
        };
        if !model.sharing_enabled() {
            return (model, Vec::new());
        }
        if !model.info.propfind_error.is_empty() {
            model.events.push(ModelEvent::ServerError {
                code: 0,
                message: model.info.propfind_error.clone(),
            });
        }
        // setupInternalLinkShare (the PROPFIND answered first)
        if !model.info.private_link_url.is_empty() && !model.is_encrypted_item() {
            let internal = Share::plain(INTERNAL_LINK_SHARE_ID, &model.info, st::INTERNAL_LINK);
            model.shares.push(internal);
        }
        let ops = model.init_share_manager();
        (model, ops)
    }

    /// `initShareManager()`.
    fn init_share_manager(&mut self) -> Vec<Op> {
        if !self.can_share() || self.manager {
            return Vec::new();
        }
        self.manager = true;
        self.fetch_ongoing = true;
        vec![self.fetch_shares_op(), self.shared_with_me_op()]
    }

    fn fetch_shares_op(&self) -> Op {
        Op::get(
            Tag::Shares,
            format!(
                "{OCS_SHARES}?{}",
                query(&[("path", &self.info.share_path), ("reshares", "true")])
            ),
        )
    }

    fn shared_with_me_op(&self) -> Op {
        Op::get(
            Tag::SharedWithMe,
            format!(
                "{OCS_SHARES}?{}",
                query(&[("path", &self.info.share_path), ("shared_with_me", "true")])
            ),
        )
    }

    // ---- properties ----

    pub fn shares(&self) -> &[Share] {
        &self.shares
    }

    pub fn share(&self, id: &str) -> Option<&Share> {
        self.shares.iter().find(|s| s.id == id)
    }

    fn caps(&self) -> &nc_daemon::share_info::SharingCapabilities {
        &self.info.capabilities
    }

    /// `sharingEnabled()`.
    pub fn sharing_enabled(&self) -> bool {
        self.caps().valid && self.caps().api
    }

    /// `publicLinkSharesEnabled()`.
    pub fn public_link_shares_enabled(&self) -> bool {
        self.theme_link_sharing && self.caps().valid && self.caps().public_link
    }

    /// `userGroupSharingEnabled()`.
    pub fn user_group_sharing_enabled(&self) -> bool {
        self.theme_user_group_sharing
    }

    /// `canShare()`.
    pub fn can_share(&self) -> bool {
        self.info.max_sharing_permissions & perm::SHARE != 0
    }

    /// `serverAllowsResharing()`.
    pub fn server_allows_resharing(&self) -> bool {
        self.caps().valid && self.caps().resharing
    }

    /// `isEncryptedItem()`.
    pub fn is_encrypted_item(&self) -> bool {
        matches!(
            self.info.shared_item_type,
            SharedItemType::EncryptedFile
                | SharedItemType::EncryptedFolder
                | SharedItemType::EncryptedTopLevelFolder
        )
    }

    pub fn is_folder(&self) -> bool {
        matches!(
            self.info.shared_item_type,
            SharedItemType::Folder
                | SharedItemType::EncryptedFolder
                | SharedItemType::EncryptedTopLevelFolder
        )
    }

    /// `sharees()`: who the file is shared with (the sharee search leaves
    /// them out).
    pub fn sharees(&self) -> Vec<Sharee> {
        self.shares
            .iter()
            .filter_map(|s| s.share_with.clone())
            .collect()
    }

    // ---- data() ----

    /// `Qt::DisplayRole` (`displayStringForShare`): a sharee whose display
    /// name another share also has is shown with its user id.
    pub fn display_string(&self, share: &Share) -> String {
        match share.variant {
            Variant::Link => {
                let s = rust_i18n::t!("share_link").into_owned();
                if share.label.is_empty() {
                    s
                } else {
                    format!("{s} ({})", share.label)
                }
            }
            _ if share.share_type == st::PLACEHOLDER_LINK => {
                rust_i18n::t!("share_link_placeholder").into_owned()
            }
            _ if share.share_type == st::INTERNAL_LINK => {
                rust_i18n::t!("share_internal_link").into_owned()
            }
            _ => match &share.share_with {
                Some(sharee) => {
                    let format = sharee.format();
                    let duplicate = self.shares.iter().any(|o| {
                        o.id != share.id
                            && o.share_with.as_ref().is_some_and(|s| s.format() == format)
                    });
                    if duplicate {
                        format!("{format} ({})", sharee.share_with)
                    } else {
                        format
                    }
                }
                None => "Share".to_owned(),
            },
        }
    }

    /// `IconUrlRole`.
    pub fn icon(share: &Share) -> ShareIcon {
        match share.share_type {
            st::INTERNAL_LINK => ShareIcon::InternalLink,
            st::PLACEHOLDER_LINK | st::SECURE_FILE_DROP_PLACEHOLDER_LINK | st::LINK => {
                ShareIcon::Link
            }
            st::EMAIL => ShareIcon::Email,
            st::ROOM => ShareIcon::Room,
            st::USER => ShareIcon::User,
            st::GROUP => ShareIcon::Group,
            _ => ShareIcon::None,
        }
    }

    /// `AvatarUrlRole`, without the image provider prefix.
    pub fn avatar_url(&self, share: &Share) -> Option<String> {
        let sharee = share.share_with.as_ref().filter(|s| s.kind == st::USER)?;
        Some(format!(
            "{}/remote.php/dav/avatars/{}/64.png",
            self.info.account_url.trim_end_matches('/'),
            sharee.share_with
        ))
    }

    /// `LinkRole`.
    pub fn link(&self, share: &Share) -> Option<String> {
        match share.variant {
            Variant::Link => Some(share.url.clone()),
            _ if share.share_type == st::INTERNAL_LINK => Some(self.info.private_link_url.clone()),
            _ => None,
        }
    }

    /// `PasswordRole`: the password set from this dialog.
    pub fn password(&self, share: &Share) -> Option<&str> {
        if !share.password_set {
            return None;
        }
        self.recent_passwords.get(&share.id).map(String::as_str)
    }

    /// `PasswordEnforcedRole`.
    pub fn password_enforced(&self, share: &Share) -> bool {
        self.caps().valid
            && ((share.share_type == st::EMAIL && self.caps().email_password_enforced)
                || (share.share_type == st::LINK && self.caps().public_link_enforce_password))
    }

    /// `ExpireDateEnforcedRole` (`expireDateEnforcedForShare`).
    pub fn expire_date_enforced(&self, share: &Share) -> bool {
        if !self.caps().valid {
            return false;
        }
        match share.share_type {
            // Both public links and emails count as "public" shares
            st::LINK | st::EMAIL => self.caps().public_link_enforce_expire_date,
            st::REMOTE => self.caps().remote_enforce_expire_date,
            st::USER | st::GROUP | st::TEAM | st::ROOM => self.caps().internal_enforce_expire_date,
            _ => false,
        }
    }

    /// `EnforcedMaximumExpireDateRole` (`enforcedMaxExpireDateForShare`).
    pub fn enforced_max_expire_date(&self, share: &Share) -> Option<Date> {
        if !self.caps().valid {
            return None;
        }
        let c = self.caps();
        let days = match share.share_type {
            st::LINK | st::EMAIL if c.public_link_enforce_expire_date => {
                c.public_link_expire_date_days
            }
            st::REMOTE if c.remote_enforce_expire_date => c.remote_expire_date_days,
            st::USER | st::GROUP | st::TEAM | st::ROOM if c.internal_enforce_expire_date => {
                c.internal_expire_date_days
            }
            _ => return None,
        };
        self.today.checked_add(jiff::Span::new().days(days)).ok()
    }

    /// `CurrentPermissionModeRole`.
    pub fn permission_mode(share: &Share) -> PermissionMode {
        let p = share.permissions;
        if p == perm::CREATE {
            PermissionMode::FileDropOnly
        } else if p & perm::READ != 0
            && p & perm::CREATE != 0
            && p & perm::UPDATE != 0
            && p & perm::DELETE != 0
        {
            PermissionMode::UploadAndEditing
        } else {
            PermissionMode::ViewOnly
        }
    }

    /// `EditingAllowedRole`.
    pub fn editing_allowed(share: &Share) -> bool {
        share.permissions & perm::UPDATE != 0
    }

    /// `ResharingAllowedRole`.
    pub fn resharing_allowed(share: &Share) -> bool {
        share.permissions & perm::SHARE != 0
    }

    // ---- the share list ----

    /// `slotAddShare()`.
    fn add_share(&mut self, share: Share) {
        match self.shares.iter_mut().find(|s| s.id == share.id) {
            Some(existing) => *existing = share,
            None => self.shares.push(share),
        }
        self.handle_link_share();
    }

    /// `slotRemoveShareWithId()`.
    fn remove_share(&mut self, id: &str) {
        let Some(at) = self.shares.iter().position(|s| s.id == id) else {
            return;
        };
        self.recent_passwords.remove(id);
        self.shares.remove(at);
        self.handle_link_share();
    }

    /// `handleLinkShare()` / `handlePlaceholderLinkShare()`: without link
    /// shares, a placeholder offers to create one.
    fn handle_link_share(&mut self) {
        if self.is_encrypted_item() {
            return;
        }
        let link = self.shares.iter().any(|s| s.share_type == st::LINK);
        let placeholder = self
            .shares
            .iter()
            .any(|s| s.share_type == st::PLACEHOLDER_LINK);
        if link && placeholder {
            self.remove_share(PLACEHOLDER_LINK_SHARE_ID);
        } else if !link && !placeholder && self.public_link_shares_enabled() {
            let p = Share::plain(PLACEHOLDER_LINK_SHARE_ID, &self.info, st::PLACEHOLDER_LINK);
            self.add_share(p);
        }
    }

    // ---- answers ----

    /// The answer to an [`Op`] of this model.
    pub fn on_reply(&mut self, tag: Tag, answer: &Value) -> Vec<Op> {
        if let Some((code, message)) = error_of(answer) {
            return self.on_error(tag, answer, code, message);
        }
        let data = data_of(answer);
        match tag {
            Tag::Shares => {
                self.fetch_ongoing = false;
                self.initial_fetch_completed = true;
                for share in parse_shares(data, &self.info.account_url) {
                    if share.uid_file_owner != self.info.dav_user {
                        continue;
                    }
                    self.add_share(share);
                }
                self.handle_link_share();
            }
            Tag::SharedWithMe => self.shared_with_me_fetched(data),
            Tag::LinkCreated => {
                let share = parse_share(data, &self.info.account_url);
                self.add_share(share);
            }
            Tag::CreateShareLookup {
                share_type,
                share_with,
                permissions,
                password,
            } => {
                // Find existing share permissions (if this was shared with us)
                let mut existing = perm::ALL;
                for element in data.as_array().into_iter().flatten() {
                    if element["file_target"].as_str() == Some(self.info.share_path.as_str()) {
                        existing = int(&element["permissions"]);
                    }
                }
                // Limit the permissions we request for a share to the ones
                // the item was shared with initially (upstream computes
                // them, then OcsShareJob::createShare does not send them).
                let mut _valid = permissions;
                if _valid == perm::ALL {
                    _valid = existing;
                }
                if existing != perm::ALL {
                    _valid &= existing;
                }
                let mut body = json!({
                    "path": self.info.share_path,
                    "shareType": share_type,
                    "shareWith": share_with,
                });
                if !password.is_empty() {
                    body["password"] = Value::String(password);
                }
                return vec![Op {
                    tag: Tag::ShareCreated,
                    method: "POST",
                    path: OCS_SHARES.to_owned(),
                    body: Some(body),
                }];
            }
            Tag::ShareCreated => return vec![self.fetch_shares_op()],
            Tag::Permissions { id, value } => {
                if let Some(s) = self.shares.iter_mut().find(|s| s.id == id) {
                    s.permissions = value;
                }
                self.permissions_change_in_progress = false;
            }
            Tag::Password { id, value } => {
                if let Some(s) = self.shares.iter_mut().find(|s| s.id == id) {
                    s.password_set = !value.is_empty();
                }
            }
            Tag::Note { id, value } => {
                if let Some(s) = self.shares.iter_mut().find(|s| s.id == id) {
                    s.note = value;
                }
            }
            Tag::Label { id, value } => {
                if let Some(s) = self.shares.iter_mut().find(|s| s.id == id) {
                    s.label = value;
                }
            }
            Tag::ExpireDate { id, value } => {
                // If the reply provides a data back (more REST style) they
                // use this date.
                let date = if data["expiration"].is_string() {
                    expiration(&data["expiration"])
                } else {
                    value
                };
                if let Some(s) = self.shares.iter_mut().find(|s| s.id == id) {
                    s.expire_date = date;
                }
            }
            Tag::HideDownload { id, value } => {
                if let Some(s) = self.shares.iter_mut().find(|s| s.id == id) {
                    s.hide_download = value;
                }
                self.hide_download_change_in_progress = false;
            }
            Tag::Deleted { id } => self.remove_share(&id),
            Tag::Sharees => {}
        }
        Vec::new()
    }

    fn on_error(&mut self, tag: Tag, answer: &Value, code: i32, message: String) -> Vec<Op> {
        match tag {
            // OcsShareJob::getShares passes a 404 (a file without shares
            // on older servers): no shares.
            Tag::Shares if answer["http_status"] == 404 => {
                return self.on_reply(tag, &json!({"ok": true}));
            }
            // Before we had decent sharing capabilities on the server a 403
            // "generally" meant that a share was password protected
            Tag::LinkCreated if answer["http_status"] == 403 || code == 403 => {
                self.events.push(ModelEvent::RequestPasswordForLinkShare);
                return Vec::new();
            }
            Tag::Password { id, .. } => {
                self.recent_passwords.remove(&id);
                self.events
                    .push(ModelEvent::PasswordSetError { id, code, message });
                return Vec::new();
            }
            Tag::Shares => {
                self.fetch_ongoing = false;
                self.initial_fetch_completed = true;
            }
            // Upstream leaves the flags set: the controls would stay
            // disabled until the dialog is reopened.
            Tag::Permissions { .. } => self.permissions_change_in_progress = false,
            Tag::HideDownload { .. } => self.hide_download_change_in_progress = false,
            _ => {}
        }
        self.events.push(ModelEvent::ServerError { code, message });
        Vec::new()
    }

    /// `slotSharedWithMeFetched()`.
    fn shared_with_me_fetched(&mut self, data: &Value) {
        let self_user_id = self.info.dav_user.clone();
        for share in parse_shares(data, &self.info.account_url) {
            if share.uid_owner == self_user_id {
                continue;
            }
            self.display_share_owner = true;
            self.share_owner_display_name = share.owner_display_name.clone();
            self.share_owner_uid = share.uid_owner.clone();
            if share.share_type == st::USER
                && share
                    .share_with
                    .as_ref()
                    .is_some_and(|s| s.share_with == self_user_id)
            {
                self.shared_with_me_expires_in_days = share
                    .expire_date
                    .and_then(|d| self.today.until(d).ok())
                    .map(|span| i64::from(span.get_days()));
            }
        }
    }

    // ---- actions ----

    /// `createNewLinkShare()`.
    pub fn create_new_link_share(&mut self) -> Vec<Op> {
        if self.is_encrypted_item() || !self.manager {
            return Vec::new();
        }
        let password = if self.caps().public_link_ask_optional_password {
            generate_password()
        } else {
            String::new()
        };
        vec![self.create_link_op(&password)]
    }

    /// `createNewLinkShareWithPassword()`.
    pub fn create_new_link_share_with_password(&mut self, password: &str) -> Vec<Op> {
        if !self.manager {
            return Vec::new();
        }
        vec![self.create_link_op(password)]
    }

    fn create_link_op(&self, password: &str) -> Op {
        let mut body = json!({"path": self.info.share_path, "shareType": st::LINK});
        if !password.is_empty() {
            body["password"] = Value::String(password.to_owned());
        }
        Op {
            tag: Tag::LinkCreated,
            method: "POST",
            path: OCS_SHARES.to_owned(),
            body: Some(body),
        }
    }

    /// `createNewUserGroupShare()`: a mail share asks for a password first
    /// when the server enforces one.
    pub fn create_new_user_group_share(&mut self, sharee: &Sharee) -> Vec<Op> {
        if sharee.kind == st::EMAIL && self.caps().valid && self.caps().email_password_enforced {
            self.events
                .push(ModelEvent::RequestPasswordForEmailSharee(sharee.clone()));
            return Vec::new();
        }
        if self.is_secure_file_drop_supported_folder() {
            // createE2EeShareJob
            if self.manager {
                self.events.push(ModelEvent::E2eeFolderUser {
                    user: sharee.share_with.clone(),
                    remove: false,
                    then: E2eeThen::Create {
                        sharee: sharee.clone(),
                        password: String::new(),
                    },
                });
            }
            return Vec::new();
        }
        self.create_share(sharee, "")
    }

    /// `isSecureFileDropSupportedFolder()`: an encrypted top-level folder
    /// with metadata 2.x, which can be shared with users.
    pub fn is_secure_file_drop_supported_folder(&self) -> bool {
        self.info.shared_item_type == SharedItemType::EncryptedTopLevelFolder
            && !self.info.share_disabled_encrypted_folder
    }

    /// The rest of a share of an encrypted folder once its metadata step
    /// succeeded: the share is created (or deleted).
    pub fn after_e2ee_folder_user(&mut self, then: E2eeThen) -> Vec<Op> {
        match then {
            E2eeThen::Create { sharee, password } => self.create_share(&sharee, &password),
            E2eeThen::Delete(id) => self.delete_share_op(&id),
        }
    }

    /// `createNewUserGroupShareWithPassword()`.
    pub fn create_new_user_group_share_with_password(
        &mut self,
        sharee: &Sharee,
        password: &str,
    ) -> Vec<Op> {
        self.create_share(sharee, password)
    }

    /// `ShareManager::createShare()`: first the shares of the item shared
    /// with us, then the new share.
    fn create_share(&self, sharee: &Sharee, password: &str) -> Vec<Op> {
        if !self.manager {
            return Vec::new();
        }
        vec![Op::get(
            Tag::CreateShareLookup {
                share_type: sharee.kind,
                share_with: sharee.share_with.clone(),
                permissions: self.info.max_sharing_permissions,
                password: password.to_owned(),
            },
            format!(
                "{OCS_SHARES}?{}",
                query(&[("path", &self.info.share_path), ("shared_with_me", "true")])
            ),
        )]
    }

    /// `deleteShare()`.
    pub fn delete_share(&mut self, id: &str) -> Vec<Op> {
        if self
            .share(id)
            .is_none_or(|s| s.variant == Variant::Plain && s.share_type < 0)
        {
            return Vec::new();
        }
        if self.is_encrypted_item()
            && let Some(share) = self.share(id)
            && Share::is_user_group_email_room_or_remote(share.share_type)
        {
            // slotDeleteE2EeShare
            let user = share
                .share_with
                .as_ref()
                .map(|s| s.share_with.clone())
                .unwrap_or_default();
            self.events.push(ModelEvent::E2eeFolderUser {
                user,
                remove: true,
                then: E2eeThen::Delete(id.to_owned()),
            });
            return Vec::new();
        }
        self.delete_share_op(id)
    }

    fn delete_share_op(&self, id: &str) -> Vec<Op> {
        vec![Op {
            tag: Tag::Deleted { id: id.to_owned() },
            method: "DELETE",
            path: format!("{OCS_SHARES}/{id}"),
            body: None,
        }]
    }

    fn set_permissions(&mut self, id: &str, permissions: i32) -> Vec<Op> {
        self.permissions_change_in_progress = true;
        vec![Op::put(
            id,
            Tag::Permissions {
                id: id.to_owned(),
                value: permissions,
            },
            json!({"permissions": permissions.to_string()}),
        )]
    }

    /// `toggleShareAllowEditing()`.
    pub fn toggle_share_allow_editing(&mut self, id: &str, enable: bool) -> Vec<Op> {
        let Some(share) = self.share(id) else {
            return Vec::new();
        };
        if self.permissions_change_in_progress {
            return Vec::new();
        }
        let p = if enable {
            share.permissions | perm::UPDATE
        } else {
            share.permissions & !perm::UPDATE
        };
        self.set_permissions(id, p)
    }

    /// `toggleShareAllowResharing()`.
    pub fn toggle_share_allow_resharing(&mut self, id: &str, enable: bool) -> Vec<Op> {
        let Some(share) = self.share(id) else {
            return Vec::new();
        };
        if self.permissions_change_in_progress {
            return Vec::new();
        }
        let p = if enable {
            share.permissions | perm::SHARE
        } else {
            share.permissions & !perm::SHARE
        };
        self.set_permissions(id, p)
    }

    /// `changePermissionModeFromQml()`.
    pub fn change_permission_mode(&mut self, id: &str, mode: PermissionMode) -> Vec<Op> {
        let Some(share) = self.share(id) else {
            return Vec::new();
        };
        if self.permissions_change_in_progress || Self::permission_mode(share) == mode {
            return Vec::new();
        }
        let p = match mode {
            PermissionMode::ViewOnly => perm::READ,
            PermissionMode::UploadAndEditing => {
                perm::READ | perm::CREATE | perm::UPDATE | perm::DELETE
            }
            PermissionMode::FileDropOnly => perm::CREATE,
        };
        self.set_permissions(id, p)
    }

    /// `toggleHideDownloadFromQml()`.
    pub fn toggle_hide_download(&mut self, id: &str, enable: bool) -> Vec<Op> {
        if self.hide_download_change_in_progress
            || self.share(id).is_none_or(|s| s.variant != Variant::Link)
        {
            return Vec::new();
        }
        self.hide_download_change_in_progress = true;
        let value = if enable { "true" } else { "false" };
        vec![Op::put(
            id,
            Tag::HideDownload {
                id: id.to_owned(),
                value: enable,
            },
            json!({"hideDownload": value}),
        )]
    }

    /// `toggleSharePasswordProtect()`: a random password, shown until the
    /// dialog closes.
    pub fn toggle_share_password_protect(&mut self, id: &str, enable: bool) -> Vec<Op> {
        if self.share(id).is_none() {
            return Vec::new();
        }
        if !enable {
            return self.password_op(id, "");
        }
        let password = generate_password();
        self.recent_passwords
            .insert(id.to_owned(), password.clone());
        self.password_op(id, &password)
    }

    /// `setSharePassword()`.
    pub fn set_share_password(&mut self, id: &str, password: &str) -> Vec<Op> {
        if self.share(id).is_none() {
            return Vec::new();
        }
        self.recent_passwords
            .insert(id.to_owned(), password.to_owned());
        self.password_op(id, password)
    }

    fn password_op(&self, id: &str, password: &str) -> Vec<Op> {
        vec![Op::put(
            id,
            Tag::Password {
                id: id.to_owned(),
                value: password.to_owned(),
            },
            json!({"password": password}),
        )]
    }

    /// `toggleShareExpirationDate()`: tomorrow, or none.
    pub fn toggle_share_expiration_date(&mut self, id: &str, enable: bool) -> Vec<Op> {
        let date = if enable {
            self.today.tomorrow().ok()
        } else {
            None
        };
        self.set_share_expire_date(id, date)
    }

    /// `setShareExpireDate()` (`LinkShare::setExpireDate`,
    /// `UserGroupShare::setExpireDate`).
    pub fn set_share_expire_date(&mut self, id: &str, date: Option<Date>) -> Vec<Op> {
        let Some(share) = self.share(id) else {
            return Vec::new();
        };
        match share.variant {
            Variant::Plain => return Vec::new(),
            Variant::UserGroup if share.expire_date == date => return Vec::new(),
            _ => {}
        }
        let value = date.map(|d| d.to_string()).unwrap_or_default();
        vec![Op::put(
            id,
            Tag::ExpireDate {
                id: id.to_owned(),
                value: date,
            },
            json!({"expireDate": value}),
        )]
    }

    /// `setShareNote()`.
    pub fn set_share_note(&mut self, id: &str, note: &str) -> Vec<Op> {
        if self.share(id).is_none_or(|s| s.variant == Variant::Plain) {
            return Vec::new();
        }
        vec![Op::put(
            id,
            Tag::Note {
                id: id.to_owned(),
                value: note.to_owned(),
            },
            json!({"note": note}),
        )]
    }

    /// `setLinkShareLabel()`.
    pub fn set_link_share_label(&mut self, id: &str, label: &str) -> Vec<Op> {
        if self.share(id).is_none_or(|s| s.variant != Variant::Link) {
            return Vec::new();
        }
        vec![Op::put(
            id,
            Tag::Label {
                id: id.to_owned(),
                value: label.to_owned(),
            },
            json!({"label": label}),
        )]
    }

    /// `SortedShareModel`: the shares in display order.
    pub fn sorted(&self) -> Vec<&Share> {
        let mut v: Vec<&Share> = self.shares.iter().collect();
        v.sort_by(|a, b| compare_shares(a, b));
        v
    }
}

/// `SortedShareModel::lessThan()` as an ordering: the placeholder link,
/// then link shares (by label), then the other types in `ShareType` order
/// (by sharee), the internal link last.
pub fn compare_shares(a: &Share, b: &Share) -> Ordering {
    fn rank(t: i32) -> (u8, i32) {
        match t {
            st::PLACEHOLDER_LINK => (0, 0),
            st::LINK => (1, 0),
            st::INTERNAL_LINK => (3, 0),
            t => (2, t),
        }
    }
    rank(a.share_type).cmp(&rank(b.share_type)).then_with(|| {
        if a.share_type == st::LINK {
            return a.label.cmp(&b.label);
        }
        match (&a.share_with, &b.share_with) {
            (Some(x), Some(y)) => x.format().cmp(&y.format()),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    })
}

/// `ShareeModel::LookupMode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LookupMode {
    #[default]
    LocalSearch,
    GlobalSearch,
}

/// `ShareeModel`: who a file can be shared with, for a search string.
#[derive(Clone, Debug, Default)]
pub struct ShareeModel {
    pub share_item_is_folder: bool,
    search_string: String,
    pub fetch_ongoing: bool,
    pub lookup_mode: LookupMode,
    blocklist: Vec<Sharee>,
    sharees: Vec<Sharee>,
}

impl ShareeModel {
    pub fn sharees(&self) -> &[Sharee] {
        &self.sharees
    }

    pub fn search_string(&self) -> &str {
        &self.search_string
    }

    /// `setSearchString()`: clears the results; the caller fetches after
    /// the 500 ms rate limit ([`ShareeModel::fetch`]).
    pub fn set_search_string(&mut self, search: &str) -> bool {
        if search == self.search_string {
            return false;
        }
        self.sharees.clear();
        self.search_string = search.to_owned();
        true
    }

    /// `setShareeBlocklist()`.
    pub fn set_sharee_blocklist(&mut self, blocklist: Vec<Sharee>) {
        self.blocklist = blocklist;
        self.filter_sharees();
    }

    pub fn sharee_blocklist(&self) -> &[Sharee] {
        &self.blocklist
    }

    fn blocked(&self, sharee: &Sharee) -> bool {
        self.blocklist
            .iter()
            .any(|b| b.kind == sharee.kind && b.share_with == sharee.share_with)
    }

    /// `filterSharees()`.
    fn filter_sharees(&mut self) {
        let blocklist = std::mem::take(&mut self.blocklist);
        self.sharees.retain(|s| {
            !blocklist
                .iter()
                .any(|b| b.kind == s.kind && b.share_with == s.share_with)
        });
        self.blocklist = blocklist;
    }

    /// `searchGlobally()`.
    pub fn search_globally(&mut self) -> Option<Op> {
        self.lookup_mode = LookupMode::GlobalSearch;
        self.sharees.clear();
        self.fetch()
    }

    /// `fetch()`.
    pub fn fetch(&mut self) -> Option<Op> {
        if self.search_string.is_empty() {
            return None;
        }
        self.fetch_ongoing = true;
        let item_type = if self.share_item_is_folder {
            "folder"
        } else {
            "file"
        };
        let lookup = if self.lookup_mode == LookupMode::GlobalSearch {
            "true"
        } else {
            "false"
        };
        Some(Op::get(
            Tag::Sharees,
            format!(
                "{OCS_SHAREES}?{}",
                query(&[
                    ("search", &self.search_string),
                    ("itemType", item_type),
                    ("page", "1"),
                    ("perPage", "50"),
                    ("lookup", lookup),
                ])
            ),
        ))
    }

    /// `shareesFetched()`, or the error to show (`displayErrorMessage`).
    pub fn on_reply(&mut self, answer: &Value) -> Option<(i32, String)> {
        self.fetch_ongoing = false;
        if let Some(e) = error_of(answer) {
            return Some(e);
        }
        // this needs to remain as 'circles' because the server api is
        // still promoting this
        const TYPES: [&str; 7] = [
            "users", "groups", "emails", "remotes", "circles", "rooms", "lookup",
        ];
        let data = data_of(answer);
        let mut new_sharees = Vec::new();
        for object in [data, &data["exact"]] {
            for kind in TYPES {
                for sharee in object[kind].as_array().into_iter().flatten() {
                    let parsed = parse_sharee(sharee);
                    if !self.blocked(&parsed) {
                        new_sharees.push(parsed);
                    }
                }
            }
        }
        let empty = new_sharees.is_empty();
        self.sharees = new_sharees;
        // insertSearchGloballyItem
        let placeholder = if self.lookup_mode == LookupMode::GlobalSearch {
            let name = if empty {
                rust_i18n::t!("share_no_results")
            } else {
                rust_i18n::t!("share_global_results")
            };
            Sharee::new("", &name, st::LOOKUP_SERVER_SEARCH_RESULTS)
        } else {
            Sharee::new(
                "",
                &rust_i18n::t!("share_search_globally"),
                st::LOOKUP_SERVER_SEARCH,
            )
        };
        self.sharees.push(placeholder);
        self.lookup_mode = LookupMode::LocalSearch;
        None
    }
}

/// `ShareeModel::parseSharee()`.
pub fn parse_sharee(data: &Value) -> Sharee {
    let mut display_name = string(&data["label"]);
    let value = &data["value"];
    let additional = string(&value["shareWithAdditionalInfo"]);
    if !additional.is_empty() {
        display_name = format!("{display_name} ({additional})");
    }
    Sharee::new(
        &string(&value["shareWith"]),
        &display_name,
        int(&value["shareType"]),
    )
}

#[cfg(test)]
mod tests;
