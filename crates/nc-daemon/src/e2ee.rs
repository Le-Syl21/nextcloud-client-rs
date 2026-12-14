// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! `ClientSideEncryption` for software keys (docs/e2ee-plan.md §2, §3.2,
//! §3.9, phase E3): the account's key pair, certificate and mnemonic, from
//! the server or generated, and where they are kept.
//!
//! Upstream's flow (`initialize` → keychain → `getPublicKeyFromServer` →
//! `fetchAndValidatePublicKeyFromServer` → `getPrivateKeyFromServer` /
//! `generateKeyPair` → `sendSignRequestCSR` → `encryptPrivateKey`) is
//! driven by Qt signals and a passphrase dialog; here it is one async
//! function, [`initialize_from_server`], and the mnemonic is an argument
//! (a GUI or `ncsync e2ee setup` asks for it).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use nc_dav::Account;
use nc_dav::JobOptions;
use nc_dav::e2ee_jobs;
use nc_e2ee::account::{
    check_encryption_is_working, decrypt_private_key_from_server, encrypt_private_key_for_server,
};
use nc_e2ee::metadata::E2eKeys;
use nc_e2ee::{Certificate, PrivateKey};
use zeroize::Zeroizing;

use crate::account_config::AccountDefinition;
use crate::config_file::ServiceMode;
use crate::credentials::{KEYRING_SERVICE, SYSTEMD_CREDENTIAL_PREFIX, SecretStore, keychain_key};

const LOG: &str = "nextcloud.sync.clientsideencryption";

/// `e2e_private`, `e2e_cert`, `e2e_mnemonic` (clientsideencryption.cpp).
pub const SUFFIX_PRIVATE: &str = "_e2e-private";
pub const SUFFIX_CERTIFICATE: &str = "_e2e-certificate";
pub const SUFFIX_MNEMONIC: &str = "_e2e-mnemonic";

/// Why the keys could not be set up.
#[derive(Debug, thiserror::Error)]
pub enum E2eeError {
    #[error("the server does not offer end-to-end encryption")]
    NotAvailable,
    #[error(
        "end-to-end encryption is not set up for this user on the server (use `ncsync e2ee setup --generate` on a first device)"
    )]
    NoKeysOnServer,
    #[error("the mnemonic (the 12 words) is needed to read the private key stored on the server")]
    MnemonicRequired,
    #[error("the mnemonic does not decrypt the private key stored on the server")]
    WrongMnemonic,
    #[error("the server's certificate and the private key do not match")]
    KeyMismatch,
    #[error("server error: {0}")]
    Server(String),
    #[error("key storage: {0}")]
    Storage(String),
}

/// What [`initialize_from_server`] did.
#[derive(Debug)]
pub enum Initialized {
    /// The key pair was on the server and the mnemonic decrypted it.
    Fetched(E2eKeys),
    /// A new key pair was generated, its certificate signed and the
    /// private key stored on the server: the mnemonic must be shown once.
    Generated(E2eKeys),
}

impl Initialized {
    pub fn keys(&self) -> &E2eKeys {
        match self {
            Self::Fetched(k) | Self::Generated(k) => k,
        }
    }
    pub fn into_keys(self) -> E2eKeys {
        match self {
            Self::Fetched(k) | Self::Generated(k) => k,
        }
    }
}

/// The key setup against the server, for an account with credentials.
/// `mnemonic` decrypts an existing private key; `allow_generation`
/// (`e2eEncryptionKeysGenerationAllowed`) lets a user without keys get new
/// ones.
pub async fn initialize_from_server(
    account: &Account,
    mnemonic: Option<&str>,
    allow_generation: bool,
) -> Result<Initialized, E2eeError> {
    let opts = JobOptions::default();
    if !account.capabilities().client_side_encryption_available() {
        log::info!(target: LOG, "No Client side encryption available on server.");
        return Err(E2eeError::NotAvailable);
    }
    // getPublicKeyFromServer
    let own = e2ee_jobs::get_own_certificate(account, &opts).await;
    let certificate = match (own.status, own.value) {
        (200, Some(pem)) => Certificate::from_pem(pem.as_bytes())
            .map_err(|e| E2eeError::Server(format!("invalid certificate on the server: {e}")))?,
        (404, _) | (200, None) => {
            log::debug!(target: LOG, "No public key on the server");
            if !allow_generation {
                return Err(E2eeError::NoKeysOnServer);
            }
            return generate_key_pair(account, &opts)
                .await
                .map(Initialized::Generated);
        }
        (status, _) => {
            return Err(E2eeError::Server(format!(
                "Error while requesting public key: {status}"
            )));
        }
    };
    check_server_key(account, &certificate, &opts).await?;
    // getPrivateKeyFromServer
    let private = e2ee_jobs::get_private_key(account, &opts).await;
    let blob = match (private.status, private.value) {
        (200, Some(b)) => b,
        (404, _) => {
            return Err(E2eeError::Server(
                "No private key on the server: setup is incomplete.".to_owned(),
            ));
        }
        (status, _) => {
            return Err(E2eeError::Server(format!(
                "Error while requesting private key: {status}"
            )));
        }
    };
    let Some(mnemonic) = mnemonic else {
        return Err(E2eeError::MnemonicRequired);
    };
    let private_key = decrypt_private_key_from_server(mnemonic, blob.as_bytes())
        .ok_or(E2eeError::WrongMnemonic)?;
    if !check_encryption_is_working(&private_key, &certificate) {
        return Err(E2eeError::KeyMismatch);
    }
    Ok(Initialized::Fetched(E2eKeys {
        mnemonic: Zeroizing::new(mnemonic.trim().to_owned()),
        certificate,
        private_key,
    }))
}

/// `fetchAndValidatePublicKeyFromServer`: the server key must be readable;
/// the certificate is checked against it, a failure is only logged (D8).
async fn check_server_key(
    account: &Account,
    certificate: &Certificate,
    opts: &JobOptions,
) -> Result<(), E2eeError> {
    let server = e2ee_jobs::get_server_key(account, opts).await;
    match (server.status, server.value) {
        (200, Some(key)) => {
            if !certificate.is_signed_by(key.as_bytes()) {
                log::warn!(target: LOG, "The certificate is not signed by the server's key (upstream does not check it either, docs/e2ee-plan.md D8)");
            }
            Ok(())
        }
        (status, _) => Err(E2eeError::Server(format!(
            "Error while requesting server public key: {status}"
        ))),
    }
}

/// `generateKeyPair` → `sendSignRequestCSR` → `encryptPrivateKey`.
async fn generate_key_pair(account: &Account, opts: &JobOptions) -> Result<E2eKeys, E2eeError> {
    let private_key = PrivateKey::generate().map_err(|e| E2eeError::Storage(e.to_string()))?;
    let csr = private_key
        .certificate_signing_request(&account.dav_user())
        .map_err(|e| E2eeError::Storage(e.to_string()))?;
    let signed = e2ee_jobs::sign_public_key(account, &csr, opts).await;
    let certificate = match (signed.status, signed.value) {
        (200, Some(pem)) => Certificate::from_pem(pem.as_bytes())
            .map_err(|e| E2eeError::Server(format!("invalid signed certificate: {e}")))?,
        (status, _) => {
            return Err(E2eeError::Server(format!(
                "Error sending the certificate signing request: {status}"
            )));
        }
    };
    if !private_key.matches(&certificate) {
        return Err(E2eeError::KeyMismatch);
    }
    check_server_key(account, &certificate, opts).await?;
    let mnemonic = nc_e2ee::generate_mnemonic();
    let blob = encrypt_private_key_for_server(&mnemonic, &private_key);
    match e2ee_jobs::store_private_key(account, &blob, opts).await {
        200 => {}
        status => {
            return Err(E2eeError::Server(format!(
                "Store private key failed, return code: {status}"
            )));
        }
    }
    Ok(E2eKeys {
        mnemonic: Zeroizing::new(mnemonic),
        certificate,
        private_key,
    })
}

/// `checkUserKeyOnServer("public-key")` and `("private-key")`: both keys
/// are still on the server (another device may have reset E2EE).
pub async fn keys_still_on_server(account: &Account) -> bool {
    let opts = JobOptions::default();
    e2ee_jobs::key_exists_on_server(account, "public-key", &opts).await
        && e2ee_jobs::key_exists_on_server(account, "private-key", &opts).await
}

/// Where an account's E2EE secrets are kept: the keyring for the user
/// daemon (service `ncsyncd`, upstream's key names, D10), files of the
/// state directory (mode 0600) without one or for a system instance, and a
/// systemd credential `<credential>-e2e-mnemonic` (read only) holding the
/// mnemonic of a system instance, the keys then coming from the server.
pub struct E2eeVault<'a> {
    pub mode: ServiceMode,
    pub store: Option<&'a dyn SecretStore>,
    pub state_dir: PathBuf,
    pub credentials_directory: Option<PathBuf>,
}

/// Where the keys were found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultSource {
    Keyring,
    Files(PathBuf),
}

impl<'a> E2eeVault<'a> {
    pub fn new(mode: ServiceMode, store: Option<&'a dyn SecretStore>, state_dir: &Path) -> Self {
        let credentials_directory = std::env::var_os("CREDENTIALS_DIRECTORY")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self {
            mode,
            store,
            state_dir: state_dir.to_owned(),
            credentials_directory,
        }
    }

    fn keyring(&self) -> Option<&'a dyn SecretStore> {
        if self.mode == ServiceMode::User {
            self.store
        } else {
            None
        }
    }

    /// `keychainKey(url, user + suffix, accountId)`.
    pub fn item_key(acc: &AccountDefinition, suffix: &str) -> Option<String> {
        keychain_key(
            &acc.url_string(),
            &format!("{}{suffix}", acc.credentials_user()),
            &acc.id,
        )
    }

    fn file(&self, acc: &AccountDefinition, suffix: &str) -> PathBuf {
        self.state_dir.join("credentials").join(format!(
            "{SYSTEMD_CREDENTIAL_PREFIX}{}{}",
            acc.id,
            suffix.replace('_', "-")
        ))
    }

    /// The systemd credential holding the mnemonic, if provisioned.
    pub fn systemd_mnemonic(&self, acc: &AccountDefinition) -> Option<Zeroizing<String>> {
        let dir = self.credentials_directory.as_ref()?;
        let name = format!(
            "{}-e2e-mnemonic",
            crate::credentials::systemd_credential_name(&self.mode, &acc.id)
        );
        std::fs::read_to_string(dir.join(name))
            .ok()
            .map(|s| Zeroizing::new(s.trim().to_owned()))
    }

    fn read(
        &self,
        acc: &AccountDefinition,
        suffix: &str,
    ) -> Result<Option<Zeroizing<String>>, E2eeError> {
        if let Some(store) = self.keyring() {
            let key = Self::item_key(acc, suffix)
                .ok_or_else(|| E2eeError::Storage("no keychain key".to_owned()))?;
            return store
                .get_raw(KEYRING_SERVICE, &key)
                .map(|v| v.map(Zeroizing::new))
                .map_err(|e| E2eeError::Storage(e.to_string()));
        }
        match std::fs::read_to_string(self.file(acc, suffix)) {
            Ok(s) => Ok(Some(Zeroizing::new(s))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(E2eeError::Storage(e.to_string())),
        }
    }

    fn write(&self, acc: &AccountDefinition, suffix: &str, value: &str) -> Result<(), E2eeError> {
        if let Some(store) = self.keyring() {
            let key = Self::item_key(acc, suffix)
                .ok_or_else(|| E2eeError::Storage("no keychain key".to_owned()))?;
            return store
                .set_raw(KEYRING_SERVICE, &key, value)
                .map_err(|e| E2eeError::Storage(e.to_string()));
        }
        write_private_file(&self.file(acc, suffix), value)
            .map_err(|e| E2eeError::Storage(e.to_string()))
    }

    /// The stored keys (all three items), `None` when any is missing.
    pub fn load(&self, acc: &AccountDefinition) -> Result<Option<E2eKeys>, E2eeError> {
        let (Some(mnemonic), Some(cert), Some(key)) = (
            self.read(acc, SUFFIX_MNEMONIC)?,
            self.read(acc, SUFFIX_CERTIFICATE)?,
            self.read(acc, SUFFIX_PRIVATE)?,
        ) else {
            return Ok(None);
        };
        let certificate = Certificate::from_pem(cert.as_bytes())
            .map_err(|e| E2eeError::Storage(e.to_string()))?;
        let private_key =
            PrivateKey::from_pem(key.as_bytes()).map_err(|e| E2eeError::Storage(e.to_string()))?;
        Ok(Some(E2eKeys {
            mnemonic: Zeroizing::new(mnemonic.trim().to_owned()),
            certificate,
            private_key,
        }))
    }

    /// `writePrivateKey`, `writeCertificate`, `writeMnemonic`.
    pub fn save(&self, acc: &AccountDefinition, keys: &E2eKeys) -> Result<VaultSource, E2eeError> {
        self.write(acc, SUFFIX_PRIVATE, &keys.private_key.to_pem())?;
        self.write(acc, SUFFIX_CERTIFICATE, &keys.certificate.to_pem())?;
        self.write(acc, SUFFIX_MNEMONIC, &keys.mnemonic)?;
        Ok(if self.keyring().is_some() {
            VaultSource::Keyring
        } else {
            VaultSource::Files(self.state_dir.join("credentials"))
        })
    }

    /// The takeover of an account's E2EE identity: the official client's
    /// QtKeychain items (`<user>_e2e-private`, `_e2e-certificate`,
    /// `_e2e-mnemonic`, written by `ClientSideEncryption::writePrivateKey`
    /// and friends under its own account id) are read and saved as ours
    /// when ours has none. The official items stay where they are, so the
    /// hand-back has nothing to do. Returns whether keys were imported.
    pub fn import_official(
        &self,
        official: &AccountDefinition,
        ours: &AccountDefinition,
    ) -> Result<bool, E2eeError> {
        let Some(store) = self.store else {
            return Ok(false);
        };
        if self.load(ours)?.is_some() {
            return Ok(false);
        }
        let item = |suffix: &str| -> Result<Option<Vec<u8>>, E2eeError> {
            let Some(key) = Self::item_key(official, suffix) else {
                return Ok(None);
            };
            store
                .official_item(&key)
                .map_err(|e| E2eeError::Storage(e.to_string()))
        };
        let (Some(private), Some(cert), Some(mnemonic)) = (
            item(SUFFIX_PRIVATE)?,
            item(SUFFIX_CERTIFICATE)?,
            item(SUFFIX_MNEMONIC)?,
        ) else {
            return Ok(false);
        };
        let private = Zeroizing::new(private);
        let keys = E2eKeys {
            mnemonic: Zeroizing::new(String::from_utf8_lossy(&mnemonic).trim().to_owned()),
            certificate: Certificate::from_pem(&cert)
                .map_err(|e| E2eeError::Storage(format!("official certificate: {e}")))?,
            private_key: PrivateKey::from_pem(&private)
                .map_err(|e| E2eeError::Storage(format!("official private key: {e}")))?,
        };
        if !keys.private_key.matches(&keys.certificate) {
            return Err(E2eeError::Storage(
                "the official client's certificate does not match its private key".to_owned(),
            ));
        }
        self.save(ours, &keys)?;
        Ok(true)
    }

    /// `forgetSensitiveData`: deletes the stored items (the server keeps
    /// the keys). Returns how many items were deleted.
    pub fn forget(&self, acc: &AccountDefinition) -> Result<usize, E2eeError> {
        let mut n = 0;
        for suffix in [SUFFIX_PRIVATE, SUFFIX_CERTIFICATE, SUFFIX_MNEMONIC] {
            if let Some(store) = self.keyring() {
                if let Some(key) = Self::item_key(acc, suffix)
                    && store
                        .delete(KEYRING_SERVICE, &key)
                        .map_err(|e| E2eeError::Storage(e.to_string()))?
                {
                    n += 1;
                }
            } else if std::fs::remove_file(self.file(acc, suffix)).is_ok() {
                n += 1;
            }
        }
        Ok(n)
    }
}

fn write_private_file(path: &Path, value: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        dirs.mode(0o700);
        options.mode(0o600);
    }
    if let Some(dir) = path.parent() {
        dirs.create(dir)?;
    }
    options.open(path)?.write_all(value.as_bytes())
}

/// The keys an account uses, as the sync engine takes them.
pub type SharedKeys = Arc<E2eKeys>;

/// `AccountSettings::slotMarkSubfolderEncrypted` for one folder: the
/// checks of `canEncryptOrDecrypt` (synced, keys set up, empty), then
/// `EncryptFolderJob`. `path` is relative to the sync folder `source_dir`
/// (whose server path is `remote_folder`).
pub async fn encrypt_folder(
    account: &Account,
    journal: &nc_journal::journal::SyncJournalDb,
    source_dir: &str,
    remote_folder: &str,
    path: &str,
) -> Result<(), String> {
    let path = path.trim_matches('/');
    let rec = journal
        .get_file_record(path.as_bytes())
        .ok()
        .flatten()
        .filter(|r| r.is_valid() && r.is_directory() && !r.file_id.is_empty())
        .ok_or("Please wait for the folder to sync before trying to encrypt it.")?;
    if account.e2e().is_none() {
        return Err("the end-to-end encryption is not set-up yet on this device.".to_owned());
    }
    if rec.is_e2e_encrypted() {
        return Err("the folder is already encrypted.".to_owned());
    }
    let local = std::path::Path::new(source_dir).join(path);
    let has_entries = std::fs::read_dir(&local)
        .map_err(|e| e.to_string())?
        .next()
        .is_some();
    if has_entries {
        return Err("You cannot encrypt a folder with contents, please remove the files.\nWait for the new sync, then encrypt it.".to_owned());
    }
    let file_id = String::from_utf8_lossy(&rec.file_id).into_owned();
    match nc_sync::e2ee::encrypt_folder(account, journal, path, path, remote_folder, &file_id, None)
        .await
    {
        nc_sync::e2ee::EncryptFolderResult::Success(_) => Ok(()),
        nc_sync::e2ee::EncryptFolderResult::Error(e) => Err(e),
    }
}

/// `ShareManager::createE2EeShareJob` / `slotDeleteE2EeShare`, the
/// metadata step: `UpdateE2eeFolderUsersMetadataJob` adding (or removing)
/// `user` on the encrypted top-level folder `path` (relative to the sync
/// folder whose server path is `remote_folder`). The share itself is made
/// on the server afterwards (OCS), as upstream does.
pub async fn update_folder_user(
    account: &Account,
    journal: &nc_journal::journal::SyncJournalDb,
    remote_folder: &str,
    path: &str,
    user: &str,
    remove: bool,
) -> Result<(), String> {
    let path = path.trim_matches('/');
    if account.e2e().is_none() {
        return Err("the end-to-end encryption is not set-up yet on this device.".to_owned());
    }
    let rec = journal
        .get_file_record(path.as_bytes())
        .ok()
        .flatten()
        .filter(|r| r.is_valid() && r.is_directory() && r.is_e2e_encrypted())
        .ok_or("not a synced end-to-end encrypted folder")?;
    if !rec.e2e_mangled_name.is_empty() {
        return Err("only a top-level encrypted folder can be shared".to_owned());
    }
    let full_remote_path = format!(
        "{}{path}",
        nc_journal::utility::trailing_slash_path(nc_journal::utility::no_leading_slash_path(
            remote_folder
        ))
    );
    let operation = if remove {
        nc_sync::e2ee::FolderUsersOperation::Remove
    } else {
        nc_sync::e2ee::FolderUsersOperation::Add
    };
    let outcome = nc_sync::e2ee::update_folder_users_metadata(
        account,
        journal,
        remote_folder,
        operation,
        &full_remote_path,
        user,
        user,
        None,
    )
    .await;
    if outcome.code == 200 {
        Ok(())
    } else {
        Err(format!("{} ({})", outcome.message, outcome.code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::MemoryStore;

    fn acc() -> AccountDefinition {
        let mut a = AccountDefinition {
            id: "0".into(),
            url: "https://cloud.example.com".into(),
            ..Default::default()
        };
        a.credential_settings
            .insert("user".to_owned(), "alice".to_owned());
        a
    }

    fn keys() -> E2eKeys {
        let key = PrivateKey::from_pem(include_bytes!(
            "../../nc-e2ee/testdata/e2etestsfakecertprivatekey.pem"
        ))
        .unwrap();
        let cert_pem = include_str!("../../nc-e2ee/testdata/e2etestsfakecert.pem");
        E2eKeys {
            mnemonic: Zeroizing::new("a b c".into()),
            certificate: Certificate::from_pem(cert_pem.as_bytes()).unwrap(),
            private_key: key,
        }
    }

    #[test]
    fn keyring_items_use_upstream_names() {
        let store = MemoryStore::new();
        let dir = tempfile::tempdir().unwrap();
        let vault = E2eeVault {
            mode: ServiceMode::User,
            store: Some(&store),
            state_dir: dir.path().into(),
            credentials_directory: None,
        };
        assert!(vault.load(&acc()).unwrap().is_none());
        let k = keys();
        assert_eq!(vault.save(&acc(), &k).unwrap(), VaultSource::Keyring);
        assert_eq!(
            E2eeVault::item_key(&acc(), SUFFIX_MNEMONIC).unwrap(),
            "alice_e2e-mnemonic:https://cloud.example.com/:0"
        );
        assert_eq!(
            store
                .get(
                    KEYRING_SERVICE,
                    "alice_e2e-mnemonic:https://cloud.example.com/:0"
                )
                .unwrap()
                .as_deref(),
            Some("a b c")
        );
        let back = vault.load(&acc()).unwrap().unwrap();
        assert_eq!(*back.mnemonic, "a b c");
        assert!(back.private_key.matches(&back.certificate));
        assert_eq!(vault.forget(&acc()).unwrap(), 3);
        assert!(vault.load(&acc()).unwrap().is_none());
    }

    #[test]
    fn official_keychain_items_are_imported() {
        use base64::Engine;
        let store = MemoryStore::new();
        let dir = tempfile::tempdir().unwrap();
        let vault = E2eeVault {
            mode: ServiceMode::User,
            store: Some(&store),
            state_dir: dir.path().into(),
            credentials_directory: None,
        };
        let official = AccountDefinition::new_webflow("3", "https://cloud.example.com", "alice");
        let k = keys();
        // Nothing to import yet.
        assert!(!vault.import_official(&official, &acc()).unwrap());
        // QtKeychain on Linux: binary data base64 with type=base64, text
        // data plain (`setBinaryData` / `setTextData`).
        let b64 = base64::engine::general_purpose::STANDARD;
        for (suffix, secret, binary) in [
            (SUFFIX_PRIVATE, k.private_key.to_pem().to_string(), true),
            (SUFFIX_CERTIFICATE, k.certificate.to_pem(), true),
            (SUFFIX_MNEMONIC, k.mnemonic.to_string(), false),
        ] {
            let key = E2eeVault::item_key(&official, suffix).unwrap();
            assert!(key.ends_with(":3"), "{key}");
            let mut attrs = vec![
                ("user", key.as_str()),
                ("server", crate::config_file::APP_NAME),
            ];
            let data = if binary {
                attrs.push(("type", "base64"));
                b64.encode(secret.as_bytes())
            } else {
                secret
            };
            store.insert(&attrs, data.as_bytes());
        }
        assert!(vault.import_official(&official, &acc()).unwrap());
        let back = vault.load(&acc()).unwrap().unwrap();
        assert_eq!(*back.mnemonic, "a b c");
        assert_eq!(back.certificate_fingerprint(), k.certificate_fingerprint());
        // Ours already has keys: nothing is overwritten.
        assert!(!vault.import_official(&official, &acc()).unwrap());
    }

    #[test]
    fn files_without_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let vault = E2eeVault {
            mode: ServiceMode::User,
            store: None,
            state_dir: dir.path().into(),
            credentials_directory: None,
        };
        let k = keys();
        assert!(matches!(
            vault.save(&acc(), &k).unwrap(),
            VaultSource::Files(_)
        ));
        let f = dir.path().join("credentials/ncsyncd-0-e2e-mnemonic");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "a b c");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(vault.load(&acc()).unwrap().is_some());
        assert_eq!(vault.forget(&acc()).unwrap(), 3);
    }
}
