// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `FolderMetadata` (`foldermetadata.cpp`) and `RootEncryptedFolderInfo`:
//! the encrypted metadata of one end-to-end encrypted folder, versions 1.0
//! to 2.1 (docs/e2ee-plan.md §3.4–3.5).
//!
//! Upstream builds the object asynchronously (a nested v2 folder first
//! fetches its top-level folder's metadata). Here the caller does that
//! fetch and passes the result in [`RootEncryptedFolderInfo`], see
//! [`RootEncryptedFolderInfo::apply_fetched_root`]; everything else runs
//! synchronously in the constructors.
//!
//! JSON values are read with `QJsonValue` semantics (a missing or mistyped
//! value reads as empty) and written with [`crate::qjson`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use log::{debug, warn};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::helper::{
    b64, decrypt_string_symmetric, decrypt_then_ungzip_data, encrypt_string_symmetric, from_b64,
    generate_random, gzip_then_encrypt_data, to_hex,
};
use crate::keys::{Certificate, PrivateKey, decrypt_string_asymmetric, encrypt_string_asymmetric};
use crate::{cms, qjson};

const LOG: &str = "nextcloud.sync.clientsideencryption.metadata";

const METADATA_KEY_SIZE: usize = 16;

/// The account's E2EE identity (`ClientSideEncryption` state for software
/// keys): mnemonic, certificate, private key.
#[derive(Clone, Debug)]
pub struct E2eKeys {
    /// The 12 words, as entered or generated (spaces kept).
    pub mnemonic: Zeroizing<String>,
    /// The user's certificate, signed by the server.
    pub certificate: Certificate,
    /// The matching private key.
    pub private_key: PrivateKey,
}

impl E2eKeys {
    /// `sha256Fingerprint()` of the certificate.
    pub fn certificate_fingerprint(&self) -> String {
        self.certificate.sha256_fingerprint()
    }
}

/// What `FolderMetadata` reads from the account.
#[derive(Clone, Debug)]
pub struct E2eContext {
    /// `Account::davUser()`.
    pub dav_user: String,
    /// `Capabilities::clientSideEncryptionVersion()`.
    pub api_version: f64,
    /// `Account::e2e()` when it is initialized (`isInitialized()`).
    pub keys: Option<Arc<E2eKeys>>,
    /// `Account::shouldSkipE2eeMetadataChecksumValidation()`.
    pub skip_checksum_validation: bool,
}

impl E2eContext {
    fn keys(&self) -> Option<&E2eKeys> {
        let keys = self.keys.as_deref();
        if keys.is_none() {
            warn!(target: LOG, "end-to-end encryption is disabled");
        }
        keys
    }

    /// `latestSupportedMetadataVersion()`.
    pub fn latest_supported_metadata_version(&self) -> MetadataVersion {
        MetadataVersion::from_api_version(self.api_version)
    }
}

/// `FolderMetadata::MetadataVersion`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MetadataVersion {
    /// No or unknown version.
    VersionUndefined = -1,
    /// 1.0 and 1.1.
    Version1 = 0,
    /// 1.2.
    Version1_2 = 1,
    /// 2.0.
    Version2_0 = 2,
    /// 2.1.
    Version2_1 = 3,
}

impl MetadataVersion {
    /// `fromItemEncryptionStatusToMedataVersion(fromEndToEndEncryptionApiVersion(v))`:
    /// 2.x is written as 2.0 layout, 1.2, 1.0, or nothing.
    pub fn from_api_version(version: f64) -> Self {
        if version >= 2.0 {
            Self::Version2_0
        } else if version >= 1.2 {
            Self::Version1_2
        } else if version >= 1.0 {
            Self::Version1
        } else {
            Self::VersionUndefined
        }
    }

    /// `fromMedataVersionToItemEncryptionStatus`, as the journal's
    /// `isE2eEncrypted` value: 0 not encrypted, 1 encrypted (1.0),
    /// 2 migrated to 1.2, 3 migrated to 2.0 (2.0 and 2.1).
    pub fn item_encryption_status(self) -> i32 {
        match self {
            Self::Version2_1 | Self::Version2_0 => 3,
            Self::Version1_2 => 2,
            Self::Version1 => 1,
            Self::VersionUndefined => 0,
        }
    }
}

/// `FolderMetadata::FolderType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderType {
    /// A folder inside an encrypted folder.
    Nested,
    /// A top-level encrypted folder (v2 keeps the keys and users there).
    Root,
}

/// `FolderMetadata::EncryptedFile`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EncryptedFile {
    /// File key (16 bytes).
    pub encryption_key: Vec<u8>,
    /// MIME type; empty or `httpd/unix-directory` for folders.
    pub mimetype: String,
    /// IV / nonce (16 bytes).
    pub initialization_vector: Vec<u8>,
    /// GCM tag of the encrypted file.
    pub authentication_tag: Vec<u8>,
    /// The name on the server (32 hex digits).
    pub encrypted_filename: String,
    /// The real name.
    pub original_filename: String,
}

impl EncryptedFile {
    /// `isDirectory()`.
    pub fn is_directory(&self) -> bool {
        self.mimetype.is_empty()
            || self.mimetype == "inode/directory"
            || self.mimetype == "httpd/unix-directory"
    }
}

/// `RootEncryptedFolderInfo`: where the top-level encrypted folder is and
/// the keys taken from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootEncryptedFolderInfo {
    /// `/` for the top-level folder itself, else its path.
    pub path: String,
    /// Key for writing (a new key after a user change).
    pub binary_key_for_encryption: Vec<u8>,
    /// Key for reading.
    pub binary_key_for_decryption: Vec<u8>,
    /// SHA-256 hex of every metadata key the folder ever had.
    pub key_checksums: BTreeSet<String>,
    /// Counter of the root metadata.
    pub counter: u64,
}

impl Default for RootEncryptedFolderInfo {
    fn default() -> Self {
        Self::make_default()
    }
}

impl RootEncryptedFolderInfo {
    /// `RootEncryptedFolderInfo(remotePath)`.
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            binary_key_for_encryption: Vec::new(),
            binary_key_for_decryption: Vec::new(),
            key_checksums: BTreeSet::new(),
            counter: 0,
        }
    }

    /// `makeDefault()`: the folder is its own root.
    pub fn make_default() -> Self {
        Self::new("/")
    }

    /// `createRootPath(currentPath, topLevelPath)`.
    pub fn create_root_path(current_path: &str, top_level_path: &str) -> String {
        let cur = current_path.strip_prefix('/').unwrap_or(current_path);
        let top = top_level_path.strip_prefix('/').unwrap_or(top_level_path);
        if cur == top {
            "/".to_owned()
        } else {
            top_level_path.to_owned()
        }
    }

    /// `keysSet()`.
    pub fn keys_set(&self) -> bool {
        !self.binary_key_for_encryption.is_empty()
            && !self.binary_key_for_decryption.is_empty()
            && !self.key_checksums.is_empty()
    }

    /// A nested folder needs its root's metadata before it can be set up
    /// (`!_isRootEncryptedFolder && !keysSet() && !path.isEmpty()`).
    pub fn needs_root_fetch(&self, folder_type: FolderType) -> bool {
        folder_type == FolderType::Nested && !self.keys_set() && !self.path.is_empty()
    }

    /// `slotRootE2eeFolderMetadataReceived`: takes the keys of the fetched
    /// root metadata (`None` when the fetch failed) for a nested folder
    /// whose own metadata is `nested_metadata`.
    pub fn apply_fetched_root(&mut self, root: Option<&FolderMetadata>, nested_metadata: &[u8]) {
        let Some(root) = root.filter(|r| r.is_valid() && r.is_version2_and_up()) else {
            return;
        };
        self.binary_key_for_encryption = root.binary_metadata_key_for_encryption().to_vec();
        if FolderMetadata::setup_version_from_existing_metadata(nested_metadata)
            < MetadataVersion::Version2_0
        {
            return;
        }
        self.binary_key_for_decryption = root.binary_metadata_key_for_decryption().to_vec();
        self.key_checksums = root.key_checksums().clone();
    }
}

#[derive(Clone, Debug)]
struct UserWithFolderAccess {
    user_id: String,
    certificate_pem: String,
    encrypted_metadata_key: String,
}

#[derive(Clone, Debug)]
struct FileDropEntry {
    encrypted_filename: String,
    cipher_text: String,
    nonce: Vec<u8>,
    authentication_tag: Vec<u8>,
    decrypted_filedrop_key: Option<Zeroizing<Vec<u8>>>,
}

/// `FolderMetadata`.
#[derive(Clone, Debug)]
pub struct FolderMetadata {
    ctx: E2eContext,
    initial_metadata: Vec<u8>,
    is_root_encrypted_folder: bool,
    binary_metadata_key_for_encryption: Zeroizing<Vec<u8>>,
    binary_metadata_key_for_decryption: Zeroizing<Vec<u8>>,
    metadata_nonce: Vec<u8>,
    key_checksums: BTreeSet<String>,
    file_drop: Map<String, Value>,
    file_drop_from_server: Map<String, Value>,
    // Users in insertion order of their ids (QHash order is unspecified
    // upstream; any order is valid).
    folder_users: BTreeMap<String, UserWithFolderAccess>,
    counter: u64,
    existing_metadata_version: MetadataVersion,
    encrypted_metadata_version: MetadataVersion,
    metadata_signature: String,
    initial_signature: Vec<u8>,
    files: Vec<EncryptedFile>,
    file_drop_entries: Vec<FileDropEntry>,
    is_metadata_valid: bool,
    error_reported: bool,
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn o<'a>(v: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    v.get(key).and_then(Value::as_object)
}

fn metadata_string_from_ocs_document(doc: &Value) -> String {
    doc.pointer("/ocs/data/meta-data")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn parse(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

/// `calcSha256` as lowercase hex.
fn calc_sha256(data: &[u8]) -> String {
    to_hex(&Sha256::digest(data))
}

impl FolderMetadata {
    fn blank(ctx: E2eContext, folder_type: FolderType) -> Self {
        Self {
            ctx,
            initial_metadata: Vec::new(),
            is_root_encrypted_folder: folder_type == FolderType::Root,
            binary_metadata_key_for_encryption: Zeroizing::new(Vec::new()),
            binary_metadata_key_for_decryption: Zeroizing::new(Vec::new()),
            metadata_nonce: Vec::new(),
            key_checksums: BTreeSet::new(),
            file_drop: Map::new(),
            file_drop_from_server: Map::new(),
            folder_users: BTreeMap::new(),
            counter: 0,
            existing_metadata_version: MetadataVersion::VersionUndefined,
            encrypted_metadata_version: MetadataVersion::VersionUndefined,
            metadata_signature: String::new(),
            initial_signature: Vec::new(),
            files: Vec::new(),
            file_drop_entries: Vec::new(),
            is_metadata_valid: false,
            error_reported: false,
        }
    }

    /// `FolderMetadata(account, remoteFolderRoot, folderType)`: new, empty
    /// metadata (`initEmptyMetadata`).
    pub fn new_empty(ctx: E2eContext, folder_type: FolderType) -> Self {
        let mut m = Self::blank(ctx, folder_type);
        m.init_empty_metadata();
        m
    }

    /// `FolderMetadata(account, remoteFolderRoot, metadata, rootInfo,
    /// signature, folderType)`: `metadata` is the whole OCS answer of the
    /// GET (or empty for a folder without metadata), `signature` the
    /// `X-NC-E2EE-SIGNATURE` header. For a nested folder,
    /// [`RootEncryptedFolderInfo::apply_fetched_root`] must have run when
    /// [`RootEncryptedFolderInfo::needs_root_fetch`] said so.
    pub fn from_existing(
        ctx: E2eContext,
        metadata: &[u8],
        root_info: &RootEncryptedFolderInfo,
        signature: &[u8],
        folder_type: FolderType,
    ) -> Self {
        let mut m = Self::blank(ctx, folder_type);
        debug_assert_eq!(m.is_root_encrypted_folder, root_info.path == "/");
        m.initial_metadata = metadata.to_vec();
        m.binary_metadata_key_for_encryption =
            Zeroizing::new(root_info.binary_key_for_encryption.clone());
        m.binary_metadata_key_for_decryption =
            Zeroizing::new(root_info.binary_key_for_decryption.clone());
        m.key_checksums = root_info.key_checksums.clone();
        m.initial_signature = signature.to_vec();
        m.existing_metadata_version = Self::setup_version_from_existing_metadata(metadata);
        m.init_metadata();
        m
    }

    fn report_error(&mut self) {
        self.error_reported = true;
    }

    /// Whether an `E2EeError_GeneralError` would have been reported to the
    /// account's client status reporting.
    pub fn error_reported(&self) -> bool {
        self.error_reported
    }

    fn init_metadata(&mut self) {
        if self.initial_metadata.is_empty() {
            self.init_empty_metadata();
            return;
        }
        let md = self.initial_metadata.clone();
        self.setup_existing_metadata(&md);
        if self.binary_metadata_key_for_decryption.is_empty()
            || self.binary_metadata_key_for_encryption.is_empty()
        {
            warn!(target: LOG, "Failed to setup FolderMetadata. Could not parse/create metadataKey!");
        }
    }

    fn setup_existing_metadata(&mut self, metadata: &[u8]) {
        let doc = parse(metadata);
        if self.existing_metadata_version < MetadataVersion::Version1 {
            warn!(target: LOG, "Could not setup metadata. Incorrect version {:?}", self.existing_metadata_version);
            self.report_error();
            return;
        }
        if self.existing_metadata_version < MetadataVersion::Version2_0
            && !self.initial_signature.is_empty()
        {
            warn!(target: LOG, "Could not setup legacy metadata with a V2 signature.");
            self.report_error();
            return;
        }
        if self.existing_metadata_version < MetadataVersion::Version2_0 {
            self.setup_existing_metadata_legacy(&doc);
            return;
        }
        let meta_data_doc = parse(metadata_string_from_ocs_document(&doc).as_bytes());
        let folder_users: &[Value] = meta_data_doc
            .get("users")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice);
        let users_valid = (!self.is_root_encrypted_folder && folder_users.is_empty())
            || (self.is_root_encrypted_folder && !folder_users.is_empty());
        if !users_valid {
            warn!(target: LOG, "Could not decrypt metadata key. Users array is invalid!");
            self.report_error();
            return;
        }
        for u in folder_users {
            let user = UserWithFolderAccess {
                user_id: s(u, "userId").to_owned(),
                certificate_pem: s(u, "certificate").to_owned(),
                encrypted_metadata_key: s(u, "encryptedMetadataKey").to_owned(),
            };
            self.folder_users.insert(user.user_id.clone(), user);
        }
        if self.is_root_encrypted_folder && !self.initial_signature.is_empty() {
            let for_signature = Self::prepare_metadata_for_signature(&meta_data_doc);
            let pems: Vec<&[u8]> = self
                .folder_users
                .values()
                .map(|u| u.certificate_pem.as_bytes())
                .collect();
            if !cms::verify(
                &from_b64(&self.initial_signature),
                b64(for_signature.as_bytes()).as_bytes(),
                &pems,
            ) {
                warn!(target: LOG, "Could not parse encrypred folder metadata. Failed to verify signature!");
                self.report_error();
                return;
            }
        }
        if self.initial_signature.is_empty() {
            warn!(target: LOG, "Signature is empty");
            self.report_error();
            return;
        }
        if let Some(user) = self.folder_users.get(&self.ctx.dav_user).cloned() {
            let fingerprint = Certificate::from_pem(user.certificate_pem.as_bytes())
                .map(|c| c.sha256_fingerprint())
                .unwrap_or_default();
            let decrypted = self.decrypt_data_with_private_key(
                user.encrypted_metadata_key.as_bytes(),
                &fingerprint,
            );
            let key = Zeroizing::new(from_b64(decrypted.as_bytes()));
            self.binary_metadata_key_for_encryption = key.clone();
            self.binary_metadata_key_for_decryption = key;
        }
        if !self.parse_file_drop_part(&meta_data_doc) {
            warn!(target: LOG, "Could not parse filedrop part");
            return;
        }
        if self.binary_metadata_key_for_decryption.is_empty()
            || self.binary_metadata_key_for_encryption.is_empty()
        {
            warn!(target: LOG, "Could not setup metadata key!");
            self.report_error();
            return;
        }
        let metadata_obj = meta_data_doc
            .get("metadata")
            .cloned()
            .unwrap_or(Value::Null);
        self.metadata_nonce = from_b64(s(&metadata_obj, "nonce").as_bytes());
        let cipher_text_encrypted = s(&metadata_obj, "ciphertext");
        // "cipheredpart|initializationVector" for compatibility.
        let cipher_part = cipher_text_encrypted.split('|').next().unwrap_or("");
        let Some(decrypted) = decrypt_then_ungzip_data(
            &self.binary_metadata_key_for_decryption,
            &from_b64(cipher_part.as_bytes()),
            &self.metadata_nonce,
        )
        .filter(|d| !d.is_empty()) else {
            warn!(target: LOG, "Could not decrypt cipher text!");
            self.report_error();
            return;
        };
        let cipher_doc = parse(&decrypted);
        let key_checksums: &[Value] = cipher_doc
            .get("keyChecksums")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice);
        if !key_checksums.is_empty() {
            self.key_checksums.clear();
        }
        for k in key_checksums {
            let k = match k {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            if !k.is_empty() {
                self.key_checksums.insert(k);
            }
        }
        if !self.verify_metadata_key(&self.binary_metadata_key_for_decryption) {
            warn!(target: LOG, "Could not verify metadataKey!");
            self.report_error();
            return;
        }
        if let Some(c) = cipher_doc.get("counter") {
            if let Some(c) = c.as_u64() {
                self.counter = c;
            } else if let Some(f) = c.as_f64().filter(|f| *f >= 0.0) {
                self.counter = f as u64;
            } else if let Some(c) = c.as_str().and_then(|s| s.parse().ok()) {
                self.counter = c;
            }
        }
        let mut parsed = Vec::new();
        if let Some(files) = o(&cipher_doc, "files") {
            for (name, value) in files {
                let f = self.parse_encrypted_file_from_json(name, value);
                if f.original_filename.is_empty() {
                    warn!(target: LOG, "Could not setup metadata. Encrypted file {name} metadata is invalid.");
                    self.report_error();
                    return;
                }
                parsed.push(f);
            }
        }
        if let Some(folders) = o(&cipher_doc, "folders") {
            for (name, value) in folders {
                let folder_name = value.as_str().unwrap_or("");
                if folder_name.is_empty() || !Self::is_original_filename_valid(folder_name) {
                    warn!(target: LOG, "Could not setup metadata. Encrypted folder {name} metadata has an invalid file name.");
                    self.report_error();
                    return;
                }
                parsed.push(EncryptedFile {
                    encrypted_filename: name.clone(),
                    original_filename: folder_name.to_owned(),
                    ..Default::default()
                });
            }
        }
        self.files = parsed;
        self.is_metadata_valid = true;
    }

    fn setup_existing_metadata_legacy(&mut self, doc: &Value) {
        let meta_data_doc = parse(metadata_string_from_ocs_document(doc).as_bytes());
        let full = meta_data_doc
            .get("metadata")
            .cloned()
            .unwrap_or(Value::Null);
        // The legacy metadata carries its own key.
        self.binary_metadata_key_for_decryption = Zeroizing::new(Vec::new());
        let fingerprint = self
            .ctx
            .keys
            .as_ref()
            .map(|k| k.certificate_fingerprint())
            .unwrap_or_default();
        let metadata_key_from_json = s(&full, "metadataKey");
        if !metadata_key_from_json.is_empty() {
            // 1.1 and 1.2: one "metadataKey", base64-encoded three times
            // around the RSA step ("to stick with the old wrong way").
            // What upstream 34.0.5 itself writes, base64(base64(RSA(key))),
            // fails that path; it is read as well (plan D12).
            let own_form = self.ctx.keys.as_ref().and_then(|k| {
                decrypt_string_asymmetric(
                    &k.private_key,
                    &from_b64(metadata_key_from_json.as_bytes()),
                )
                .map(|plain| from_b64(plain.as_bytes()))
                .filter(|key| key.len() == METADATA_KEY_SIZE)
            });
            if let Some(key) = own_form {
                self.binary_metadata_key_for_decryption = Zeroizing::new(key);
            } else {
                let decrypted = self
                    .decrypt_data_with_private_key(metadata_key_from_json.as_bytes(), &fingerprint);
                if !decrypted.is_empty() {
                    self.binary_metadata_key_for_decryption =
                        Zeroizing::new(from_b64(&from_b64(&from_b64(decrypted.as_bytes()))));
                }
            }
        }
        if self.binary_metadata_key_for_decryption.is_empty()
            && self.existing_metadata_version < MetadataVersion::Version1_2
        {
            // 1.0: "metadataKeys", the last one wins.
            let Some(keys) = o(&full, "metadataKeys").filter(|k| !k.is_empty()) else {
                warn!(target: LOG, "Could not migrate. No metadata keys found!");
                self.report_error();
                return;
            };
            // QJsonObject::keys() is sorted; last() is the greatest key.
            let mut names: Vec<&String> = keys.keys().collect();
            names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            if let Some(last) = names.last() {
                let value = keys[last.as_str()].as_str().unwrap_or("");
                if !value.is_empty() {
                    let decrypted =
                        self.decrypt_data_with_private_key(value.as_bytes(), &fingerprint);
                    if !decrypted.is_empty() {
                        self.binary_metadata_key_for_decryption =
                            Zeroizing::new(from_b64(&from_b64(decrypted.as_bytes())));
                    }
                }
            }
        }
        if self.binary_metadata_key_for_decryption.is_empty() {
            warn!(target: LOG, "Could not setup existing metadata with missing metadataKeys!");
            self.report_error();
            return;
        }
        if self.binary_metadata_key_for_encryption.is_empty() {
            self.binary_metadata_key_for_encryption =
                self.binary_metadata_key_for_decryption.clone();
        }
        let metadata_key = s(&full, "metadataKey").to_owned();
        let metadata_key_checksum = s(&full, "checksum").to_owned();
        self.file_drop = o(&meta_data_doc, "filedrop").cloned().unwrap_or_default();
        self.file_drop_from_server = self.file_drop.clone();
        if let Some(files) = o(&meta_data_doc, "files") {
            for (name, file_obj) in files {
                let mut file = EncryptedFile {
                    encrypted_filename: name.clone(),
                    authentication_tag: from_b64(s(file_obj, "authenticationTag").as_bytes()),
                    initialization_vector: from_b64(s(file_obj, "initializationVector").as_bytes()),
                    ..Default::default()
                };
                let decrypted = decrypt_string_symmetric(
                    &self.binary_metadata_key_for_decryption,
                    s(file_obj, "encrypted").as_bytes(),
                )
                .unwrap_or_default();
                let decrypted = parse(&decrypted);
                let original = s(&decrypted, "filename");
                if original.is_empty() || !Self::is_original_filename_valid(original) {
                    warn!(target: LOG, "Could not setup legacy metadata. Encrypted file {name} metadata has an invalid file name.");
                    self.report_error();
                    return;
                }
                file.original_filename = original.to_owned();
                file.encryption_key = from_b64(s(&decrypted, "key").as_bytes());
                file.mimetype = s(&decrypted, "mimetype").to_owned();
                if file.mimetype == "inode/directory" {
                    file.mimetype = "httpd/unix-directory".to_owned();
                }
                self.files.push(file);
            }
        }
        if !self.check_metadata_key_checksum(metadata_key.as_bytes(), &metadata_key_checksum)
            && self.existing_metadata_version >= MetadataVersion::Version1_2
        {
            if !self.ctx.skip_checksum_validation {
                warn!(target: LOG, "Failed to validate checksum for legacy metadata! server value {metadata_key_checksum} client value {}",
                    self.compute_metadata_key_checksum(metadata_key.as_bytes()));
                self.report_error();
                return;
            }
            warn!(target: LOG, "Failed to validate checksum for legacy metadata! shouldSkipE2eeMetadataChecksumValidation is set.");
        }
        self.is_metadata_valid = true;
    }

    /// `setupVersionFromExistingMetadata(metadata)` (the OCS answer).
    pub fn setup_version_from_existing_metadata(metadata: &[u8]) -> MetadataVersion {
        let doc = parse(metadata);
        let md = parse(metadata_string_from_ocs_document(&doc).as_bytes());
        let metadata_obj = md.get("metadata").cloned().unwrap_or(Value::Null);
        let fmt = |v: &Value| -> String {
            match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => {
                    if n.is_i64() || n.is_u64() {
                        format!("{n}.0")
                    } else {
                        format!("{:.1}", n.as_f64().unwrap_or(0.0))
                    }
                }
                _ => String::new(),
            }
        };
        let version = if let Some(v) = metadata_obj.get("version") {
            match v {
                Value::String(s) => s.clone(),
                // QJsonValue::Double, 'f', 1 (integers are doubles in QJsonValue).
                Value::Number(n) => format!("{:.1}", n.as_f64().unwrap_or(0.0)),
                _ => String::new(),
            }
        } else if let Some(v) = md.get("version") {
            fmt(v)
        } else {
            String::new()
        };
        match version.as_str() {
            "1.2" => MetadataVersion::Version1_2,
            "2.0" | "2" => MetadataVersion::Version2_0,
            "2.1" => MetadataVersion::Version2_1,
            "1.0" | "1.1" => MetadataVersion::Version1,
            _ => MetadataVersion::VersionUndefined,
        }
    }

    fn encrypt_data_with_public_key(&mut self, data: &[u8], certificate: &Certificate) -> String {
        if self.ctx.keys().is_none() {
            self.report_error();
            return String::new();
        }
        match encrypt_string_asymmetric(certificate, data) {
            Some(r) => r,
            None => {
                warn!(target: LOG, "fail to encryptDataWithPublicKey");
                self.report_error();
                String::new()
            }
        }
    }

    /// `decryptDataWithPrivateKey(base64Data, fingerprint)`: base64 of the
    /// plaintext. Software keys: the account has one key, so the
    /// fingerprint only has to name it.
    fn decrypt_data_with_private_key(
        &mut self,
        base64_data: &[u8],
        fingerprint: &str,
    ) -> Zeroizing<String> {
        let Some(keys) = self.ctx.keys().cloned() else {
            self.report_error();
            return Zeroizing::new(String::new());
        };
        if !fingerprint.is_empty() && fingerprint != keys.certificate_fingerprint() {
            debug!(target: LOG, "metadata key encrypted for another certificate");
        }
        match decrypt_string_asymmetric(&keys.private_key, base64_data) {
            Some(r) => r,
            None => {
                warn!(target: LOG, "ERROR. Could not decrypt the metadata key");
                self.report_error();
                Zeroizing::new(String::new())
            }
        }
    }

    fn check_metadata_key_checksum(&self, metadata_key: &[u8], checksum: &str) -> bool {
        self.compute_metadata_key_checksum(metadata_key) == checksum
    }

    /// `computeMetadataKeyChecksum(metadataKey)`: hex SHA-256 of the
    /// mnemonic without spaces, the sorted encrypted names, the key field.
    pub fn compute_metadata_key_checksum(&self, metadata_key: &[u8]) -> String {
        let mut h = Sha256::new();
        let mnemonic = self
            .ctx
            .keys
            .as_ref()
            .map(|k| k.mnemonic.replace(' ', ""))
            .unwrap_or_default();
        h.update(mnemonic.as_bytes());
        let mut names: Vec<&str> = self
            .files
            .iter()
            .map(|f| f.encrypted_filename.as_str())
            .collect();
        names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        for n in names {
            h.update(n.as_bytes());
        }
        h.update(metadata_key);
        to_hex(&h.finalize())
    }

    /// `isValid()`.
    pub fn is_valid(&self) -> bool {
        self.is_metadata_valid
    }

    /// `isOriginalFilenameValid(name)`: not empty, not `.`/`..`, no `/`,
    /// `\` or NUL, and `QDir::cleanPath("/" + name)` leaves it unchanged.
    pub fn is_original_filename_valid(name: &str) -> bool {
        if name.is_empty() || name == "." || name == ".." {
            return false;
        }
        if name.contains(['/', '\\', '\0']) {
            return false;
        }
        // With no separator inside, cleanPath("/"+name) only changes "." and
        // "..", which are rejected above.
        true
    }

    /// `parseEncryptedFileFromJson(encryptedFilename, fileJSON)`: an entry
    /// of the v2 `files` object; an empty original name means invalid.
    pub fn parse_encrypted_file_from_json(
        &mut self,
        encrypted_filename: &str,
        file: &Value,
    ) -> EncryptedFile {
        let original = s(file, "filename");
        if original.is_empty() {
            warn!(target: LOG, "skipping encrypted file {encrypted_filename} metadata has an empty file name");
            return EncryptedFile::default();
        }
        if !Self::is_original_filename_valid(original) {
            warn!(target: LOG, "skipping encrypted file {encrypted_filename} metadata has an invalid file name");
            self.report_error();
            return EncryptedFile::default();
        }
        let mut nonce = from_b64(s(file, "initializationVector").as_bytes());
        if nonce.is_empty() {
            nonce = from_b64(s(file, "nonce").as_bytes());
        }
        let mut mimetype = s(file, "mimetype").to_owned();
        if mimetype == "inode/directory" {
            mimetype = "httpd/unix-directory".to_owned();
        }
        EncryptedFile {
            encrypted_filename: encrypted_filename.to_owned(),
            authentication_tag: from_b64(s(file, "authenticationTag").as_bytes()),
            initialization_vector: nonce,
            original_filename: original.to_owned(),
            encryption_key: from_b64(s(file, "key").as_bytes()),
            mimetype,
        }
    }

    fn convert_file_to_json_object(&self, f: &EncryptedFile) -> Option<Value> {
        if !Self::is_original_filename_valid(&f.original_filename) {
            warn!(target: LOG, "Metadata generation failed. Invalid original file name.");
            return None;
        }
        let nonce_key =
            if self.ctx.latest_supported_metadata_version() < MetadataVersion::Version2_0 {
                "initializationVector"
            } else {
                "nonce"
            };
        let mut m = Map::new();
        m.insert("key".into(), b64(&f.encryption_key).into());
        m.insert("filename".into(), f.original_filename.clone().into());
        m.insert("mimetype".into(), f.mimetype.clone().into());
        m.insert(nonce_key.into(), b64(&f.initialization_vector).into());
        m.insert(
            "authenticationTag".into(),
            b64(&f.authentication_tag).into(),
        );
        Some(Value::Object(m))
    }

    /// `binaryMetadataKeyForEncryption()`.
    pub fn binary_metadata_key_for_encryption(&self) -> &[u8] {
        &self.binary_metadata_key_for_encryption
    }

    /// `binaryMetadataKeyForDecryption()`.
    pub fn binary_metadata_key_for_decryption(&self) -> &[u8] {
        &self.binary_metadata_key_for_decryption
    }

    /// `keyChecksums()`.
    pub fn key_checksums(&self) -> &BTreeSet<String> {
        &self.key_checksums
    }

    fn init_empty_metadata(&mut self) {
        if self.ctx.api_version < 2.0 {
            self.init_empty_metadata_legacy();
            return;
        }
        if self.is_root_encrypted_folder {
            let Some(cert) = self.ctx.keys.as_ref().map(|k| k.certificate.clone()) else {
                warn!(target: LOG, "Empty metadata setup failed. Could not add first user.");
                self.report_error();
                return;
            };
            let user = self.ctx.dav_user.clone();
            if !self.add_user(&user, &cert) {
                warn!(target: LOG, "Empty metadata setup failed. Could not add first user.");
                self.report_error();
                return;
            }
            self.binary_metadata_key_for_decryption =
                self.binary_metadata_key_for_encryption.clone();
        }
        self.is_metadata_valid = true;
    }

    fn init_empty_metadata_legacy(&mut self) {
        let key = Zeroizing::new(generate_random(METADATA_KEY_SIZE));
        self.binary_metadata_key_for_encryption = key.clone();
        self.binary_metadata_key_for_decryption = key;
        self.is_metadata_valid = true;
    }

    /// `encryptedMetadata()`: the JSON to upload (`metaData=`), and for v2
    /// the signature in [`Self::metadata_signature`]. `None` on failure.
    pub fn encrypted_metadata(&mut self) -> Option<String> {
        if !self.is_metadata_valid {
            warn!(target: LOG, "Could not encrypt non-initialized metadata!");
            return None;
        }
        if self.ctx.latest_supported_metadata_version() < MetadataVersion::Version2_0 {
            return self.encrypted_metadata_legacy();
        }
        if self.is_root_encrypted_folder
            && self.folder_users.is_empty()
            && self.existing_metadata_version < MetadataVersion::Version2_0
        {
            // Migrated from 1.x: new key and users.
            self.create_new_metadata_key_for_encryption();
        }
        if self.binary_metadata_key_for_encryption.is_empty() {
            warn!(target: LOG, "Encrypting metadata failed! Empty metadata key!");
            return None;
        }
        let keys = self.ctx.keys.clone();
        if self.is_root_encrypted_folder {
            if let Some(keys) = &keys {
                let me = self.ctx.dav_user.clone();
                if let Some(u) = self.folder_users.get_mut(&me) {
                    u.certificate_pem = keys.certificate.to_pem();
                }
            }
            self.update_users_encrypted_metadata_key();
        }
        let mut files = Map::new();
        let mut folders = Map::new();
        for f in &self.files {
            let Some(file) = self.convert_file_to_json_object(f) else {
                warn!(target: LOG, "Metadata generation failed for file {}", f.encrypted_filename);
                return None;
            };
            if f.is_directory() {
                folders.insert(
                    f.encrypted_filename.clone(),
                    f.original_filename.clone().into(),
                );
            } else {
                files.insert(f.encrypted_filename.clone(), file);
            }
        }
        let key_checksums: Vec<Value> = if self.is_root_encrypted_folder {
            self.key_checksums
                .iter()
                .map(|k| Value::String(k.clone()))
                .collect()
        } else {
            Vec::new()
        };
        if self.is_root_encrypted_folder == key_checksums.is_empty() {
            warn!(target: LOG, "Empty keyChecksums while shouldn't be empty!");
            return None;
        }
        let mut cipher_text = Map::new();
        cipher_text.insert("counter".into(), self.new_counter().into());
        cipher_text.insert("files".into(), Value::Object(files));
        cipher_text.insert("folders".into(), Value::Object(folders));
        if !key_checksums.is_empty() {
            cipher_text.insert("keyChecksums".into(), Value::Array(key_checksums));
        }
        let iv = generate_random(METADATA_KEY_SIZE);
        let iv_b64 = b64(&iv);
        let (encrypted, tag) = gzip_then_encrypt_data(
            &self.binary_metadata_key_for_encryption,
            qjson::to_compact(&Value::Object(cipher_text)).as_bytes(),
            &iv,
        );
        let metadata = json!({
            "ciphertext": format!("{}|{}", b64(&encrypted), iv_b64),
            "nonce": iv_b64,
            "authenticationTag": b64(&tag),
        });
        let mut meta_object = Map::new();
        meta_object.insert("metadata".into(), metadata);
        meta_object.insert(
            "version".into(),
            format!("{:.1}", self.ctx.api_version).into(),
        );
        if self.is_root_encrypted_folder {
            let users: Vec<Value> = self
                .folder_users
                .values()
                .map(|u| {
                    json!({
                        "userId": u.user_id,
                        "certificate": u.certificate_pem,
                        "encryptedMetadataKey": u.encrypted_metadata_key,
                    })
                })
                .collect();
            if users.is_empty() {
                warn!(target: LOG, "Empty folderUsers while shouldn't be empty!");
                return None;
            }
            meta_object.insert("users".into(), Value::Array(users));
        }
        if !self.file_drop.is_empty() {
            // An unconsumed file drop stays on the server.
            meta_object.insert("filedrop".into(), Value::Object(self.file_drop.clone()));
        }
        let internal = Value::Object(meta_object);
        let json_string = qjson::to_indented(&internal);
        let for_signature = Self::prepare_metadata_for_signature(&internal);
        let signature = keys.as_ref().and_then(|k| {
            cms::sign(
                &k.certificate,
                &k.private_key,
                b64(for_signature.as_bytes()).as_bytes(),
            )
        });
        self.metadata_signature = signature.map(|s| b64(&s)).unwrap_or_default();
        self.encrypted_metadata_version = self.ctx.latest_supported_metadata_version();
        Some(json_string)
    }

    fn encrypted_metadata_legacy(&mut self) -> Option<String> {
        if self.binary_metadata_key_for_encryption.is_empty() {
            warn!(target: LOG, "Metadata generation failed! Empty metadata key!");
            self.report_error();
            return None;
        }
        let version = self.ctx.api_version;
        let Some(cert) = self.ctx.keys.as_ref().map(|k| k.certificate.clone()) else {
            self.report_error();
            return None;
        };
        let key = self.binary_metadata_key_for_encryption.clone();
        // Upstream 34.0.5 writes base64(base64(RSA(key))), which its own
        // reader (RSA, then three base64 decodes) cannot read back. Write
        // what the reader expects: base64(RSA(base64(base64(key)))) (plan D12).
        let wrapped = b64(b64(&key).as_bytes());
        let encrypted_metadata_key = self.encrypt_data_with_public_key(wrapped.as_bytes(), &cert);
        let checksum = self.compute_metadata_key_checksum(encrypted_metadata_key.as_bytes());
        let metadata = json!({
            "version": version,
            "metadataKey": encrypted_metadata_key,
            "checksum": checksum,
        });
        let mut files = Map::new();
        for f in &self.files {
            if !Self::is_original_filename_valid(&f.original_filename) {
                warn!(target: LOG, "Metadata generation failed. Invalid original file name for encrypted file {}", f.encrypted_filename);
                self.error_reported = true;
                return None;
            }
            let encrypted = json!({"key": b64(&f.encryption_key), "filename": f.original_filename, "mimetype": f.mimetype});
            let enc = encrypt_string_symmetric(&key, qjson::to_compact(&encrypted).as_bytes());
            files.insert(
                f.encrypted_filename.clone(),
                json!({
                    "encrypted": enc,
                    "initializationVector": b64(&f.initialization_vector),
                    "authenticationTag": b64(&f.authentication_tag),
                }),
            );
        }
        let mut meta_object = Map::new();
        meta_object.insert("metadata".into(), metadata);
        if !files.is_empty() {
            meta_object.insert("files".into(), Value::Object(files));
        }
        if !self.file_drop.is_empty() {
            meta_object.insert("filedrop".into(), Value::Object(self.file_drop.clone()));
        }
        self.encrypted_metadata_version = MetadataVersion::from_api_version(version);
        Some(qjson::to_indented(&Value::Object(meta_object)))
    }

    /// `existingMetadataEncryptionStatus()` as a journal value.
    pub fn existing_metadata_encryption_status(&self) -> i32 {
        self.existing_metadata_version.item_encryption_status()
    }

    /// `encryptedMetadataEncryptionStatus()` as a journal value.
    pub fn encrypted_metadata_encryption_status(&self) -> i32 {
        self.encrypted_metadata_version.item_encryption_status()
    }

    /// The version found on the server.
    pub fn existing_metadata_version(&self) -> MetadataVersion {
        self.existing_metadata_version
    }

    /// `isVersion2AndUp()`.
    pub fn is_version2_and_up(&self) -> bool {
        self.existing_metadata_version >= MetadataVersion::Version2_0
    }

    fn parse_file_drop_part(&mut self, doc: &Value) -> bool {
        let Some(file_drop) = o(doc, "filedrop").cloned() else {
            return true;
        };
        let fingerprint = self
            .ctx
            .keys
            .as_ref()
            .map(|k| k.certificate_fingerprint())
            .unwrap_or_default();
        // QVariantMap iterates in key order.
        let mut names: Vec<&String> = file_drop.keys().collect();
        names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        for name in names {
            let entry = &file_drop[name.as_str()];
            let mut fde = FileDropEntry {
                encrypted_filename: name.clone(),
                cipher_text: s(entry, "ciphertext").to_owned(),
                nonce: from_b64(s(entry, "nonce").as_bytes()),
                authentication_tag: from_b64(s(entry, "authenticationTag").as_bytes()),
                decrypted_filedrop_key: None,
            };
            let users: &[Value] = entry
                .get("users")
                .and_then(Value::as_array)
                .map_or(&[], Vec::as_slice);
            for u in users {
                if s(u, "userId") == self.ctx.dav_user {
                    let decrypted = self.decrypt_data_with_private_key(
                        s(u, "encryptedFiledropKey").as_bytes(),
                        &fingerprint,
                    );
                    let key = Zeroizing::new(from_b64(decrypted.as_bytes()));
                    if key.is_empty() {
                        warn!(target: LOG, "Could not parse filedrop data. encryptedFiledropKey decryption failed");
                        self.report_error();
                        return false;
                    }
                    fde.decrypted_filedrop_key = Some(key);
                    break;
                }
            }
            if fde.cipher_text.is_empty()
                || fde.nonce.is_empty()
                || fde.authentication_tag.is_empty()
            {
                warn!(target: LOG, "Could not parse filedrop data. fileDropEntry is invalid");
                self.report_error();
                return false;
            }
            if fde.decrypted_filedrop_key.is_some() {
                self.file_drop_entries.push(fde);
            }
        }
        true
    }

    /// `setFileDrop(fileDrop)` (tests and migrations).
    pub fn set_file_drop(&mut self, file_drop: Map<String, Value>) {
        self.file_drop = file_drop;
    }

    /// `metadataSignature()`: base64 of the CMS, for `X-NC-E2EE-SIGNATURE`.
    pub fn metadata_signature(&self) -> &str {
        &self.metadata_signature
    }

    /// `initialMetadata()`.
    pub fn initial_metadata(&self) -> &[u8] {
        &self.initial_metadata
    }

    /// `updateSelfCertificate()`.
    pub fn update_self_certificate(&mut self) {
        let Some(pem) = self.ctx.keys.as_ref().map(|k| k.certificate.to_pem()) else {
            return;
        };
        if let Some(u) = self.folder_users.get_mut(&self.ctx.dav_user) {
            u.certificate_pem = pem;
        }
    }

    /// `newCounter()`.
    pub fn new_counter(&self) -> u64 {
        self.counter + 1
    }

    /// The counter read from the server.
    pub fn counter(&self) -> u64 {
        self.counter
    }

    /// `prepareMetadataForSignature(fullMetadata)`: the compact JSON the
    /// signature covers (no `filedrop`, no `users[].encryptedFiledropKey`).
    pub fn prepare_metadata_for_signature(full: &Value) -> String {
        let mut obj = full.as_object().cloned().unwrap_or_default();
        obj.remove("filedrop");
        if let Some(users) = obj.get_mut("users").and_then(Value::as_array_mut) {
            for u in users.iter_mut() {
                if let Some(u) = u.as_object_mut() {
                    u.remove("encryptedFiledropKey");
                } else {
                    // QJsonValue::toObject() of a non-object is {}.
                    *u = Value::Object(Map::new());
                }
            }
        }
        qjson::to_compact(&Value::Object(obj))
    }

    /// `addEncryptedFile(f)`: replaces an entry with the same original name.
    pub fn add_encrypted_file(&mut self, f: EncryptedFile) -> bool {
        if !self.is_metadata_valid {
            warn!(target: LOG, "Could not add encrypted file to non-initialized metadata!");
            return false;
        }
        if !Self::is_original_filename_valid(&f.original_filename) {
            warn!(target: LOG, "Could not add encrypted file with invalid original file name.");
            self.report_error();
            return false;
        }
        if let Some(i) = self
            .files
            .iter()
            .position(|x| x.original_filename == f.original_filename)
        {
            self.files.remove(i);
        }
        self.files.push(f);
        true
    }

    /// `removeEncryptedFile(originalFilename)`.
    pub fn remove_encrypted_file(&mut self, original_filename: &str) -> bool {
        match self
            .files
            .iter()
            .position(|x| x.original_filename == original_filename)
        {
            Some(i) => {
                self.files.remove(i);
                true
            }
            None => false,
        }
    }

    /// `removeAllEncryptedFiles()`.
    pub fn remove_all_encrypted_files(&mut self) {
        self.files.clear();
    }

    /// `files()`.
    pub fn files(&self) -> &[EncryptedFile] {
        &self.files
    }

    /// `isFileDropPresent()`.
    pub fn is_file_drop_present(&self) -> bool {
        !self.file_drop_entries.is_empty()
    }

    /// `isRootEncryptedFolder()`.
    pub fn is_root_encrypted_folder(&self) -> bool {
        self.is_root_encrypted_folder
    }

    /// `encryptedMetadataNeedUpdate()`.
    pub fn encrypted_metadata_need_update(&self) -> bool {
        self.ctx.latest_supported_metadata_version() > self.existing_metadata_version
    }

    /// `moveFromFileDropToFiles()`.
    pub fn move_from_file_drop_to_files(&mut self) -> bool {
        if self.file_drop_entries.is_empty() {
            return false;
        }
        for fde in std::mem::take(&mut self.file_drop_entries) {
            let key = fde
                .decrypted_filedrop_key
                .as_deref()
                .map_or(&[][..], |k| &k[..]);
            let Some(decrypted) =
                decrypt_then_ungzip_data(key, &from_b64(fde.cipher_text.as_bytes()), &fde.nonce)
                    .filter(|d| !d.is_empty())
            else {
                warn!(target: LOG, "Could not decrypt filedrop metadata.");
                self.report_error();
                return false;
            };
            let doc = parse(&decrypted);
            let f = self.parse_encrypted_file_from_json(&fde.encrypted_filename, &doc);
            if f.original_filename.is_empty() || f.mimetype.is_empty() {
                warn!(target: LOG, "Could parse filedrop metadata. Encrypted file {} metadata is invalid", fde.encrypted_filename);
                self.report_error();
                return false;
            }
            if !self.add_encrypted_file(f) {
                return false;
            }
        }
        self.file_drop.clear();
        true
    }

    /// `addUser(userId, certificate)`: a new metadata key, encrypted for
    /// every user.
    pub fn add_user(&mut self, user_id: &str, certificate: &Certificate) -> bool {
        if !self.is_root_encrypted_folder {
            warn!(target: LOG, "Could not add a folder user to a non top level folder.");
            return false;
        }
        if user_id.is_empty() {
            warn!(target: LOG, "Could not add a folder user. Invalid userId or certificate.");
            return false;
        }
        self.create_new_metadata_key_for_encryption();
        let key = self.binary_metadata_key_for_encryption.clone();
        let encrypted = self.encrypt_data_with_public_key(&key, certificate);
        self.folder_users.insert(
            user_id.to_owned(),
            UserWithFolderAccess {
                user_id: user_id.to_owned(),
                certificate_pem: certificate.to_pem(),
                encrypted_metadata_key: encrypted,
            },
        );
        self.update_users_encrypted_metadata_key();
        true
    }

    /// `removeUser(userId)`: a new metadata key for the remaining users.
    pub fn remove_user(&mut self, user_id: &str) -> bool {
        if !self.is_root_encrypted_folder || user_id.is_empty() {
            warn!(target: LOG, "Could not remove a folder user.");
            return false;
        }
        self.create_new_metadata_key_for_encryption();
        self.folder_users.remove(user_id);
        self.update_users_encrypted_metadata_key();
        true
    }

    /// The user ids that can read the folder (v2 top-level folders).
    pub fn folder_user_ids(&self) -> Vec<String> {
        self.folder_users.keys().cloned().collect()
    }

    fn update_users_encrypted_metadata_key(&mut self) {
        if !self.is_root_encrypted_folder || self.binary_metadata_key_for_encryption.is_empty() {
            warn!(target: LOG, "Could not update folder users");
            return;
        }
        let key = self.binary_metadata_key_for_encryption.clone();
        let ids: Vec<String> = self.folder_users.keys().cloned().collect();
        for id in ids {
            let pem = self.folder_users[&id].certificate_pem.clone();
            let Ok(cert) = Certificate::from_pem(pem.as_bytes()) else {
                warn!(target: LOG, "Could not update folder users with empty encryptedMetadataKey!");
                continue;
            };
            let encrypted = self.encrypt_data_with_public_key(&key, &cert);
            if encrypted.is_empty() {
                warn!(target: LOG, "Could not update folder users with empty encryptedMetadataKey!");
                continue;
            }
            if let Some(u) = self.folder_users.get_mut(&id) {
                u.encrypted_metadata_key = encrypted;
            }
        }
    }

    fn create_new_metadata_key_for_encryption(&mut self) {
        if !self.is_root_encrypted_folder {
            return;
        }
        self.binary_metadata_key_for_encryption =
            Zeroizing::new(generate_random(METADATA_KEY_SIZE));
        self.key_checksums
            .insert(calc_sha256(&self.binary_metadata_key_for_encryption));
    }

    fn verify_metadata_key(&self, metadata_key: &[u8]) -> bool {
        if self.existing_metadata_version < MetadataVersion::Version2_0 {
            return true;
        }
        if metadata_key.len() < METADATA_KEY_SIZE {
            return false;
        }
        self.key_checksums
            .contains(&calc_sha256(&metadata_key[..METADATA_KEY_SIZE]))
            || self.key_checksums.is_empty()
    }

    /// For tests: the private-key decryption the upstream tests call.
    pub fn decrypt_metadata_key_for_tests(&mut self, base64_data: &[u8]) -> Vec<u8> {
        let fp = self
            .ctx
            .keys
            .as_ref()
            .map(|k| k.certificate_fingerprint())
            .unwrap_or_default();
        from_b64(
            self.decrypt_data_with_private_key(base64_data, &fp)
                .as_bytes(),
        )
    }
}

/// Wraps a metadata JSON the way the server returns it
/// (`{"ocs":{"data":{"meta-data":"…"}}}`), as the upstream tests do.
pub fn ocs_wrap(metadata_json: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"ocs": {"data": {"meta-data": metadata_json}}})).expect("JSON")
}

/// The keys for a test or a caller that already has them in PEM form.
pub fn e2e_keys_from_pem(
    mnemonic: &str,
    certificate_pem: &[u8],
    private_key_pem: &[u8],
) -> Result<E2eKeys, crate::KeyError> {
    Ok(E2eKeys {
        mnemonic: Zeroizing::new(mnemonic.to_owned()),
        certificate: Certificate::from_pem(certificate_pem)?,
        private_key: PrivateKey::from_pem(private_key_pem)?,
    })
}

#[cfg(test)]
mod tests;
