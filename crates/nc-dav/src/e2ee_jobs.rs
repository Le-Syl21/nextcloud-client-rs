// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `clientsideencryptionjobs.cpp` and the key requests of
//! `clientsideencryption.cpp`: the OCS API of the end_to_end_encryption
//! server app (docs/e2ee-plan.md §3.6).
//!
//! The jobs return the HTTP status code (0 for a transport failure) the
//! way upstream's `finished()` reads `HttpStatusCodeAttribute`. The stale
//! lock handling of `LockEncryptFolderApiJob::start` (the journal's
//! `e2EeLockedFolders`) is left to the caller, which owns the journal and
//! the private key.

use http::{HeaderMap, HeaderName, HeaderValue, Method};
use log::{debug, warn};
use serde_json::Value;

use crate::account::{Account, to_percent_encoding};
use crate::jobs::{JobOptions, account_request, json_api};
use crate::{Body, Reply};

const LOG: &str = "nextcloud.sync.networkjob.clientsideencrypt";

/// `X-NC-E2EE-SIGNATURE`.
pub const SIGNATURE_HEADER: &str = "X-NC-E2EE-SIGNATURE";

/// `e2eeBaseUrl(account)`: `v2` from capability api-version 2.0 on.
pub fn e2ee_base_url(account: &Account) -> String {
    let v = if account.capabilities().client_side_encryption_version() >= 2.0 {
        "v2"
    } else {
        "v1"
    };
    format!("ocs/v2.php/apps/end_to_end_encryption/api/{v}/")
}

fn is_v2(account: &Account) -> bool {
    account.capabilities().client_side_encryption_version() >= 2.0
}

fn headers(pairs: &[(&'static str, &[u8])]) -> HeaderMap {
    let mut map = HeaderMap::new();
    map.insert(
        HeaderName::from_static("ocs-apirequest"),
        HeaderValue::from_static("true"),
    );
    for (k, v) in pairs {
        if let Ok(v) = HeaderValue::from_bytes(v) {
            map.insert(
                HeaderName::from_bytes(k.as_bytes()).expect("header name"),
                v,
            );
        }
    }
    map
}

/// `QByteArray("key=") + QUrl::toPercentEncoding(value)`.
fn form_bytes(key: &str, value: &[u8]) -> Vec<u8> {
    let encoded = percent_encoding::percent_encode(value, crate::account::TO_PERCENT_ENCODING);
    format!("{key}={encoded}").into_bytes()
}

fn form(key: &str, value: &[u8]) -> Body {
    Body::from(form_bytes(key, value))
}

fn form_headers(mut map: HeaderMap) -> HeaderMap {
    map.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    map
}

fn ocs_data(reply: &Reply) -> Value {
    serde_json::from_slice::<Value>(&reply.body)
        .ok()
        .and_then(|v| v.pointer("/ocs/data").cloned())
        .unwrap_or(Value::Null)
}

fn status(reply: &Reply) -> u16 {
    reply.http_status
}

/// The result of a job that failed: HTTP status (0 without one) and
/// `errorString()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct E2eeJobError {
    pub code: u16,
    pub message: String,
}

impl E2eeJobError {
    fn from_reply(reply: &Reply) -> Self {
        Self {
            code: reply.http_status,
            message: reply.error_string(),
        }
    }
}

impl std::fmt::Display for E2eeJobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

/// The metadata of a folder as returned by `GetMetadataApiJob`.
#[derive(Clone, Debug, Default)]
pub struct FetchedMetadata {
    /// The whole OCS answer (what `FolderMetadata` takes).
    pub json: Vec<u8>,
    /// `X-NC-E2EE-SIGNATURE` (empty for 1.x).
    pub signature: Vec<u8>,
}

/// `GetMetadataApiJob`: `GET meta-data/<fileId>`.
pub async fn get_metadata(
    account: &Account,
    file_id: &str,
    opts: &JobOptions,
) -> Result<FetchedMetadata, E2eeJobError> {
    debug!(target: LOG, "Requesting the metadata for the fileId {file_id} as encrypted");
    let path = format!("{}meta-data/{file_id}", e2ee_base_url(account));
    let reply = account_request(
        account,
        Method::GET,
        &path,
        "format=json",
        headers(&[]),
        Body::empty(),
        opts,
    )
    .await;
    if status(&reply) != 200 {
        warn!(target: LOG, "error requesting the metadata {path} {} {}", reply.error_string(), reply.http_status);
        return Err(E2eeJobError::from_reply(&reply));
    }
    let signature = reply.raw_header(SIGNATURE_HEADER).to_vec();
    Ok(FetchedMetadata {
        json: reply.body.to_vec(),
        signature,
    })
}

fn token_query(account: &Account, token: &str) -> (String, Option<Vec<u8>>) {
    if is_v2(account) {
        ("format=json".to_owned(), Some(token.as_bytes().to_vec()))
    } else {
        (
            format!("format=json&e2e-token={}", to_percent_encoding(token)),
            None,
        )
    }
}

async fn send_metadata(
    account: &Account,
    verb: Method,
    file_id: &str,
    token: &str,
    metadata: &str,
    signature: &str,
    opts: &JobOptions,
) -> Result<(), E2eeJobError> {
    let mut pairs: Vec<(&'static str, &[u8])> = Vec::new();
    if is_v2(account) {
        if signature.is_empty() {
            warn!(target: LOG, "empty signature for {file_id}");
        } else {
            pairs.push((SIGNATURE_HEADER, signature.as_bytes()));
        }
    }
    let (query, header_token) = token_query(account, token);
    if let Some(t) = &header_token {
        pairs.push(("e2e-token", t));
    }
    let path = format!("{}meta-data/{file_id}", e2ee_base_url(account));
    let reply = account_request(
        account,
        verb,
        &path,
        &query,
        form_headers(headers(&pairs)),
        form("metaData", metadata.as_bytes()),
        opts,
    )
    .await;
    if status(&reply) != 200 {
        warn!(target: LOG, "error sending the metadata {path} {} {}", reply.error_string(), reply.http_status);
        return Err(E2eeJobError::from_reply(&reply));
    }
    Ok(())
}

/// `StoreMetaDataApiJob`: `POST meta-data/<fileId>` (first metadata).
pub async fn store_metadata(
    account: &Account,
    file_id: &str,
    token: &str,
    metadata: &str,
    signature: &str,
    opts: &JobOptions,
) -> Result<(), E2eeJobError> {
    send_metadata(
        account,
        Method::POST,
        file_id,
        token,
        metadata,
        signature,
        opts,
    )
    .await
}

/// `UpdateMetadataApiJob`: `PUT meta-data/<fileId>`.
pub async fn update_metadata(
    account: &Account,
    file_id: &str,
    token: &str,
    metadata: &str,
    signature: &str,
    opts: &JobOptions,
) -> Result<(), E2eeJobError> {
    send_metadata(
        account,
        Method::PUT,
        file_id,
        token,
        metadata,
        signature,
        opts,
    )
    .await
}

/// `DeleteMetadataApiJob`: `DELETE meta-data/<fileId>`.
pub async fn delete_metadata(
    account: &Account,
    file_id: &str,
    token: &str,
    opts: &JobOptions,
) -> Result<(), E2eeJobError> {
    let path = format!("{}meta-data/{file_id}", e2ee_base_url(account));
    let reply = account_request(
        account,
        Method::DELETE,
        &path,
        "",
        headers(&[("e2e-token", token.as_bytes())]),
        Body::empty(),
        opts,
    )
    .await;
    if status(&reply) != 200 {
        warn!(target: LOG, "error removing metadata for {path} {} {}", reply.error_string(), reply.http_status);
        return Err(E2eeJobError::from_reply(&reply));
    }
    Ok(())
}

/// `LockEncryptFolderApiJob` (the request): `POST lock/<fileId>`, with
/// `X-NC-E2EE-COUNTER` on v2 when `counter > 0`. Returns the e2e token.
pub async fn lock_folder(
    account: &Account,
    file_id: &str,
    counter: u64,
    opts: &JobOptions,
) -> Result<String, E2eeJobError> {
    let counter_s = counter.to_string();
    let mut pairs: Vec<(&'static str, &[u8])> = Vec::new();
    if is_v2(account) && counter > 0 {
        pairs.push(("X-NC-E2EE-COUNTER", counter_s.as_bytes()));
    }
    let path = format!("{}lock/{file_id}", e2ee_base_url(account));
    let reply = account_request(
        account,
        Method::POST,
        &path,
        "format=json",
        headers(&pairs),
        Body::empty(),
        opts,
    )
    .await;
    if status(&reply) != 200 {
        warn!(target: LOG, "lock folder finished with code {} {} for: {path}", reply.http_status, reply.error_string());
        return Err(E2eeJobError::from_reply(&reply));
    }
    let data = ocs_data(&reply);
    // toVariantMap()…["e2e-token"].toByteArray()
    let token = match &data["e2e-token"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    };
    Ok(token)
}

/// `UnlockEncryptFolderApiJob`: `DELETE lock/<fileId>` (`?abort=true` to
/// roll the metadata back). Returns the HTTP status (200 on success; any
/// non-zero status means the journal's stale token must be dropped).
pub async fn unlock_folder(
    account: &Account,
    file_id: &str,
    token: &str,
    rollback: bool,
    opts: &JobOptions,
) -> u16 {
    let path = format!("{}lock/{file_id}", e2ee_base_url(account));
    let query = if rollback { "abort=true" } else { "" };
    let reply = account_request(
        account,
        Method::DELETE,
        &path,
        query,
        headers(&[("e2e-token", token.as_bytes())]),
        Body::empty(),
        opts,
    )
    .await;
    debug!(target: LOG, "unlock folder finished with code {} for: {path}", reply.http_status);
    if reply.http_status != 200 {
        warn!(target: LOG, "error unlocking file {path} {} {}", reply.error_string(), reply.http_status);
    }
    reply.http_status
}

/// `SetEncryptionFlagApiJob`: `PUT` (set) or `DELETE` (clear)
/// `encrypted/<fileId>`.
pub async fn set_encryption_flag(
    account: &Account,
    file_id: &str,
    set: bool,
    opts: &JobOptions,
) -> Result<(), E2eeJobError> {
    let path = format!("{}encrypted/{file_id}", e2ee_base_url(account));
    let verb = if set { Method::PUT } else { Method::DELETE };
    let reply = account_request(account, verb, &path, "", headers(&[]), Body::empty(), opts).await;
    if status(&reply) != 200 {
        warn!(target: LOG, "Setting the encrypted flag failed with {path} {} {}", reply.error_string(), reply.http_status);
        return Err(E2eeJobError::from_reply(&reply));
    }
    Ok(())
}

/// A key request's answer: the OCS/HTTP status and the value found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyReply {
    pub status: i32,
    pub value: Option<String>,
}

async fn get_key(account: &Account, key_type: &str, pointer: &str, opts: &JobOptions) -> KeyReply {
    let path = format!("{}{key_type}", e2ee_base_url(account));
    let (json, status, _) = json_api(account, &path, opts).await;
    let value = json
        .as_ref()
        .and_then(|j| j.pointer(pointer))
        .and_then(Value::as_str)
        .map(str::to_owned);
    KeyReply { status, value }
}

/// `getPublicKeyFromServer`: `GET public-key`, the account's certificate.
pub async fn get_own_certificate(account: &Account, opts: &JobOptions) -> KeyReply {
    let user = account.dav_user().replace('~', "~0").replace('/', "~1");
    get_key(
        account,
        "public-key",
        &format!("/ocs/data/public-keys/{user}"),
        opts,
    )
    .await
}

/// `getUsersPublicKeyFromServer(userIds)`: `GET public-key?users=[…]`.
/// Returns the status and the certificates found for the asked users.
pub async fn get_users_certificates(
    account: &Account,
    user_ids: &[String],
    opts: &JobOptions,
) -> (i32, Vec<(String, String)>) {
    let users = serde_json::to_string(user_ids).unwrap_or_default();
    // `addQueryItem("users", json.toPercentEncoding())` then the job adds
    // format=json.
    let path = format!(
        "{}public-key?users={}",
        e2ee_base_url(account),
        to_percent_encoding(&users)
    );
    let (json, status, _) = json_api(account, &path, opts).await;
    let mut out = Vec::new();
    if status == 200
        && let Some(keys) = json
            .as_ref()
            .and_then(|j| j.pointer("/ocs/data/public-keys"))
            .and_then(Value::as_object)
    {
        for (user, pem) in keys {
            if user_ids.contains(user)
                && let Some(pem) = pem.as_str()
            {
                out.push((user.clone(), pem.to_owned()));
            }
        }
    }
    (status, out)
}

/// `getPrivateKeyFromServer`: `GET private-key`, the encrypted key.
pub async fn get_private_key(account: &Account, opts: &JobOptions) -> KeyReply {
    get_key(account, "private-key", "/ocs/data/private-key", opts).await
}

/// `fetchAndValidatePublicKeyFromServer`: `GET server-key`.
pub async fn get_server_key(account: &Account, opts: &JobOptions) -> KeyReply {
    get_key(account, "server-key", "/ocs/data/public-key", opts).await
}

/// `checkUserKeyOnServer(keyType)`: whether `GET <keyType>` answers 200.
pub async fn key_exists_on_server(account: &Account, key_type: &str, opts: &JobOptions) -> bool {
    let path = format!("{}{key_type}", e2ee_base_url(account));
    json_api(account, &path, opts).await.1 == 200
}

/// `SignPublicKeyApiJob`: `POST public-key` with `csr=`. Returns the HTTP
/// status and the signed certificate (`ocs.data.public-key`).
pub async fn sign_public_key(account: &Account, csr: &str, opts: &JobOptions) -> KeyReply {
    let path = format!("{}public-key", e2ee_base_url(account));
    let reply = account_request(
        account,
        Method::POST,
        &path,
        "format=json",
        form_headers(headers(&[])),
        form("csr", csr.as_bytes()),
        opts,
    )
    .await;
    let value = ocs_data(&reply)["public-key"].as_str().map(str::to_owned);
    KeyReply {
        status: i32::from(reply.http_status),
        value,
    }
}

/// `StorePrivateKeyApiJob`: `POST private-key` with `privateKey=`. Upstream
/// sends no content type (Qt then labels the body
/// `application/x-www-form-urlencoded` itself).
pub async fn store_private_key(
    account: &Account,
    encrypted_private_key: &str,
    opts: &JobOptions,
) -> i32 {
    let path = format!("{}private-key", e2ee_base_url(account));
    let reply = account_request(
        account,
        Method::POST,
        &path,
        "format=json",
        form_headers(headers(&[])),
        form("privateKey", encrypted_private_key.as_bytes()),
        opts,
    )
    .await;
    if reply.http_status != 200 {
        warn!(target: "nextcloud.sync.networkjob.storeprivatekey", "Sending private key ended with {path} {} {}", reply.error_string(), reply.http_status);
    }
    i32::from(reply.http_status)
}

/// `DELETE private-key` / `DELETE public-key` (the "reset E2EE" of the
/// account settings, `ClientSideEncryption::forgetSensitiveData` keeps
/// the server keys; the server app's web UI and this call remove them).
pub async fn delete_key_on_server(account: &Account, key_type: &str, opts: &JobOptions) -> u16 {
    let path = format!("{}{key_type}", e2ee_base_url(account));
    account_request(
        account,
        Method::DELETE,
        &path,
        "format=json",
        headers(&[]),
        Body::empty(),
        opts,
    )
    .await
    .http_status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_body_is_percent_encoded_like_qt() {
        // QUrl::toPercentEncoding keeps only unreserved characters.
        let body = form_bytes("metaData", b"{\"a\": \"b+c/d=\"}\n");
        assert_eq!(
            &body[..],
            b"metaData=%7B%22a%22%3A%20%22b%2Bc%2Fd%3D%22%7D%0A"
        );
    }
}
