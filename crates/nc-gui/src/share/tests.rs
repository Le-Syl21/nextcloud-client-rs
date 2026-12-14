// SPDX-FileCopyrightText: 2022 Nextcloud GmbH and Nextcloud contributors
// SPDX-License-Identifier: GPL-2.0-or-later
//
// Port of upstream `test/testsharemodel.cpp`, `test/testshareemodel.cpp`,
// `test/testsortedsharemodel.cpp` and their fake server
// (`test/sharetestutils.cpp`), nextcloud/desktop v35.0.5. The fake server
// answers the models' requests the way the engine's `Request::Ocs` does.

use super::*;
use nc_daemon::share_info::SharingCapabilities;

const TEST_FILE_NAME: &str = "file.md";
const ACCOUNT_URL: &str = "http://somehost/owncloud";
const DAV_USER: &str = "admin";

fn today() -> Date {
    jiff::ZonedDateTime::now().date()
}

/// `QDate::toString(expectedDtFormat)`.
fn expiration_string(d: Date) -> String {
    format!("{d} 00:00:00")
}

/// `ShareTestHelper::_fakeCapabilities`.
fn fake_capabilities() -> SharingCapabilities {
    SharingCapabilities {
        valid: true,
        api: true,
        public_link: true,
        default_permissions: 19,
        public_link_expire_date_days: 30,
        internal_expire_date_days: 30,
        remote_expire_date_days: 30,
        ..Default::default()
    }
}

/// The values of a share the fake server holds (`FakeShareDefinition`).
#[derive(Clone)]
struct Definition {
    id: String,
    share_type: i32,
    share_with: String,
    share_with_display_name: String,
    password: String,
    note: String,
    expiration: String,
    permissions: i32,
    label: String,
    token: String,
    url: String,
}

impl Definition {
    fn to_json(&self) -> Value {
        json!({
            "uid_file_owner": DAV_USER,
            "displayname_file_owner": DAV_USER,
            "file_target": format!("/{TEST_FILE_NAME}"),
            "has_preview": true,
            "item_type": "file",
            "mimetype": "text/markdown",
            "path": format!("/{TEST_FILE_NAME}"),
            "storage": 3,
            "storage_id": format!("home::{DAV_USER}"),
            "id": self.id,
            "can_delete": true,
            "can_edit": true,
            "uid_owner": DAV_USER,
            "displayname_owner": DAV_USER,
            "password": self.password,
            "permissions": self.permissions,
            "note": self.note,
            "hide_download": 0,
            "expiration": self.expiration,
            "send_password_by_talk": false,
            "share_type": self.share_type,
            "share_with": self.share_with,
            "share_with_displayname": self.share_with_display_name,
            "token": self.token,
            "name": "",
            "label": self.label,
            "url": self.url,
        })
    }
}

/// `ShareTestHelper`.
struct Helper {
    shares: Vec<Value>,
    caps: SharingCapabilities,
    latest_share_id: i32,
    shared_with_me_request_paths: Vec<String>,
}

fn answer_ok(data: Value) -> Value {
    json!({
        "ok": true,
        "http_status": 200,
        "ocs_status": 200,
        "data": {"ocs": {"meta": {"statuscode": 200, "message": "OK"}, "data": data}},
    })
}

fn answer_error(code: i32, message: &str) -> Value {
    json!({
        "ok": false,
        "http_status": code,
        "ocs_status": code,
        "data": null,
        "error": "error",
        "message": message,
    })
}

fn query_value(path: &str, key: &str) -> Option<String> {
    let q = path.split_once('?')?.1;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| {
            percent_encoding::percent_decode_str(v)
                .decode_utf8_lossy()
                .into_owned()
        })
    })
}

impl Helper {
    fn new() -> Self {
        Self {
            shares: Vec::new(),
            caps: fake_capabilities(),
            latest_share_id: 0,
            shared_with_me_request_paths: Vec::new(),
        }
    }

    /// `FakeShareDefinition(helper, type, shareWith, displayString,
    /// password, note, expiration)`.
    fn definition(
        &mut self,
        share_type: i32,
        share_with: &str,
        display_string: &str,
        password: &str,
        note: &str,
        expiration: &str,
    ) -> Definition {
        self.latest_share_id += 1;
        let id = self.latest_share_id.to_string();
        let token = format!("GQ4aLrZEdJJkopW-{id}");
        let link = share_type == st::LINK;
        Definition {
            // Weird, but it's what the server does
            share_with: if link {
                password.to_owned()
            } else {
                share_with.to_owned()
            },
            share_with_display_name: if link {
                "(Shared Link)".to_owned()
            } else {
                display_string.to_owned()
            },
            label: if link {
                display_string.to_owned()
            } else {
                String::new()
            },
            url: if link {
                format!("{ACCOUNT_URL}/remote.php/dav/s/{token}")
            } else {
                String::new()
            },
            id,
            share_type,
            password: password.to_owned(),
            note: note.to_owned(),
            expiration: expiration.to_owned(),
            permissions: perm::ALL,
            token,
        }
    }

    fn append(&mut self, d: &Definition) {
        self.shares.push(d.to_json());
    }

    fn share_count(&self) -> usize {
        self.shares.len()
    }

    /// `ShareTestHelper::resetTestData()`.
    fn reset_test_data(&mut self) {
        self.shares.clear();
        self.caps = fake_capabilities();
    }

    fn info(&self, file: &str) -> ShareInfo {
        let exists = file == TEST_FILE_NAME;
        ShareInfo {
            account: DAV_USER.to_owned(),
            account_url: ACCOUNT_URL.to_owned(),
            dav_user: DAV_USER.to_owned(),
            account_display_name: format!("{DAV_USER}@somehost"),
            local_path: format!("/tmp/folder/{file}"),
            share_path: format!("/{file}"),
            max_sharing_permissions: self.caps.default_permissions,
            shared_item_type: SharedItemType::File,
            share_disabled_encrypted_folder: false,
            numeric_file_id: "12".to_owned(),
            file_id: if exists {
                "12".to_owned()
            } else {
                String::new()
            },
            private_link_url: if exists {
                format!("{ACCOUNT_URL}/index.php/f/12")
            } else {
                String::new()
            },
            propfind_error: if exists {
                String::new()
            } else {
                "Not Found".to_owned()
            },
            capabilities: self.caps.clone(),
        }
    }

    /// `qnamOverride`.
    fn handle(&mut self, op: &Op) -> Value {
        let base = op.path.split('?').next().unwrap_or_default();
        if base.starts_with(OCS_SHARES) {
            return match op.method {
                "POST" => self.post(op),
                "DELETE" => self.delete(base),
                "PUT" => self.put(base, op),
                _ => self.get(op),
            };
        }
        answer_error(404, "Not found")
    }

    fn get(&mut self, op: &Op) -> Value {
        let path = query_value(&op.path, "path").unwrap_or_default();
        if query_value(&op.path, "shared_with_me").as_deref() == Some("true") {
            self.shared_with_me_request_paths.push(path.clone());
        }
        if !path.is_empty() && !path.ends_with(TEST_FILE_NAME) {
            return answer_error(400, "Bad request");
        }
        answer_ok(Value::Array(self.shares.clone()))
    }

    fn post(&mut self, op: &Op) -> Value {
        let body = op.body.clone().unwrap_or_default();
        let share_type = int(&body["shareType"]);
        let share_with = string(&body["shareWith"]);
        let password = string(&body["password"]);
        if password.is_empty()
            && ((share_type == st::EMAIL && self.caps.email_password_enforced)
                || (share_type == st::LINK && self.caps.public_link_enforce_password))
        {
            return answer_error(403, "Password required");
        }
        let display = if share_type == st::LINK {
            String::new()
        } else {
            share_with.clone()
        };
        let d = self.definition(share_type, &share_with, &display, &password, "", "");
        self.append(&d);
        answer_ok(d.to_json())
    }

    fn put(&mut self, base: &str, op: &Op) -> Value {
        let id = base.rsplit('/').next().unwrap_or_default();
        let Some(share) = self.shares.iter_mut().find(|s| s["id"] == id) else {
            return answer_error(404, "Wrong share ID, share doesn't exist");
        };
        for (k, v) in op
            .body
            .clone()
            .unwrap_or_default()
            .as_object()
            .into_iter()
            .flatten()
        {
            let mut value = variant_string(v);
            let mut key = k.clone();
            // We send expireDate without time but the server returns with
            // time at 23:59:59
            if key == "expireDate" {
                key = "expiration".to_owned();
                value.push_str(" 23:59:59");
            }
            share[key] = Value::String(value);
        }
        answer_ok(share.clone())
    }

    fn delete(&mut self, base: &str) -> Value {
        let id = base.rsplit('/').next().unwrap_or_default();
        match self.shares.iter().position(|s| s["id"] == id) {
            Some(at) => {
                self.shares.remove(at);
                answer_ok(json!([]))
            }
            None => answer_error(404, "Wrong share ID, share doesn't exist"),
        }
    }
}

/// Answers the requests until there are none left.
fn run(model: &mut ShareModel, helper: &mut Helper, mut ops: Vec<Op>) {
    while !ops.is_empty() {
        let op = ops.remove(0);
        let answer = helper.handle(&op);
        ops.extend(model.on_reply(op.tag, &answer));
    }
}

fn open(helper: &mut Helper, file: &str) -> ShareModel {
    let (mut model, ops) = ShareModel::new(helper.info(file), today());
    run(&mut model, helper, ops);
    model
}

/// `initTestCase`'s definitions.
struct Defs {
    link: Definition,
    email: Definition,
    user: Definition,
    remote: Definition,
}

const TEST_SHARE_PASSWORD: &str = "3|$argon2id$v=19$m=65536,t=4,p=1$M2FoLnliWkhIZkwzWjFBQg$BPraP+JUqP1sV89rkymXpCGxHBlCct6bZ39xUGaYQ5w";

fn setup() -> (Helper, Defs) {
    let mut h = Helper::new();
    let note = "This is a note!";
    let expiration = expiration_string(today().tomorrow().unwrap());
    let link = h.definition(
        st::LINK,
        "",
        "Link share label",
        TEST_SHARE_PASSWORD,
        note,
        &expiration,
    );
    let email = h.definition(
        st::EMAIL,
        "test-email@nextcloud.com",
        "Test email",
        TEST_SHARE_PASSWORD,
        note,
        &expiration,
    );
    let user = h.definition(st::USER, "user", "A Nextcloud user", "", "", "");
    let remote = h.definition(st::REMOTE, "remote_share", "A remote share", "", "", "");
    (
        h,
        Defs {
            link,
            email,
            user,
            remote,
        },
    )
}

fn last(model: &ShareModel) -> Share {
    model.shares().last().unwrap().clone()
}

#[test]
fn test_set_account_and_path() {
    let (mut h, d) = setup();
    h.append(&d.link);
    assert_eq!(h.share_count(), 1);
    let model = open(&mut h, TEST_FILE_NAME);
    // Check all the account-related properties of the model
    assert!(model.sharing_enabled());
    assert!(model.public_link_shares_enabled());
    assert!(model.user_group_sharing_enabled());
    assert_eq!(
        model.info.local_path,
        format!("/tmp/folder/{TEST_FILE_NAME}")
    );
    assert!(model.can_share());
}

#[test]
fn test_successful_fetch_shares() {
    let (mut h, d) = setup();
    h.append(&d.link);
    h.append(&d.email);
    h.append(&d.user);
    assert_eq!(h.share_count(), 3);
    let model = open(&mut h, TEST_FILE_NAME);
    assert_eq!(model.shares().len(), h.share_count() + 1); // Internal link share
}

#[test]
fn test_fetch_shares_failed_error() {
    let (mut h, d) = setup();
    h.append(&d.link);
    // Test fetching the shares of a file that does not exist
    let model = open(&mut h, "wrong-filename-oops.md");
    assert!(
        model
            .events
            .iter()
            .any(|e| matches!(e, ModelEvent::ServerError { code: 400, .. }))
    );
    assert!(model.initial_fetch_completed);
    assert_eq!(model.shares().len(), 0); // Make sure no placeholder nor internal link share
}

#[test]
fn test_correct_fetch_ongoing_and_initial_fetch_signalling() {
    let (mut h, d) = setup();
    h.append(&d.link);
    let (mut model, ops) = ShareModel::new(h.info(TEST_FILE_NAME), today());
    // If we can grab shares it then indicates fetch ongoing...
    assert!(model.fetch_ongoing);
    assert!(!model.initial_fetch_completed);
    run(&mut model, &mut h, ops);
    // Then indicates fetch finished when done.
    assert!(!model.fetch_ongoing);
    assert!(model.initial_fetch_completed);
}

/// The checks of `testModel*ShareData` common to all types.
fn check_common(model: &ShareModel, share: &Share, d: &Definition) {
    assert!(!model.display_string(share).is_empty());
    assert_eq!(share.share_type, d.share_type);
    assert_eq!(share.id, d.id);
    assert_eq!(!share.note.is_empty(), !d.note.is_empty());
    assert_eq!(share.note, d.note);
    assert_eq!(share.password_set, !d.password.is_empty());
    // We don't expose the fetched password to the user as it's useless to them
    assert_eq!(model.password(share), None);
    assert_eq!(
        ShareModel::editing_allowed(share),
        d.permissions & perm::UPDATE != 0
    );
    let expected = d
        .expiration
        .split(' ')
        .next()
        .and_then(|s| s.parse::<Date>().ok());
    assert_eq!(share.expire_date.is_some(), expected.is_some());
    assert_eq!(share.expire_date, expected);
}

#[test]
fn test_model_link_share_data() {
    let (mut h, d) = setup();
    h.append(&d.link);
    let model = open(&mut h, TEST_FILE_NAME);
    assert_eq!(model.shares().len(), h.share_count() + 1); // Remember internal link share!
    let share = last(&model);
    check_common(&model, &share, &d.link);
    assert_eq!(model.link(&share).as_deref(), Some(d.link.url.as_str()));
    assert_eq!(share.label, d.link.label);
    assert_eq!(
        model.display_string(&share),
        "Share link (Link share label)"
    );
    assert_eq!(ShareModel::icon(&share), ShareIcon::Link);
}

#[test]
fn test_model_email_share_data() {
    let (mut h, d) = setup();
    h.append(&d.email);
    let model = open(&mut h, TEST_FILE_NAME);
    assert_eq!(model.shares().len(), 3); // Remember about placeholder and internal link share
    // The internal link share comes first (after the PROPFIND), the
    // placeholder last.
    let share = model.shares()[1].clone();
    check_common(&model, &share, &d.email);
    assert_eq!(model.display_string(&share), "Test email (email)");
    assert_eq!(ShareModel::icon(&share), ShareIcon::Email);
    assert_eq!(model.shares()[0].share_type, st::INTERNAL_LINK);
    assert_eq!(model.shares()[2].share_type, st::PLACEHOLDER_LINK);
}

#[test]
fn test_model_user_share_data() {
    let (mut h, d) = setup();
    h.append(&d.user);
    let model = open(&mut h, TEST_FILE_NAME);
    assert_eq!(model.shares().len(), 3); // Remember about placeholder and internal link share
    let share = model.shares()[1].clone();
    check_common(&model, &share, &d.user);
    assert_eq!(ShareModel::icon(&share), ShareIcon::User);
    // Check correct user avatar
    assert_eq!(
        model.avatar_url(&share).unwrap(),
        format!(
            "{ACCOUNT_URL}/remote.php/dav/avatars/{}/64.png",
            d.user.share_with
        )
    );
}

#[test]
fn test_successful_create_shares() {
    let (mut h, d) = setup();
    h.append(&d.link);
    let mut model = open(&mut h, TEST_FILE_NAME);
    assert_eq!(h.share_count(), 1); // Check our test is working!
    assert_eq!(model.shares().len(), h.share_count() + 1); // Internal link share!
    h.shared_with_me_request_paths.clear();
    // Test if it gets added
    let ops = model.create_new_link_share();
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 2);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    // Test if it's the type we wanted
    assert_eq!(last(&model).share_type, st::LINK);
    // Do it again with a different type
    let sharee = Sharee::new("testsharee@nextcloud.com", "Test sharee", st::EMAIL);
    let ops = model.create_new_user_group_share(&sharee);
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 3);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    assert!(!h.shared_with_me_request_paths.is_empty());
    for p in &h.shared_with_me_request_paths {
        assert!(p.ends_with(TEST_FILE_NAME), "{p}");
    }
    assert_eq!(last(&model).share_type, st::EMAIL);
    // Confirm correct addition of share with password
    let password = "a pretty bad password but good thing it doesn't matter!";
    let ops = model.create_new_link_share_with_password(password);
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 4);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    let ops = model.create_new_user_group_share_with_password(&sharee, password);
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 5);
    assert_eq!(model.shares().len(), h.share_count() + 1);
}

#[test]
fn test_enforce_password_shares() {
    let (mut h, d) = setup();
    // Enforce passwords for shares in capabilities
    h.caps.public_link_enforce_password = true;
    h.caps.email_password_enforced = true;
    h.append(&d.link);
    let mut model = open(&mut h, TEST_FILE_NAME);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    // Confirm that the model requests a password
    let ops = model.create_new_link_share();
    run(&mut model, &mut h, ops);
    assert!(
        model
            .events
            .contains(&ModelEvent::RequestPasswordForLinkShare)
    );
    let sharee = Sharee::new("testsharee@nextcloud.com", "Test sharee", st::EMAIL);
    let ops = model.create_new_user_group_share(&sharee);
    assert!(ops.is_empty());
    assert_eq!(
        model
            .events
            .iter()
            .filter(|e| matches!(e, ModelEvent::RequestPasswordForEmailSharee(_)))
            .count(),
        1
    );
    // Test that the model data is correctly reporting that passwords are enforced
    let share = last(&model);
    assert!(model.password_enforced(&share));
    assert!(share.password_set);
}

#[test]
fn test_enforce_expire_date() {
    let (mut h, d) = setup();
    let internal_expire_days = 45;
    let public_expire_days = 30;
    let remote_expire_days = 25;
    h.caps.public_link_enforce_expire_date = true;
    h.caps.public_link_expire_date_days = public_expire_days;
    h.caps.internal_enforce_expire_date = true;
    h.caps.internal_expire_date_days = internal_expire_days;
    h.caps.remote_enforce_expire_date = true;
    h.caps.remote_expire_date_days = remote_expire_days;
    h.append(&d.link);
    h.append(&d.email);
    h.append(&d.remote);
    let model = open(&mut h, TEST_FILE_NAME);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    // Test that the model data is correctly reporting that expire dates
    // are enforced for all share types
    for share in model.shares() {
        let expect =
            share.share_type != st::PLACEHOLDER_LINK && share.share_type != st::INTERNAL_LINK;
        assert_eq!(model.expire_date_enforced(share), expect);
        let days = match share.share_type {
            st::INTERNAL_LINK | st::PLACEHOLDER_LINK => {
                assert_eq!(model.enforced_max_expire_date(share), None);
                continue;
            }
            st::USER | st::GROUP | st::TEAM | st::ROOM => internal_expire_days,
            st::LINK | st::EMAIL => public_expire_days,
            st::REMOTE => remote_expire_days,
            t => panic!("unexpected share type {t}"),
        };
        assert_eq!(
            model.enforced_max_expire_date(share),
            today().checked_add(jiff::Span::new().days(days)).ok()
        );
    }
}

#[test]
fn test_successful_delete_shares() {
    let (mut h, d) = setup();
    h.append(&d.link);
    let mut model = open(&mut h, TEST_FILE_NAME);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    let ops = model.create_new_link_share();
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 2);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    // Test if it gets deleted properly
    let id = last(&model).id;
    let ops = model.delete_share(&id);
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 1);
    assert_eq!(model.shares().len(), h.share_count() + 1);
}

#[test]
fn test_placeholder_link_share() {
    let (mut h, _) = setup();
    // Start with no shares; should show the placeholder link share
    let mut model = open(&mut h, TEST_FILE_NAME);
    assert!(model.initial_fetch_completed);
    assert_eq!(model.shares().len(), 2); // There should be a placeholder and internal link share now
    assert_eq!(last(&model).share_type, st::PLACEHOLDER_LINK);
    // Test adding a user group share -- we should still be showing a placeholder link share
    let sharee = Sharee::new("testsharee@nextcloud.com", "Test sharee", st::EMAIL);
    let ops = model.create_new_user_group_share(&sharee);
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 1);
    assert_eq!(model.shares().len(), h.share_count() + 2);
    assert!(
        model
            .shares()
            .iter()
            .any(|s| s.share_type == st::PLACEHOLDER_LINK)
    );
    // Now try adding a link share, which should remove the placeholder
    let ops = model.create_new_link_share();
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 2);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    assert!(
        !model
            .shares()
            .iter()
            .any(|s| s.share_type == st::PLACEHOLDER_LINK)
    );
    // Now delete the only link share, which should bring back the placeholder link share
    let id = last(&model).id;
    let ops = model.delete_share(&id);
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 1);
    assert_eq!(model.shares().len(), h.share_count() + 2);
    assert_eq!(last(&model).share_type, st::PLACEHOLDER_LINK);
}

#[test]
fn test_successful_toggle_allow_editing() {
    let (mut h, d) = setup();
    h.append(&d.link);
    let mut model = open(&mut h, TEST_FILE_NAME);
    let share = last(&model);
    assert_eq!(
        ShareModel::editing_allowed(&share),
        d.link.permissions & perm::UPDATE != 0
    );
    let ops = model.toggle_share_allow_editing(&share.id, false);
    assert!(model.permissions_change_in_progress);
    run(&mut model, &mut h, ops);
    assert!(!model.permissions_change_in_progress);
    assert!(!ShareModel::editing_allowed(&last(&model)));
}

#[test]
fn test_successful_password_set() {
    let (mut h, d) = setup();
    // This one has a pre-existing password
    h.append(&d.link);
    let mut model = open(&mut h, TEST_FILE_NAME);
    let id = last(&model).id;
    assert!(last(&model).password_set);
    let ops = model.toggle_share_password_protect(&id, false);
    run(&mut model, &mut h, ops);
    assert!(!last(&model).password_set);
    let password = "a pretty bad password but good thing it doesn't matter!";
    let ops = model.set_share_password(&id, password);
    run(&mut model, &mut h, ops);
    assert!(last(&model).password_set);
    // The model stores the recently set password.
    // We want to present the user with it in the UI while the model is alive
    assert_eq!(model.password(&last(&model)), Some(password));
}

#[test]
fn test_successful_expire_date_set() {
    let (mut h, d) = setup();
    // This one has a pre-existing expire date
    h.append(&d.link);
    let mut model = open(&mut h, TEST_FILE_NAME);
    let id = last(&model).id;
    assert!(last(&model).expire_date.is_some());
    // Disable expire date
    let ops = model.toggle_share_expiration_date(&id, false);
    run(&mut model, &mut h, ops);
    assert_eq!(last(&model).expire_date, None);
    // Set a new expire date
    let date = today().checked_add(jiff::Span::new().days(10)).unwrap();
    let ops = model.set_share_expire_date(&id, Some(date));
    run(&mut model, &mut h, ops);
    assert_eq!(last(&model).expire_date, Some(date));
    let date = today().checked_add(jiff::Span::new().days(20)).unwrap();
    let ops = model.set_share_expire_date(&id, Some(date));
    run(&mut model, &mut h, ops);
    assert_eq!(last(&model).expire_date, Some(date));
}

#[test]
fn test_successful_note_set() {
    let (mut h, d) = setup();
    // This one has a pre-existing note
    h.append(&d.link);
    let mut model = open(&mut h, TEST_FILE_NAME);
    let id = last(&model).id;
    assert!(!last(&model).note.is_empty());
    let ops = model.set_share_note(&id, "");
    run(&mut model, &mut h, ops);
    assert!(last(&model).note.is_empty());
    let note = "Don't forget to test everything!";
    let ops = model.set_share_note(&id, note);
    run(&mut model, &mut h, ops);
    assert_eq!(last(&model).note, note);
}

#[test]
fn test_successful_link_share_label_set() {
    let (mut h, d) = setup();
    h.append(&d.link);
    let mut model = open(&mut h, TEST_FILE_NAME);
    let id = last(&model).id;
    assert!(!last(&model).label.is_empty());
    let label = "New link share label!";
    let ops = model.set_link_share_label(&id, label);
    run(&mut model, &mut h, ops);
    assert_eq!(last(&model).label, label);
}

#[test]
fn test_sharees() {
    let (mut h, d) = setup();
    h.append(&d.link);
    h.append(&d.email);
    h.append(&d.user);
    let mut model = open(&mut h, TEST_FILE_NAME);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    assert_eq!(model.sharees().len(), 2); // Link shares don't have sharees
    let sharee = Sharee::new("testsharee@nextcloud.com", "Test sharee", st::EMAIL);
    let ops = model.create_new_user_group_share(&sharee);
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 4);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    assert_eq!(model.sharees().len(), 3);
    // Remove the user group share we just added
    let id = last(&model).id;
    let ops = model.delete_share(&id);
    run(&mut model, &mut h, ops);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    // Now check the sharee is gone
    assert_eq!(model.sharees().len(), 2);
}

#[test]
fn test_share_property_set_error() {
    let (mut h, d) = setup();
    // Serve a broken share definition from the server to force an error
    let mut broken = d.link.clone();
    broken.id = String::new();
    h.append(&broken);
    let mut model = open(&mut h, TEST_FILE_NAME);
    assert_eq!(model.shares().len(), h.share_count() + 1);
    // Reset the fake server to pretend like nothing is wrong there
    h.shares.clear();
    h.append(&d.link);
    // Now try changing a property of the share
    let id = last(&model).id;
    let ops = model.toggle_share_allow_editing(&id, false);
    run(&mut model, &mut h, ops);
    assert!(
        model
            .events
            .iter()
            .any(|e| matches!(e, ModelEvent::ServerError { code: 404, .. }))
    );
    // Specific signal for password set error
    let ops = model.set_share_password(&id, "a pretty bad password");
    run(&mut model, &mut h, ops);
    assert!(
        model
            .events
            .iter()
            .any(|e| matches!(e, ModelEvent::PasswordSetError { code: 404, .. }))
    );
    assert_eq!(model.password(&last(&model)), None);
}

#[test]
fn shared_with_me_owner_and_expiry() {
    let mut h = Helper::new();
    let model_info = h.info(TEST_FILE_NAME);
    let (mut model, _) = ShareModel::new(model_info, today());
    let in_three_days = today().checked_add(jiff::Span::new().days(3)).unwrap();
    let answer = answer_ok(json!([{
        "id": 7,
        "share_type": st::USER,
        "uid_owner": "alice",
        "displayname_owner": "Alice",
        "uid_file_owner": "alice",
        "share_with": DAV_USER,
        "share_with_displayname": DAV_USER,
        "expiration": expiration_string(in_three_days),
        "path": "/file.md",
        "permissions": 19,
    }]));
    model.on_reply(Tag::SharedWithMe, &answer);
    assert!(model.display_share_owner);
    assert_eq!(model.share_owner_display_name, "Alice");
    assert_eq!(model.share_owner_uid, "alice");
    assert_eq!(model.shared_with_me_expires_in_days, Some(3));
    h.reset_test_data();
}

#[test]
fn duplicate_display_names_show_the_user_id() {
    let mut h = Helper::new();
    let a = h.definition(st::USER, "bob1", "Bob", "", "", "");
    let b = h.definition(st::USER, "bob2", "Bob", "", "", "");
    let c = h.definition(st::USER, "carol", "Carol", "", "", "");
    h.append(&a);
    h.append(&b);
    h.append(&c);
    let model = open(&mut h, TEST_FILE_NAME);
    let names: Vec<String> = model
        .shares()
        .iter()
        .filter(|s| s.share_type == st::USER)
        .map(|s| model.display_string(s))
        .collect();
    assert_eq!(names, ["Bob (bob1)", "Bob (bob2)", "Carol"]);
}

#[test]
fn shares_of_other_owners_are_left_out() {
    let mut h = Helper::new();
    let mut d = h.definition(st::USER, "bob", "Bob", "", "", "");
    d.id = "9".to_owned();
    let mut v = d.to_json();
    v["uid_file_owner"] = json!("someone-else");
    h.shares.push(v);
    let model = open(&mut h, TEST_FILE_NAME);
    assert!(!model.shares().iter().any(|s| s.id == "9"));
}

#[test]
fn file_without_sharing_permission_is_not_fetched() {
    let mut h = Helper::new();
    let mut info = h.info(TEST_FILE_NAME);
    info.max_sharing_permissions = perm::READ;
    let (model, ops) = ShareModel::new(info, today());
    assert!(ops.is_empty());
    assert!(!model.can_share());
    h.reset_test_data();
}

#[test]
fn permission_modes() {
    let (mut h, d) = setup();
    h.append(&d.user);
    let mut model = open(&mut h, TEST_FILE_NAME);
    let id = model.shares()[1].id.clone();
    assert_eq!(
        ShareModel::permission_mode(&model.shares()[1]),
        PermissionMode::UploadAndEditing
    );
    for (mode, p) in [
        (PermissionMode::ViewOnly, perm::READ),
        (PermissionMode::FileDropOnly, perm::CREATE),
        (
            PermissionMode::UploadAndEditing,
            perm::READ | perm::CREATE | perm::UPDATE | perm::DELETE,
        ),
    ] {
        let ops = model.change_permission_mode(&id, mode);
        run(&mut model, &mut h, ops);
        let share = model.share(&id).unwrap();
        assert_eq!(share.permissions, p);
        assert_eq!(ShareModel::permission_mode(share), mode);
    }
    // The same mode again sends nothing.
    assert!(
        model
            .change_permission_mode(&id, PermissionMode::UploadAndEditing)
            .is_empty()
    );
}

#[test]
fn generated_passwords_have_every_kind_of_character() {
    for _ in 0..200 {
        let p = generate_password();
        assert!(p.chars().count() >= 24);
        assert!(p.chars().any(|c| c.is_ascii_lowercase()), "{p}");
        assert!(p.chars().any(|c| c.is_ascii_uppercase()), "{p}");
        assert!(p.chars().any(|c| c.is_ascii_digit()), "{p}");
        assert!(
            p.chars()
                .any(|c| r#"ªº\/|"'*+-_´¨{}·#$%&()=[]<>;:@~"#.contains(c)),
            "{p}"
        );
    }
}

#[test]
fn requests_encode_the_path() {
    let mut h = Helper::new();
    let mut info = h.info(TEST_FILE_NAME);
    info.share_path = "/Docs/a b&c.md".to_owned();
    let (_, ops) = ShareModel::new(info, today());
    assert_eq!(
        ops[0].path,
        format!("{OCS_SHARES}?path=%2FDocs%2Fa%20b%26c.md&reshares=true")
    );
    assert_eq!(
        ops[1].path,
        format!("{OCS_SHARES}?path=%2FDocs%2Fa%20b%26c.md&shared_with_me=true")
    );
    h.reset_test_data();
}

// ---- testsortedsharemodel ----

#[test]
fn test_correct_sort() {
    let mut h = Helper::new();
    let user_a = h.definition(st::USER, "user_a", "User A", "", "", "");
    let user_b = h.definition(st::USER, "user_b", "User B", "", "", "");
    let group_a = h.definition(st::GROUP, "group_a", "Group A", "", "", "");
    let group_b = h.definition(st::GROUP, "group_b", "Group B", "", "", "");
    let link_a = h.definition(st::LINK, "", "Link share label A", "", "", "");
    let link_b = h.definition(st::LINK, "", "Link share label B", "", "", "");
    let email_a = h.definition(
        st::EMAIL,
        "email_a@nextcloud.com",
        "email_a@nextcloud.com",
        "",
        "",
        "",
    );
    let email_b = h.definition(
        st::EMAIL,
        "email_b@nextcloud.com",
        "email_b@nextcloud.com",
        "",
        "",
        "",
    );
    let remote_a = h.definition(st::REMOTE, "remote_a", "Remote share A", "", "", "");
    let remote_b = h.definition(st::REMOTE, "remote_b", "Remote share B", "", "", "");
    let room_a = h.definition(st::ROOM, "room_a", "Room A", "", "", "");
    let room_b = h.definition(st::ROOM, "room_b", "Room B", "", "", "");
    // addAllTestShares (in a scrambled order)
    for d in [
        &room_b, &user_b, &link_b, &email_a, &group_b, &remote_a, &user_a, &room_a, &group_a,
        &link_a, &remote_b, &email_b,
    ] {
        h.append(d);
    }
    assert_eq!(h.share_count(), 12);
    let model = open(&mut h, TEST_FILE_NAME);
    assert_eq!(model.shares().len(), h.share_count() + 1); // Remember the internal link share!
    let sorted = model.sorted();
    assert_eq!(sorted.len(), model.shares().len());
    // Placeholder link shares always go first, followed by normal link
    // shares. For all other share types, we follow the Share::ShareType enum.
    let expected: Vec<(i32, String)> = [
        &link_a, &link_b, &user_a, &user_b, &group_a, &group_b, &email_a, &email_b, &remote_a,
        &remote_b, &room_a, &room_b,
    ]
    .iter()
    .map(|d| (d.share_type, d.id.clone()))
    .chain([(st::INTERNAL_LINK, INTERNAL_LINK_SHARE_ID.to_owned())])
    .collect();
    let got: Vec<(i32, String)> = sorted
        .iter()
        .map(|s| (s.share_type, s.id.clone()))
        .collect();
    assert_eq!(got, expected);
}

#[test]
fn placeholder_sorts_first() {
    let mut h = Helper::new();
    let user = h.definition(st::USER, "user_a", "User A", "", "", "");
    h.append(&user);
    let model = open(&mut h, TEST_FILE_NAME);
    let types: Vec<i32> = model.sorted().iter().map(|s| s.share_type).collect();
    assert_eq!(types, [st::PLACEHOLDER_LINK, st::USER, st::INTERNAL_LINK]);
}

// ---- testshareemodel ----

/// `FakeShareeDefinition` and the reply of the fake sharee search.
struct FakeSharees {
    map: serde_json::Map<String, Value>,
    always_return_errors: bool,
    num_lookup_search_param_set: usize,
}

impl FakeSharees {
    fn new() -> Self {
        Self {
            map: serde_json::Map::new(),
            always_return_errors: false,
            num_lookup_search_param_set: 0,
        }
    }

    fn append(&mut self, label: &str, share_with: &str, kind: i32) {
        let category = match kind {
            st::TEAM => "teams",
            st::EMAIL => "emails",
            st::REMOTE => "remotes",
            st::GROUP => "groups",
            st::ROOM => "rooms",
            st::USER => "users",
            _ => "invalid",
        };
        let entry = json!({
            "label": label,
            "value": {"shareWith": share_with, "shareType": kind, "shareWithAdditionalInfo": ""},
        });
        self.map
            .entry(category)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .unwrap()
            .push(entry);
    }

    /// `standardReplyPopulate()`: ALL OF THEM CONTAIN AN 'I'.
    fn standard() -> Self {
        let mut f = Self::new();
        f.append("Michael", "michael", st::USER);
        f.append("Liam", "liam", st::USER);
        f.append("Iqbal", "iqbal", st::USER);
        f.append("University", "university", st::GROUP);
        f.append(
            "test.email@nextcloud.com",
            "test.email@nextcloud.com",
            st::EMAIL,
        );
        f
    }

    /// `filteredSharees(searchString)`.
    fn filtered(&self, search: &str) -> serde_json::Map<String, Value> {
        if search.is_empty() {
            return self.map.clone();
        }
        let mut out = serde_json::Map::new();
        let mut exact = Vec::new();
        for (category, list) in &self.map {
            let filtered: Vec<Value> = list
                .as_array()
                .unwrap()
                .iter()
                .filter(|s| {
                    s["value"]["shareWith"]
                        .as_str()
                        .unwrap()
                        .to_lowercase()
                        .contains(&search.to_lowercase())
                })
                .cloned()
                .collect();
            exact.extend(
                filtered
                    .iter()
                    .filter(|s| s["value"]["shareWith"] == search)
                    .cloned(),
            );
            out.insert(category.clone(), Value::Array(filtered));
        }
        out.insert("exact".to_owned(), Value::Array(exact));
        out
    }

    fn count(&self, search: &str) -> usize {
        self.filtered(search)
            .values()
            .map(|v| v.as_array().unwrap().len())
            .sum()
    }

    fn handle(&mut self, op: &Op) -> Value {
        if self.always_return_errors {
            return answer_error(400, "Bad request");
        }
        assert!(op.path.starts_with(OCS_SHAREES));
        assert_eq!(op.method, "GET");
        if query_value(&op.path, "lookup").as_deref() == Some("true") {
            self.num_lookup_search_param_set += 1;
        }
        let search = query_value(&op.path, "search").unwrap_or_default();
        answer_ok(Value::Object(self.filtered(&search)))
    }
}

/// `setSearchString` and the rate limit's `fetch()`, answered.
fn search(model: &mut ShareeModel, fake: &mut FakeSharees, s: &str) -> Option<(i32, String)> {
    model.set_search_string(s);
    let op = model.fetch()?;
    assert!(model.fetch_ongoing);
    let answer = fake.handle(&op);
    model.on_reply(&answer)
}

#[test]
fn sharee_test_set_properties() {
    let mut model = ShareeModel::default();
    assert!(model.sharees().is_empty());
    model.share_item_is_folder = true;
    assert!(model.set_search_string("search string"));
    assert!(!model.set_search_string("search string"));
    assert_eq!(model.search_string(), "search string");
    let sharee = Sharee::new(
        "test.email@nextcloud.com",
        "test.email@nextcloud.com",
        st::EMAIL,
    );
    model.set_sharee_blocklist(vec![sharee.clone()]);
    assert_eq!(model.sharee_blocklist(), [sharee]);
    let op = model.fetch().unwrap();
    assert_eq!(
        op.path,
        format!(
            "{OCS_SHAREES}?search=search%20string&itemType=folder&page=1&perPage=50&lookup=false"
        )
    );
}

#[test]
fn sharee_test_fetch() {
    let mut fake = FakeSharees::standard();
    assert_eq!(fake.count("i"), 5);
    assert_eq!(fake.count("email"), 1);
    let mut model = ShareeModel::default();
    assert_eq!(search(&mut model, &mut fake, "i"), None);
    assert!(!model.fetch_ongoing);
    assert_eq!(model.sharees().len(), fake.count("i") + 1);
    assert_eq!(
        model.sharees().last().unwrap().kind,
        st::LOOKUP_SERVER_SEARCH
    );
    search(&mut model, &mut fake, "email");
    assert_eq!(model.sharees().len(), fake.count("email") + 1);
    assert_eq!(
        model.sharees().last().unwrap().kind,
        st::LOOKUP_SERVER_SEARCH
    );
}

#[test]
fn sharee_test_fetch_globally() {
    let mut fake = FakeSharees::standard();
    let mut model = ShareeModel::default();
    search(&mut model, &mut fake, "email");
    assert_eq!(model.sharees().len(), fake.count("email") + 1);
    assert_eq!(fake.num_lookup_search_param_set, 0);
    let op = model.search_globally().unwrap();
    assert_eq!(model.lookup_mode, LookupMode::GlobalSearch);
    let answer = fake.handle(&op);
    model.on_reply(&answer);
    assert_eq!(model.lookup_mode, LookupMode::LocalSearch);
    assert_eq!(model.sharees().len(), fake.count("email") + 1);
    assert_eq!(
        model.sharees().last().unwrap().kind,
        st::LOOKUP_SERVER_SEARCH_RESULTS
    );
    assert_eq!(fake.num_lookup_search_param_set, 1);
}

#[test]
fn sharee_test_data() {
    let mut fake = FakeSharees::new();
    fake.append(
        "test.email@nextcloud.com",
        "test.email@nextcloud.com",
        st::EMAIL,
    );
    let mut model = ShareeModel::default();
    search(&mut model, &mut fake, "i");
    assert_eq!(model.sharees().len(), fake.count("i") + 1);
    let sharee = &model.sharees()[0];
    let expected = Sharee::new(
        "test.email@nextcloud.com",
        "test.email@nextcloud.com",
        st::EMAIL,
    );
    assert_eq!(sharee, &expected);
    assert_eq!(sharee.format(), "test.email@nextcloud.com (email)");
    assert_eq!(
        sharee.auto_completer_string_match(),
        "test.email@nextcloud.com (test.email@nextcloud.com)"
    );
}

#[test]
fn sharee_test_blocklist() {
    let mut fake = FakeSharees::standard();
    let mut model = ShareeModel::default();
    let email = Sharee::new(
        "test.email@nextcloud.com",
        "test.email@nextcloud.com",
        st::EMAIL,
    );
    model.set_sharee_blocklist(vec![email.clone()]);
    search(&mut model, &mut fake, "i");
    assert_eq!(model.sharees().len(), fake.count("i") - 1 + 1);
    assert_eq!(
        model.sharees().last().unwrap().kind,
        st::LOOKUP_SERVER_SEARCH
    );
    let michael = Sharee::new("michael", "Michael", st::USER);
    model.set_sharee_blocklist(vec![email, michael]);
    assert_eq!(model.sharees().len(), fake.count("i") - 2 + 1);
    assert_eq!(
        model.sharees().last().unwrap().kind,
        st::LOOKUP_SERVER_SEARCH
    );
}

#[test]
fn sharee_test_server_error() {
    let mut fake = FakeSharees::new();
    fake.always_return_errors = true;
    let mut model = ShareeModel::default();
    let e = search(&mut model, &mut fake, "i");
    assert_eq!(e.map(|(c, _)| c), Some(400));
    assert!(!model.fetch_ongoing);
}

#[test]
fn sharee_additional_info() {
    let s = parse_sharee(&json!({
        "label": "Bob",
        "value": {"shareWith": "bob", "shareType": 0, "shareWithAdditionalInfo": "bob@example.com"},
    }));
    assert_eq!(s.display_name, "Bob (bob@example.com)");
    assert_eq!(s.kind, st::USER);
    assert_eq!(s.format(), "Bob (bob@example.com)");
    assert_eq!(Sharee::new("g", "Team", st::TEAM).format(), "Team (team)");
    assert_eq!(Sharee::new("g", "R", st::ROOM).format(), "R (conversation)");
    assert_eq!(Sharee::new("g", "F", st::REMOTE).format(), "F (remote)");
    assert_eq!(Sharee::new("g", "G", st::GROUP).format(), "G (group)");
}

#[test]
fn empty_search_does_not_fetch() {
    let mut model = ShareeModel::default();
    assert!(model.fetch().is_none());
    assert!(!model.fetch_ongoing);
}

/// `ShareManager::createE2EeShareJob` / `slotDeleteE2EeShare`: sharing an
/// encrypted top-level folder first updates its metadata (an event for the
/// engine), then the share is created or deleted.
#[test]
fn e2ee_top_level_folder_share_updates_the_metadata_first() {
    let (mut h, _) = setup();
    let mut info = h.info(TEST_FILE_NAME);
    info.shared_item_type = SharedItemType::EncryptedTopLevelFolder;
    let (mut model, ops) = ShareModel::new(info, today());
    run(&mut model, &mut h, ops);
    assert!(model.is_secure_file_drop_supported_folder());
    model.events.clear();
    let sharee = Sharee::new("bob", "Bob", st::USER);
    assert!(model.create_new_user_group_share(&sharee).is_empty());
    let then = match model.events.pop() {
        Some(ModelEvent::E2eeFolderUser { user, remove, then }) => {
            assert_eq!(user, "bob");
            assert!(!remove);
            then
        }
        e => panic!("expected the metadata step, got {e:?}"),
    };
    assert_eq!(h.share_count(), 0);
    let ops = model.after_e2ee_folder_user(then);
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 1);
    let id = model
        .shares()
        .iter()
        .find(|s| s.share_type == st::USER)
        .map(|s| s.id.clone())
        .expect("the user share");
    assert!(model.delete_share(&id).is_empty());
    let then = match model.events.pop() {
        Some(ModelEvent::E2eeFolderUser { user, remove, then }) => {
            assert_eq!(user, "bob");
            assert!(remove);
            then
        }
        e => panic!("expected the metadata step, got {e:?}"),
    };
    let ops = model.after_e2ee_folder_user(then);
    run(&mut model, &mut h, ops);
    assert_eq!(h.share_count(), 0);
}

/// A 1.x encrypted folder (`_isShareDisabledEncryptedFolder`) or a nested
/// encrypted folder cannot be shared with users.
#[test]
fn e2ee_folder_without_v2_metadata_is_not_shared() {
    let (h, _) = setup();
    let mut info = h.info(TEST_FILE_NAME);
    info.shared_item_type = SharedItemType::EncryptedTopLevelFolder;
    info.share_disabled_encrypted_folder = true;
    let (model, _) = ShareModel::new(info, today());
    assert!(!model.is_secure_file_drop_supported_folder());
    let mut info = h.info(TEST_FILE_NAME);
    info.shared_item_type = SharedItemType::EncryptedFolder;
    let (model, _) = ShareModel::new(info, today());
    assert!(!model.is_secure_file_drop_supported_folder());
}
